//! Voice profile: a set of samples (one per confirmed voice) and the centroid computed
//! from them.

use crate::matching::normalize;

/// Most samples kept per participant (legacy upper bound).
pub const MAX_SAMPLES: usize = 20;

/// Default maximum samples kept per participant (configurable between 3 and 5).
pub const DEFAULT_MAX_SAMPLES: usize = 5;

/// Minimum configurable samples per participant.
pub const MIN_MAX_SAMPLES: usize = 3;

/// Maximum configurable samples per participant.
pub const MAX_MAX_SAMPLES: usize = 5;

/// Source key prefix used for manually enrolled voice samples.
pub const MANUAL_ENROLL_SOURCE_PREFIX: &str = "manual_enroll";

/// True when `source_key` belongs to a manually enrolled voice sample that must never be
/// dropped automatically when enforcing the per-person sample cap.
pub fn is_manual_source_key(key: &str) -> bool {
    key == MANUAL_ENROLL_SOURCE_PREFIX || key.starts_with("manual_enroll:")
}

/// Voices with less speech than this are not added to a profile: their embedding is too noisy.
pub const MIN_SAMPLE_MS: u64 = 5_000;

/// One confirmed voice from one meeting.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// Identifies the source (meeting and voice), so a re-confirmation replaces the old sample.
    pub key: String,
    pub embedding: Vec<f32>,
    pub speech_ms: u64,
}

/// What happened when a sample was offered to a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    Replaced,
    /// Too little speech to learn from.
    TooShort,
    /// The profile is full of longer samples.
    NotBetter,
}

/// Samples of one participant.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SampleSet {
    samples: Vec<Sample>,
}

impl SampleSet {
    pub fn new(samples: Vec<Sample>) -> Self {
        Self { samples }
    }

    pub fn samples(&self) -> &[Sample] {
        &self.samples
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Offer a confirmed voice using the legacy [`MAX_SAMPLES`] limit.
    pub fn add(&mut self, sample: Sample) -> AddOutcome {
        self.add_with_limit(sample, MAX_SAMPLES)
    }

    /// Offer a confirmed voice under a per-person sample limit (`max_samples`).
    pub fn add_with_limit(&mut self, sample: Sample, max_samples: usize) -> AddOutcome {
        self.add_protected(sample, max_samples, |_| false)
    }

    /// Offer a confirmed voice under a per-person sample limit; samples whose key satisfies
    /// `is_protected` are never chosen for replacement (for example the other voices of the
    /// meeting that is being learned).
    ///
    /// The limit only prevents growth; learning never shrinks a profile:
    /// - The same key replaces its earlier sample in place.
    /// - A manually enrolled sample is always added: it is an explicit user action.
    /// - Below the limit a new automatic sample is added.
    /// - At or above the limit (a legacy profile may hold more than the limit) the newcomer
    ///   replaces the weakest automatic, unprotected sample one-for-one, and only when it has
    ///   strictly more speech; the sample count never decreases. Without such a sample the
    ///   newcomer is not added.
    pub fn add_protected(
        &mut self,
        sample: Sample,
        max_samples: usize,
        is_protected: impl Fn(&str) -> bool,
    ) -> AddOutcome {
        if sample.speech_ms < MIN_SAMPLE_MS {
            return AddOutcome::TooShort;
        }
        if let Some(existing) = self.samples.iter_mut().find(|s| s.key == sample.key) {
            *existing = sample;
            return AddOutcome::Replaced;
        }
        if is_manual_source_key(&sample.key) || self.samples.len() < max_samples {
            self.samples.push(sample);
            return AddOutcome::Added;
        }
        let Some((idx, weakest)) = self
            .samples
            .iter()
            .enumerate()
            .filter(|(_, s)| !is_manual_source_key(&s.key) && !is_protected(&s.key))
            .min_by_key(|(_, s)| s.speech_ms)
            .map(|(i, s)| (i, s.speech_ms))
        else {
            return AddOutcome::NotBetter;
        };
        if sample.speech_ms > weakest {
            self.samples[idx] = sample;
            AddOutcome::Replaced
        } else {
            AddOutcome::NotBetter
        }
    }

    /// Drop the weakest (least speech, oldest first on ties) automatically collected samples
    /// until at most `max_samples` remain or only manual enrollments are left. Manual samples
    /// are never removed. Used only by the explicit "Trim now" action, never by learning.
    /// Returns the removed source keys.
    pub fn trim_to_limit(&mut self, max_samples: usize) -> Vec<String> {
        let mut removed = Vec::new();
        while self.samples.len() > max_samples {
            let Some(idx) = self
                .samples
                .iter()
                .enumerate()
                .filter(|(_, s)| !is_manual_source_key(&s.key))
                .min_by_key(|(_, s)| s.speech_ms)
                .map(|(i, _)| i)
            else {
                break;
            };
            removed.push(self.samples.remove(idx).key);
        }
        removed
    }

    /// Remove the sample that came from one source. Returns whether one was removed.
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.samples.len();
        self.samples.retain(|s| s.key != key);
        self.samples.len() != before
    }

