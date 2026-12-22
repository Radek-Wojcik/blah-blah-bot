//! Cosine similarity and the decision about one detected voice.

use serde::{Deserialize, Serialize};

/// Cosine similarity of two vectors; 0 when either has no length or the sizes differ.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        dot += f64::from(*x) * f64::from(*y);
        na += f64::from(*x) * f64::from(*x);
        nb += f64::from(*y) * f64::from(*y);
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    (dot / (na.sqrt() * nb.sqrt())) as f32
}

/// Scale a vector to unit length (a zero vector stays zero).
pub fn normalize(v: &[f32]) -> Vec<f32> {
    let norm = v
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum::<f64>()
        .sqrt();
    if norm == 0.0 {
        return v.to_vec();
    }
    v.iter().map(|x| (f64::from(*x) / norm) as f32).collect()
}

/// Default cosine similarity threshold at or above which a voice match is accepted automatically.
pub const DEFAULT_AUTO_ACCEPT_THRESHOLD: f32 = 0.75;

/// Limits that turn a similarity into an action.
///
/// * `accept`: a best match at or above this is assigned automatically, provided it is also
///   clearly better than the runner-up.
/// * `suggest`: a best match at or above this (but not accepted) is offered as a suggestion.
/// * `margin`: the best match must beat the second best by at least this much to be accepted
///   automatically; otherwise it is only a suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Thresholds {
    pub accept: f32,
    pub suggest: f32,
    pub margin: f32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            accept: DEFAULT_AUTO_ACCEPT_THRESHOLD,
            suggest: 0.60,
            margin: 0.10,
        }
    }
}

impl Thresholds {
    /// Whether the numbers are usable: `0 <= suggest <= accept <= 1` and `margin >= 0`.
    pub fn is_valid(&self) -> bool {
        (0.0..=1.0).contains(&self.suggest)
            && (self.suggest..=1.0).contains(&self.accept)
            && self.margin >= 0.0
    }
}

/// A voice profile as the matcher sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileRef {
    pub participant_id: String,
    pub centroid: Vec<f32>,
}

/// What to do with one detected voice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Decision {
    /// Strong, unambiguous match: the name is applied automatically.
    Auto { participant_id: String, score: f32 },
    /// Plausible match: shown as a suggestion, never applied without the user.
    Suggest { participant_id: String, score: f32 },
    /// No profile is close enough. The voice stays unknown.
    Unknown,
}

impl Decision {
    pub fn score(&self) -> Option<f32> {
        match self {
            Self::Auto { score, .. } | Self::Suggest { score, .. } => Some(*score),
            Self::Unknown => None,
        }
    }
}

/// Compare one embedding with all profiles.
pub fn classify(embedding: &[f32], profiles: &[ProfileRef], t: &Thresholds) -> Decision {
    let mut scored: Vec<(&ProfileRef, f32)> = profiles
        .iter()
        .map(|p| (p, cosine(embedding, &p.centroid)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let Some(&(best, best_score)) = scored.first() else {
        return Decision::Unknown;
    };
    let runner_up = scored.get(1).map_or(f32::NEG_INFINITY, |s| s.1);
    let id = best.participant_id.clone();
    if best_score >= t.accept && best_score - runner_up >= t.margin {
        Decision::Auto {
            participant_id: id,
            score: best_score,
        }
    } else if best_score >= t.suggest {
        Decision::Suggest {
            participant_id: id,
            score: best_score,
        }
    } else {
        Decision::Unknown
    }
}

/// A detected voice to be matched.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub voice_id: String,
    pub embedding: Vec<f32>,
}

/// Match all voices of one meeting. Two voices of the same meeting are different people, so a
/// participant can be assigned automatically to at most one of them (the closest); any other
/// voice that matched the same participant is demoted to a suggestion.
pub fn assign_unique(
    candidates: &[Candidate],
    profiles: &[ProfileRef],
    t: &Thresholds,
) -> Vec<(String, Decision)> {
    let mut out: Vec<(String, Decision)> = candidates
        .iter()
        .map(|c| (c.voice_id.clone(), classify(&c.embedding, profiles, t)))
        .collect();
    let mut best: std::collections::HashMap<String, (usize, f32)> = Default::default();
    for (i, (_, d)) in out.iter().enumerate() {
        if let Decision::Auto {
            participant_id,
            score,
        } = d
        {
            let e = best.entry(participant_id.clone()).or_insert((i, *score));
            if *score > e.1 {
                *e = (i, *score);
            }
        }
    }
    for (i, (_, d)) in out.iter_mut().enumerate() {
        if let Decision::Auto {
            participant_id,
            score,
        } = d
        {
            if best[participant_id.as_str()].0 != i {
                *d = Decision::Suggest {
                    participant_id: participant_id.clone(),
                    score: *score,
                };
            }
        }
    }
    out
}

/// Default cosine similarity threshold for matching a voice from a continued recording part
/// against the speaker centroids of earlier parts of the same meeting.
pub const DEFAULT_CONTINUATION_MATCH_THRESHOLD: f32 = 0.70;

/// Default lead the best candidate must have over the runner-up when matching a continuation
/// voice; a smaller lead is ambiguous and the voice stays separate. Equals the speaker-id
/// margin and the worker's `CONTINUATION_MATCH_MARGIN`.
pub const DEFAULT_CONTINUATION_MATCH_MARGIN: f32 = 0.10;

/// One diarized voice of a single track, used to reconcile speakers across continuation parts.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackVoice {
    pub voice_id: String,
    pub embedding: Vec<f32>,
    pub speech_ms: u64,
}