    /// The profile vector, or `None` without samples.
    pub fn centroid(&self) -> Option<Vec<f32>> {
        centroid(&self.samples)
    }
}

/// Unit-length mean of the normalized sample embeddings, weighted by speech time with the
/// weight capped at 60 s, so that one long meeting does not drown the others.
pub fn centroid(samples: &[Sample]) -> Option<Vec<f32>> {
    let dim = samples.first()?.embedding.len();
    if dim == 0 || samples.iter().any(|s| s.embedding.len() != dim) {
        return None;
    }
    let mut sum = vec![0.0f64; dim];
    for s in samples {
        let weight = (s.speech_ms.min(60_000) as f64) / 1000.0;
        for (acc, x) in sum.iter_mut().zip(normalize(&s.embedding)) {
            *acc += f64::from(x) * weight;
        }
    }
    let as_f32: Vec<f32> = sum.iter().map(|x| *x as f32).collect();
    Some(normalize(&as_f32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::cosine;

    fn sample(key: &str, v: &[f32], ms: u64) -> Sample {
        Sample {
            key: key.into(),
            embedding: v.to_vec(),
            speech_ms: ms,
        }
    }

    #[test]
    fn centroid_is_the_weighted_unit_mean() {
        let c = centroid(&[
            sample("a", &[1.0, 0.0], 10_000),
            sample("b", &[0.0, 1.0], 30_000),
        ])
        .unwrap();
        assert!((cosine(&c, &[1.0, 3.0]) - 1.0).abs() < 1e-5, "{c:?}");
        let len: f32 = c.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((len - 1.0).abs() < 1e-5);
    }

    #[test]
    fn weight_is_capped() {
        let c = centroid(&[
            sample("a", &[1.0, 0.0], 60_000),
            sample("b", &[0.0, 1.0], 600_000),
        ])
        .unwrap();
        assert!((c[0] - c[1]).abs() < 1e-5);
    }

    #[test]
    fn no_samples_or_mixed_sizes_give_no_centroid() {
        assert!(centroid(&[]).is_none());
        assert!(centroid(&[sample("a", &[1.0], 9_000), sample("b", &[1.0, 0.0], 9_000)]).is_none());
    }

    #[test]
    fn short_voices_are_not_learned() {
        let mut set = SampleSet::default();
        assert_eq!(
            set.add(sample("a", &[1.0, 0.0], 4_999)),
            AddOutcome::TooShort
        );
        assert!(set.is_empty());
        assert_eq!(set.add(sample("a", &[1.0, 0.0], 5_000)), AddOutcome::Added);
    }

    #[test]
    fn the_same_source_replaces_its_sample() {
        let mut set = SampleSet::default();
        set.add(sample("m1:v1", &[1.0, 0.0], 9_000));
        assert_eq!(
            set.add(sample("m1:v1", &[0.0, 1.0], 12_000)),
            AddOutcome::Replaced
        );
        assert_eq!(set.len(), 1);
        assert_eq!(set.samples()[0].embedding, vec![0.0, 1.0]);
    }

    #[test]
    fn a_full_profile_keeps_the_longest_samples() {
        let mut set = SampleSet::default();
        for i in 0..MAX_SAMPLES {
            set.add(sample(
                &format!("k{i}"),
                &[1.0, 0.0],
                6_000 + i as u64 * 100,
            ));
        }
        assert_eq!(
            set.add(sample("short", &[1.0, 0.0], 5_500)),
            AddOutcome::NotBetter
        );
        assert_eq!(
            set.add(sample("long", &[1.0, 0.0], 50_000)),
            AddOutcome::Replaced
        );
        assert_eq!(set.len(), MAX_SAMPLES);
        assert!(!set.samples().iter().any(|s| s.key == "k0"));
    }

    #[test]
    fn removing_a_sample_by_source() {
        let mut set = SampleSet::default();
        set.add(sample("a", &[1.0, 0.0], 9_000));
        assert!(set.remove("a"));
        assert!(!set.remove("a"));
        assert!(set.centroid().is_none());
    }

    #[test]
    fn limit_replaces_weakest_auto_one_for_one_and_keeps_manual() {
        let mut set = SampleSet::default();
        assert_eq!(
            set.add_with_limit(sample("manual_enroll", &[1.0, 0.0], 6_000), 3),
            AddOutcome::Added
        );
        assert_eq!(
            set.add_with_limit(sample("m1/v1", &[0.0, 1.0], 10_000), 3),
            AddOutcome::Added
        );
        assert_eq!(
            set.add_with_limit(sample("m2/v1", &[0.0, 1.0], 10_000), 3),
            AddOutcome::Added
        );
        // An equally long newcomer does not swap (strictly more speech is required).
        assert_eq!(
            set.add_with_limit(sample("m3/v1", &[0.0, 1.0], 10_000), 3),
            AddOutcome::NotBetter
        );
        // A longer one replaces the oldest weakest automatic sample, never the manual one.
        assert_eq!(
            set.add_with_limit(sample("m4/v1", &[0.0, 1.0], 12_000), 3),
            AddOutcome::Replaced
        );
        let keys: Vec<&str> = set.samples().iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, vec!["manual_enroll", "m4/v1", "m2/v1"]);
    }

    #[test]
    fn all_manual_rejects_automatic_samples_but_accepts_manual() {
        let mut set = SampleSet::default();
        for key in ["manual_enroll", "manual_enroll:2", "manual_enroll:3"] {
            assert_eq!(
                set.add_with_limit(sample(key, &[1.0, 0.0], 10_000), 3),
                AddOutcome::Added
            );
        }
        assert_eq!(
            set.add_with_limit(sample("m1/v1", &[0.0, 1.0], 60_000), 3),
            AddOutcome::NotBetter
        );
        assert_eq!(
            set.add_with_limit(sample("manual_enroll:4", &[1.0, 0.0], 10_000), 3),
            AddOutcome::Added
        );
        assert_eq!(set.len(), 4);
    }

    #[test]
    fn legacy_profile_above_the_limit_is_never_shrunk_by_learning() {
        let mut set = SampleSet::default();
        for i in 0..12u64 {
            set.add(sample(&format!("m{i}/v"), &[1.0, 0.0], 6_000 + i * 100));
        }
        assert_eq!(set.len(), 12);
        // Limit 5: a shorter newcomer is rejected, a longer one swaps one-for-one.
        assert_eq!(
            set.add_with_limit(sample("new1/v", &[1.0, 0.0], 5_100), 5),
            AddOutcome::NotBetter
        );
        assert_eq!(set.len(), 12);
        assert_eq!(
            set.add_with_limit(sample("new2/v", &[1.0, 0.0], 90_000), 5),
            AddOutcome::Replaced
        );
        assert_eq!(set.len(), 12);
        assert!(!set.samples().iter().any(|s| s.key == "m0/v"));
    }

    #[test]
    fn protected_samples_are_not_replaced() {
        let mut set = SampleSet::default();
        set.add_with_limit(sample("cur/a", &[1.0, 0.0], 6_000), 2);
        set.add_with_limit(sample("old/a", &[1.0, 0.0], 7_000), 2);
        let out = set.add_protected(sample("cur/b", &[1.0, 0.0], 50_000), 2, |k| {
            k.starts_with("cur/")
        });
        assert_eq!(out, AddOutcome::Replaced);
        let keys: Vec<&str> = set.samples().iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, vec!["cur/a", "cur/b"]);
        // Everything protected: nothing can be replaced.
        let out = set.add_protected(sample("cur/c", &[1.0, 0.0], 90_000), 2, |k| {
            k.starts_with("cur/")
        });
        assert_eq!(out, AddOutcome::NotBetter);
    }

    #[test]
    fn trim_to_limit_removes_only_weakest_automatic_samples() {
        let mut set = SampleSet::default();
        set.add(sample("manual_enroll", &[1.0, 0.0], 5_000));
        for (k, ms) in [
            ("a/v", 9_000),
            ("b/v", 7_000),
            ("c/v", 8_000),
            ("d/v", 6_000),
        ] {
            set.add(sample(k, &[1.0, 0.0], ms));
        }
        assert_eq!(set.trim_to_limit(3), vec!["d/v", "b/v"]);
        assert!(set.samples().iter().any(|s| s.key == "manual_enroll"));
        // Only manual samples left over the limit: nothing more is removed.
        let mut manual = SampleSet::default();
        for k in ["manual_enroll", "manual_enroll:2", "manual_enroll:3"] {
            manual.add(sample(k, &[1.0, 0.0], 9_000));
        }
        assert!(manual.trim_to_limit(1).is_empty());
        assert_eq!(manual.len(), 3);
    }
}