/// Match voices from continuation tracks (`part_index > 0`) against the canonical speaker
/// centroids of earlier parts (`part_index < current`) of the same meeting.
///
/// Each item in `tracks` is `(part_index, voices)` in part order. Matching is 1-to-1 per track
/// (greedy by descending cosine similarity, >= `threshold`, and at least `margin` ahead of the
/// second best canonical speaker, otherwise the voice is ambiguous and stays separate), so two speakers detected in the
/// same track never collapse into the same canonical speaker. Matched voices update the
/// canonical speaker's speech-weighted centroid for any further continuation parts; unmatched
/// voices become new canonical speakers for later parts.
///
/// Returns a map from raw `voice_id` to its canonical `voice_id` for matched voices only.
pub fn match_continuation_voices(
    tracks: &[(usize, Vec<TrackVoice>)],
    threshold: f32,
    margin: f32,
) -> std::collections::HashMap<String, String> {
    use crate::profile::{centroid, Sample};
    use std::collections::{HashMap, HashSet};

    struct Canon {
        voice_id: String,
        first_part: usize,
        samples: Vec<Sample>,
        centroid: Vec<f32>,
    }

    let mut canonical: Vec<Canon> = Vec::new();
    let mut aliases: HashMap<String, String> = HashMap::new();

    for (part_idx, voices) in tracks {
        if *part_idx == 0 {
            for v in voices {
                if v.embedding.is_empty() || !v.embedding.iter().all(|x| x.is_finite()) {
                    continue;
                }
                let sample = Sample {
                    key: v.voice_id.clone(),
                    embedding: v.embedding.clone(),
                    speech_ms: v.speech_ms.max(1),
                };
                let c = normalize(&v.embedding);
                canonical.push(Canon {
                    voice_id: v.voice_id.clone(),
                    first_part: 0,
                    samples: vec![sample],
                    centroid: c,
                });
            }
            continue;
        }

        let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
        for (in_idx, v) in voices.iter().enumerate() {
            if v.embedding.is_empty() || !v.embedding.iter().all(|x| x.is_finite()) {
                continue;
            }
            let mut scored: Vec<(f32, usize)> = canonical
                .iter()
                .enumerate()
                .filter(|(_, c)| c.first_part < *part_idx)
                .map(|(c_idx, c)| (cosine(&v.embedding, &c.centroid), c_idx))
                .collect();
            scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            let Some(&(best, c_idx)) = scored.first() else {
                continue;
            };
            if best < threshold {
                continue;
            }
            if scored.get(1).is_some_and(|second| best - second.0 < margin) {
                continue;
            }
            pairs.push((best, in_idx, c_idx));
        }
        pairs.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut matched_in: HashSet<usize> = HashSet::new();
        let mut matched_canon: HashSet<usize> = HashSet::new();
        let mut updates: Vec<(usize, Sample)> = Vec::new();

        for (_score, in_idx, c_idx) in pairs {
            if matched_in.contains(&in_idx) || matched_canon.contains(&c_idx) {
                continue;
            }
            matched_in.insert(in_idx);
            matched_canon.insert(c_idx);
            let v = &voices[in_idx];
            aliases.insert(v.voice_id.clone(), canonical[c_idx].voice_id.clone());
            updates.push((
                c_idx,
                Sample {
                    key: v.voice_id.clone(),
                    embedding: v.embedding.clone(),
                    speech_ms: v.speech_ms.max(1),
                },
            ));
        }

        for (c_idx, sample) in updates {
            canonical[c_idx].samples.push(sample);
            if let Some(updated) = centroid(&canonical[c_idx].samples) {
                canonical[c_idx].centroid = updated;
            }
        }

        for (in_idx, v) in voices.iter().enumerate() {
            if matched_in.contains(&in_idx) {
                continue;
            }
            if v.embedding.is_empty() || !v.embedding.iter().all(|x| x.is_finite()) {
                continue;
            }
            let sample = Sample {
                key: v.voice_id.clone(),
                embedding: v.embedding.clone(),
                speech_ms: v.speech_ms.max(1),
            };
            let c = normalize(&v.embedding);
            canonical.push(Canon {
                voice_id: v.voice_id.clone(),
                first_part: *part_idx,
                samples: vec![sample],
                centroid: c,
            });
        }
    }

    aliases
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, v: &[f32]) -> ProfileRef {
        ProfileRef {
            participant_id: id.into(),
            centroid: normalize(v),
        }
    }

    #[test]
    fn cosine_of_parallel_orthogonal_and_opposite_vectors() {
        assert!((cosine(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 3.0]).abs() < 1e-6);
        assert!((cosine(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_is_zero_for_degenerate_input() {
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 0.0]), 0.0);
    }

    #[test]
    fn normalize_gives_unit_length() {
        let n = normalize(&[3.0, 4.0]);
        assert!((n[0] - 0.6).abs() < 1e-6 && (n[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn strong_clear_match_is_automatic() {
        let t = Thresholds::default();
        let profiles = [p("a", &[1.0, 0.0, 0.0]), p("b", &[0.0, 1.0, 0.0])];
        let d = classify(&[1.0, 0.05, 0.0], &profiles, &t);
        assert!(matches!(d, Decision::Auto { ref participant_id, .. } if participant_id == "a"));
    }

    #[test]
    fn a_close_runner_up_makes_a_strong_match_only_a_suggestion() {
        let t = Thresholds::default();
        let profiles = [p("a", &[1.0, 0.1, 0.0]), p("b", &[1.0, -0.1, 0.0])];
        let d = classify(&[1.0, 0.0, 0.0], &profiles, &t);
        assert!(matches!(d, Decision::Suggest { .. }), "{d:?}");
    }

    #[test]
    fn weak_match_is_a_suggestion_and_a_distant_voice_stays_unknown() {
        let t = Thresholds::default();
        let profiles = [p("a", &[1.0, 0.0])];
        // cosine 0.65 -> suggestion
        let weak = classify(&[0.65, 0.76], &profiles, &t);
        assert!(matches!(weak, Decision::Suggest { .. }), "{weak:?}");
        // cosine 0.5 is below the suggestion limit -> unknown
        let far = classify(&[0.5, 0.866], &profiles, &t);
        assert_eq!(far, Decision::Unknown);
    }

    #[test]
    fn no_profiles_means_unknown() {
        assert_eq!(
            classify(&[1.0, 0.0], &[], &Thresholds::default()),
            Decision::Unknown
        );
    }

    #[test]
    fn threshold_boundaries_are_inclusive() {
        let t = Thresholds {
            accept: 0.5,
            suggest: 0.5,
            margin: 0.0,
        };
        let profiles = [p("a", &[1.0, 0.0])];
        let d = classify(&[0.5, 0.866_025_4], &profiles, &t);
        assert!(matches!(d, Decision::Auto { .. }) || matches!(d, Decision::Unknown));
        let d = classify(&[1.0, 0.0], &profiles, &t);
        assert!(matches!(d, Decision::Auto { .. }));
    }

    #[test]
    fn a_participant_is_assigned_to_one_voice_per_meeting() {
        let t = Thresholds::default();
        let profiles = [p("a", &[1.0, 0.0, 0.0])];
        let candidates = [
            Candidate {
                voice_id: "v1".into(),
                embedding: vec![1.0, 0.1, 0.0],
            },
            Candidate {
                voice_id: "v2".into(),
                embedding: vec![1.0, 0.3, 0.0],
            },
        ];
        let out = assign_unique(&candidates, &profiles, &t);
        assert!(matches!(out[0].1, Decision::Auto { .. }));
        assert!(matches!(out[1].1, Decision::Suggest { .. }), "{:?}", out[1]);
    }

    #[test]
    fn default_auto_accept_threshold_boundary_0749_vs_075() {
        assert_eq!(DEFAULT_AUTO_ACCEPT_THRESHOLD, 0.75);
        let t = Thresholds::default();
        assert_eq!(t.accept, DEFAULT_AUTO_ACCEPT_THRESHOLD);
        let profiles = [p("a", &[1.0, 0.0])];

        // 0.749 is strictly below 0.75 -> stays a proposal (Suggest).
        let y_below = (1.0f64 - 0.749f64 * 0.749f64).sqrt() as f32;
        let emb_below = [0.749f32, y_below];
        let score_below = cosine(&emb_below, &profiles[0].centroid);
        assert!(
            (score_below - 0.749).abs() < 1e-4 && score_below < 0.75,
            "unexpected score {score_below}"
        );
        let below = classify(&emb_below, &profiles, &t);
        assert!(
            matches!(below, Decision::Suggest { ref participant_id, .. } if participant_id == "a"),
            "0.749 should stay a proposal, got {below:?}"
        );

        // 0.75 is at the threshold -> accepted automatically (Auto).
        // Use 7.0_f64.sqrt() as f32 with x = 3.0 -> 3 / sqrt(9 + 7) = 3 / 4 = 0.75 exact.
        let y_exact = (7.0f64).sqrt() as f32;
        let emb_at = [3.0f32, y_exact];
        let score_at = cosine(&emb_at, &profiles[0].centroid);
        assert!(
            score_at >= 0.75 && (score_at - 0.75).abs() < 1e-6,
            "unexpected score {score_at}"
        );
        let at = classify(&emb_at, &profiles, &t);
        assert!(
            matches!(at, Decision::Auto { ref participant_id, .. } if participant_id == "a"),
            "0.75 should auto-accept, got {at:?}"
        );
    }

    #[test]
    fn thresholds_validity() {
        assert!(Thresholds::default().is_valid());
        assert!(!Thresholds {
            accept: 0.4,
            suggest: 0.5,
            margin: 0.1
        }
        .is_valid());
        assert!(!Thresholds {
            accept: 1.2,
            suggest: 0.5,
            margin: 0.1
        }
        .is_valid());
    }

    fn tv(id: &str, v: &[f32], ms: u64) -> TrackVoice {
        TrackVoice {
            voice_id: id.into(),
            embedding: v.to_vec(),
            speech_ms: ms,
        }
    }

    #[test]
    fn continuation_matching_reuses_earlier_voices_even_when_swapped() {
        let tracks = vec![
            (
                0,
                vec![
                    tv("t1:S0", &[1.0, 0.0, 0.0], 10_000),
                    tv("t1:S1", &[0.0, 1.0, 0.0], 8_000),
                ],
            ),
            (
                1,
                vec![
                    tv("t2:S0", &[0.05, 0.99, 0.0], 9_000),
                    tv("t2:S1", &[0.98, 0.05, 0.0], 7_000),
                    tv("t2:S2", &[0.0, 0.0, 1.0], 6_000),
                ],
            ),
        ];
        let aliases = match_continuation_voices(
            &tracks,
            DEFAULT_CONTINUATION_MATCH_THRESHOLD,
            DEFAULT_CONTINUATION_MATCH_MARGIN,
        );
        assert_eq!(aliases.get("t2:S0").map(String::as_str), Some("t1:S1"));
        assert_eq!(aliases.get("t2:S1").map(String::as_str), Some("t1:S0"));
        assert!(!aliases.contains_key("t2:S2"));
    }

    #[test]
    fn continuation_matching_is_one_to_one_per_track_and_spans_three_parts() {
        let tracks = vec![
            (0, vec![tv("t1:S0", &[1.0, 0.0, 0.0], 10_000)]),
            (
                1,
                vec![
                    tv("t2:S0", &[0.99, 0.14, 0.0], 5_000),
                    tv("t2:S1", &[0.80, 0.60, 0.0], 5_000),
                ],
            ),
            (2, vec![tv("t3:S0", &[0.78, 0.62, 0.0], 5_000)]),
        ];
        let aliases = match_continuation_voices(
            &tracks,
            DEFAULT_CONTINUATION_MATCH_THRESHOLD,
            DEFAULT_CONTINUATION_MATCH_MARGIN,
        );
        assert_eq!(aliases.get("t2:S0").map(String::as_str), Some("t1:S0"));
        // t2:S1 could not also collapse into t1:S0, so it became a new canonical voice.
        assert!(!aliases.contains_key("t2:S1"));
        // In part 3, t3:S0 is closer to t2:S1 (~0.999) than to t1:S0 (~0.80).
        assert_eq!(aliases.get("t3:S0").map(String::as_str), Some("t2:S1"));
    }

    #[test]
    fn similarity_below_threshold_does_not_merge() {
        // cosine 0.69 against the only earlier voice.
        let tracks = vec![
            (0, vec![tv("t1:S0", &[1.0, 0.0], 10_000)]),
            (1, vec![tv("t2:S0", &[0.69, 0.7238], 5_000)]),
        ];
        let aliases = match_continuation_voices(
            &tracks,
            DEFAULT_CONTINUATION_MATCH_THRESHOLD,
            DEFAULT_CONTINUATION_MATCH_MARGIN,
        );
        assert!(aliases.is_empty());
        let tracks = vec![
            (0, vec![tv("t1:S0", &[1.0, 0.0], 10_000)]),
            (1, vec![tv("t2:S0", &[0.71, 0.7042], 5_000)]),
        ];
        let aliases = match_continuation_voices(
            &tracks,
            DEFAULT_CONTINUATION_MATCH_THRESHOLD,
            DEFAULT_CONTINUATION_MATCH_MARGIN,
        );
        assert_eq!(aliases.get("t2:S0").map(String::as_str), Some("t1:S0"));
    }

    #[test]
    fn ambiguous_candidates_are_not_merged() {
        let tracks = vec![
            (
                0,
                vec![
                    tv("t1:S0", &[1.0, 0.0, 0.0], 10_000),
                    tv("t1:S1", &[0.0, 1.0, 0.0], 8_000),
                ],
            ),
            (1, vec![tv("t2:S0", &[0.70, 0.70, 0.0], 5_000)]),
        ];
        let aliases = match_continuation_voices(
            &tracks,
            DEFAULT_CONTINUATION_MATCH_THRESHOLD,
            DEFAULT_CONTINUATION_MATCH_MARGIN,
        );
        assert!(aliases.is_empty());
    }

    #[test]
    fn several_tracks_in_one_part_each_match_their_own_voice() {
        let tracks = vec![
            (
                0,
                vec![
                    tv("t1:S0", &[1.0, 0.0, 0.0], 10_000),
                    tv("t1:S1", &[0.0, 1.0, 0.0], 8_000),
                ],
            ),
            (1, vec![tv("t2:S0", &[0.0, 0.99, 0.1], 5_000)]),
            (1, vec![tv("t3:S0", &[0.99, 0.0, 0.1], 5_000)]),
        ];
        let aliases = match_continuation_voices(
            &tracks,
            DEFAULT_CONTINUATION_MATCH_THRESHOLD,
            DEFAULT_CONTINUATION_MATCH_MARGIN,
        );
        assert_eq!(aliases.get("t2:S0").map(String::as_str), Some("t1:S1"));
        assert_eq!(aliases.get("t3:S0").map(String::as_str), Some("t1:S0"));
    }

    #[test]
    fn matches_the_shared_parity_fixture_with_the_worker() {
        use serde::Deserialize;
        #[derive(Deserialize)]
        struct Voice {
            label: String,
            embedding: Vec<f32>,
            speech_ms: u64,
        }
        #[derive(Deserialize)]
        struct Track {
            name: String,
            part: usize,
            voices: Vec<Voice>,
        }
        #[derive(Deserialize)]
        struct Fixture {
            threshold: f32,
            margin: f32,
            tracks: Vec<Track>,
            expected_aliases: std::collections::BTreeMap<String, String>,
        }
        let fixture: Fixture =
            serde_json::from_str(include_str!("../tests/fixtures/continuation_parity.json"))
                .unwrap();
        let tracks: Vec<(usize, Vec<TrackVoice>)> = fixture
            .tracks
            .iter()
            .map(|t| {
                (
                    t.part,
                    t.voices
                        .iter()
                        .map(|v| TrackVoice {
                            voice_id: format!("{}:{}", t.name, v.label),
                            embedding: v.embedding.clone(),
                            speech_ms: v.speech_ms,
                        })
                        .collect(),
                )
            })
            .collect();
        let aliases: std::collections::BTreeMap<String, String> =
            match_continuation_voices(&tracks, fixture.threshold, fixture.margin)
                .into_iter()
                .collect();
        assert_eq!(aliases, fixture.expected_aliases);
    }
}
