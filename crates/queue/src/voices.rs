//! The `speaker_id` and `clips` stages and the rules for naming voices.
//!
//! Everything here runs in the application process on local files and the local database.
//! No embedding or clip is sent anywhere.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use speakers::{
    assign_unique, centroid, select_clips_with, AddOutcome, Candidate, ClipParams, ClipSpan,
    Decision, ProfileRef, Sample, SampleSet, Thresholds, Turn, DEFAULT_MAX_SAMPLES,
};
use store::{ClipRow, ParticipantInfo, SampleRow, Store, VoiceDecision, VoiceRow};

use crate::supervisor::RunError;
use crate::transcript::{RawTranscript, TranscriptFiles, TranscriptView};

/// Sample rate of all recorded and processed audio.
const SAMPLE_RATE: u64 = 16_000;

/// Settings of both stages, read before every stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceSettings {
    pub thresholds: Thresholds,
    pub clips: ClipParams,
    /// Clips of a meeting whose voices were never confirmed are deleted after this many days.
    pub clip_max_days: u32,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            thresholds: Thresholds::default(),
            clips: ClipParams::default(),
            clip_max_days: 30,
        }
    }
}

fn err(e: impl std::fmt::Display) -> RunError {
    RunError::new(e.to_string())
}

/// `work/diarize/<track>.json` as the worker writes it.
#[derive(Debug, Deserialize)]
struct DiarizeDoc {
    #[serde(default)]
    speakers: Vec<String>,
    #[serde(default)]
    turns: Vec<DiarizeTurn>,
    /// A voice whose embedding was not finite has `null` values, which count as no embedding.
    #[serde(default)]
    embeddings: Vec<Vec<Option<f32>>>,
}

impl DiarizeDoc {
    /// The embedding of voice `i`, or `None` when it is missing, empty or not finite.
    fn embedding(&self, i: usize) -> Option<Vec<f32>> {
        let row = self.embeddings.get(i)?;
        let values: Option<Vec<f32>> = row.iter().copied().collect();
        values.filter(|v| !v.is_empty() && v.iter().all(|x| x.is_finite()))
    }
}

#[derive(Debug, Deserialize)]
struct DiarizeTurn {
    start_ms: u64,
    end_ms: u64,
    speaker: String,
}

fn read_diarization(meeting_dir: &Path, track: &str) -> Result<Option<DiarizeDoc>, RunError> {
    let path = meeting_dir
        .join("work")
        .join("diarize")
        .join(format!("{track}.json"));
    match fs::read_to_string(&path) {
        // Older worker versions wrote `NaN` for a voice with too little speech, which is not
        // valid JSON; read it as `null`.
        Ok(text) => Ok(Some(
            serde_json::from_str(
                &text
                    .replace("-Infinity", "null")
                    .replace("Infinity", "null")
                    .replace("NaN", "null"),
            )
            .map_err(err)?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(err(e)),
    }
}

/// `work/diarize/speaker_centroids.json` as written by the worker's continuation reconciliation.
#[derive(Debug, Deserialize)]
struct SpeakerCentroidsDoc {
    #[serde(default)]
    version: Option<u64>,
    #[serde(default)]
    aliases: HashMap<String, String>,
}

/// The worker's raw-voice to canonical-voice map, or `None` when the file is missing, unreadable
/// or of an unknown format (logged; the stage then runs without aliases, like the worker does).
fn read_speaker_aliases(meeting_dir: &Path) -> Option<HashMap<String, String>> {
    let path = meeting_dir
        .join("work")
        .join("diarize")
        .join("speaker_centroids.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(error = %e, "speaker_centroids.json is unreadable, ignoring it");
            return None;
        }
    };
    match serde_json::from_str::<SpeakerCentroidsDoc>(&text) {
        Ok(doc) if doc.version.is_none_or(|v| v == 1) => Some(doc.aliases),
        Ok(doc) => {
            tracing::warn!(
                version = ?doc.version,
                "speaker_centroids.json has an unknown version, ignoring it"
            );
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "speaker_centroids.json is corrupt, ignoring it");
            None
        }
    }
}

/// A voice the user named by hand (not an automatic match).
fn is_manual(v: &VoiceRow) -> bool {
    v.confirmed && !v.auto_confirmed && v.assigned_participant.is_some()
}

/// Drop aliases that would merge two voices the user named as different people. The user's
/// decision wins: both voices stay separate rows. Among several raw voices aliased to one
/// canonical voice, the canonical voice's own decision comes first, then the lexically first.
fn without_conflicting_aliases(
    aliases: HashMap<String, String>,
    earlier: &[VoiceRow],
) -> HashMap<String, String> {
    let by_id: HashMap<&str, &VoiceRow> =
        earlier.iter().map(|v| (v.voice_id.as_str(), v)).collect();
    let mut person_of: HashMap<&str, &str> = HashMap::new();
    for canon in aliases.values() {
        if let Some(v) = by_id.get(canon.as_str()).filter(|v| is_manual(v)) {
            if let Some(p) = v.assigned_participant.as_deref() {
                person_of.insert(canon.as_str(), p);
            }
        }
    }
    let mut raws: Vec<&String> = aliases.keys().collect();
    raws.sort();
    let mut keep: HashMap<String, String> = HashMap::new();
    for raw in raws {
        let canon = &aliases[raw];
        if let Some(p) = by_id
            .get(raw.as_str())
            .filter(|v| is_manual(v))
            .and_then(|v| v.assigned_participant.as_deref())
        {
            match person_of.get(canon.as_str()) {
                Some(q) if *q != p => continue,
                Some(_) => {}
                None => {
                    person_of.insert(canon.as_str(), p);
                }
            }
        }
        keep.insert(raw.clone(), canon.clone());
    }
    keep
}

/// Raw continuation voice ids (`track:SPEAKER_XX`) mapped to their canonical voice ids from
/// earlier parts of the same meeting, as decided by the worker and stored in
/// `work/diarize/speaker_centroids.json` next to `transcript.json`. A missing, corrupt or
/// unknown file means no aliases: a meeting processed before the file existed keeps raw ids in
/// its transcript, so computing aliases here would make voices disagree with it.
fn resolve_continuation_aliases(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
) -> Result<HashMap<String, String>, RunError> {
    let Some(aliases) = read_speaker_aliases(meeting_dir) else {
        return Ok(HashMap::new());
    };
    let earlier = store.list_meeting_voices(meeting_id).map_err(err)?;
    Ok(without_conflicting_aliases(aliases, &earlier))
}

/// Id of a detected voice; equals the speaker id in the transcript.
pub fn voice_id(track: &str, label: &str) -> String {
    format!("{track}:{label}")
}

/// Profiles ready for matching: every participant's, whatever the cycle.
pub fn load_profiles(store: &Store) -> Result<Vec<ProfileRef>, store::StoreError> {
    profile_refs(store.all_profiles()?)
}

/// Profiles a meeting of `cycle_id` is matched against: those of the cycle's participants
/// and no others. `None` is a meeting without a cycle, which uses the legacy local list.
pub fn load_profiles_for(
    store: &Store,
    cycle_id: Option<&str>,
) -> Result<Vec<ProfileRef>, store::StoreError> {
    profile_refs(store.profiles_for(cycle_id)?)
}

fn profile_refs(
    profiles: Vec<(String, Vec<SampleRow>)>,
) -> Result<Vec<ProfileRef>, store::StoreError> {
    let mut out = Vec::new();
    for (participant_id, rows) in profiles {
        let set = SampleSet::new(rows.into_iter().map(to_sample).collect());
        if let Some(centroid) = set.centroid() {
            out.push(ProfileRef {
                participant_id,
                centroid,
            });
        }
    }
    Ok(out)
}

fn to_sample(r: SampleRow) -> Sample {
    Sample {
        key: r.source_key,
        embedding: r.embedding,
        speech_ms: r.speech_ms,
    }
}

/// Stage `speaker_id`: one embedding per detected voice, matched against the profiles.
///
/// A match at or above the accept threshold and clearly ahead of the runner-up names the
/// voice automatically; a weaker one becomes a suggestion; everything else stays unknown.
/// The user's earlier decisions are kept when the stage is repeated.
///
/// For a meeting in a cycle `C`, voices are matched against cycle `C`'s profiles first
/// (Tier 1), and any remaining unclaimed voices are matched against unlinked global profiles
/// (Tier 2) together with profiles from other cycles (Tier 3, always emitted as suggestions).
/// Linking into cycle `C` happens only when the user confirms or accepts the match.
pub fn run_speaker_id(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    settings: &VoiceSettings,
) -> Result<usize, RunError> {
    let details = store
        .get_meeting(meeting_id)
        .map_err(err)?
        .ok_or_else(|| RunError::new("the meeting no longer exists"))?;
    let cycle_id = store
        .get_report_settings(meeting_id)
        .map_err(err)?
        .and_then(|s| s.cycle_id);
    let profiles = load_profiles_for(store, cycle_id.as_deref()).map_err(err)?;

    let mut docs: HashMap<String, DiarizeDoc> = HashMap::new();
    for track in details.tracks.iter().filter(|t| t.source != "microphone") {
        if let Some(doc) = read_diarization(meeting_dir, &track.name)? {
            docs.insert(track.name.clone(), doc);
        }
    }
    let aliases = resolve_continuation_aliases(store, meeting_id, meeting_dir)?;

    struct GroupedVoice {
        track: String,
        label: String,
        speech_ms: u64,
        samples: Vec<Sample>,
    }
    let mut order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, GroupedVoice> = HashMap::new();
    for track in details.tracks.iter().filter(|t| t.source != "microphone") {
        let Some(doc) = docs.get(&track.name) else {
            continue;
        };
        let mut speech: BTreeMap<&str, u64> = BTreeMap::new();
        for t in &doc.turns {
            *speech.entry(t.speaker.as_str()).or_default() += t.end_ms.saturating_sub(t.start_ms);
        }
        for (i, label) in doc.speakers.iter().enumerate() {
            let Some(&speech_ms) = speech.get(label.as_str()) else {
                continue;
            };
            let embedding = doc.embedding(i).unwrap_or_default();
            let raw_id = voice_id(&track.name, label);
            let canon_id = aliases
                .get(&raw_id)
                .cloned()
                .unwrap_or_else(|| raw_id.clone());
            let entry = grouped.entry(canon_id.clone()).or_insert_with(|| {
                order.push(canon_id.clone());
                let (canon_track, canon_label) = canon_id
                    .split_once(':')
                    .map(|(t, l)| (t.to_string(), l.to_string()))
                    .unwrap_or_else(|| (track.name.clone(), label.clone()));
                GroupedVoice {
                    track: canon_track,
                    label: canon_label,
                    speech_ms: 0,
                    samples: Vec::new(),
                }
            });
            entry.speech_ms = entry.speech_ms.saturating_add(speech_ms);
            if !embedding.is_empty() {
                entry.samples.push(Sample {
                    key: raw_id,
                    embedding,
                    speech_ms: speech_ms.max(1),
                });
            }
        }
    }

    let mut rows: Vec<VoiceRow> = Vec::with_capacity(order.len());
    let mut candidates: Vec<Candidate> = Vec::new();
    for id in order {
        let g = grouped.remove(&id).expect("grouped entry exists");
        let embedding = if g.samples.len() == 1 {
            g.samples[0].embedding.clone()
        } else {
            centroid(&g.samples).unwrap_or_default()
        };
        if !embedding.is_empty() {
            candidates.push(Candidate {
                voice_id: id.clone(),
                embedding: embedding.clone(),
            });
        }
        rows.push(VoiceRow {
            voice_id: id,
            track: g.track,
            label: g.label,
            embedding,
            speech_ms: g.speech_ms,
            decision: VoiceDecision::Unknown,
            score: None,
            matched_participant: None,
            assigned_participant: None,
            confirmed: false,
            auto_confirmed: false,
            merged_into: None,
        });
    }

    let mut decisions: HashMap<String, Decision> =
        assign_unique(&candidates, &profiles, &settings.thresholds)
            .into_iter()
            .collect();

    if let Some(cycle) = cycle_id.as_deref() {
        let unclaimed: Vec<Candidate> = candidates
            .iter()
            .filter(|c| {
                !matches!(
                    decisions.get(&c.voice_id),
                    Some(Decision::Auto { .. } | Decision::Suggest { .. })
                )
            })
            .cloned()
            .collect();
        if !unclaimed.is_empty() {
            let unlinked_rows = store.profiles_unlinked().map_err(err)?;
            let outside_rows = store.profiles_outside(cycle).map_err(err)?;
            let outside_ids: HashSet<String> =
                outside_rows.iter().map(|(id, _)| id.clone()).collect();
            let mut combined_rows = unlinked_rows;
            combined_rows.extend(outside_rows);
            let combined_profiles = profile_refs(combined_rows).map_err(err)?;
            if !combined_profiles.is_empty() {
                for (voice_id, decision) in
                    assign_unique(&unclaimed, &combined_profiles, &settings.thresholds)
                {
                    let mapped = match decision {
                        Decision::Auto {
                            participant_id,
                            score,
                        } if outside_ids.contains(&participant_id) => Decision::Suggest {
                            participant_id,
                            score,
                        },
                        other => other,
                    };
                    if !matches!(mapped, Decision::Unknown) {
                        decisions.insert(voice_id, mapped);
                    }
                }
            }
        }
    }
    for row in &mut rows {
        match decisions.get(&row.voice_id) {
            Some(Decision::Auto {
                participant_id,
                score,
            }) => {
                row.decision = VoiceDecision::Auto;
                row.score = Some(*score);
                row.matched_participant = Some(participant_id.clone());
                row.assigned_participant = Some(participant_id.clone());
                row.confirmed = true;
                row.auto_confirmed = true;
            }
            Some(Decision::Suggest {
                participant_id,
                score,
            }) => {
                row.decision = VoiceDecision::Suggested;
                row.score = Some(*score);
                row.matched_participant = Some(participant_id.clone());
            }
            _ => {}
        }
    }
    // The user's earlier decisions survive a re-run. Rows of raw continuation ids that are now
    // folded into a canonical voice hand their manual naming and merge over to it, and merge
    // targets follow the aliases so none points at a row that no longer exists.
    let earlier = store.list_meeting_voices(meeting_id).map_err(err)?;
    let earlier_by_id: HashMap<&str, &VoiceRow> =
        earlier.iter().map(|v| (v.voice_id.as_str(), v)).collect();
    let row_ids: HashSet<String> = rows.iter().map(|r| r.voice_id.clone()).collect();
    let mut raws: Vec<&String> = aliases.keys().collect();
    raws.sort();
    for row in &mut rows {
        let own = earlier_by_id.get(row.voice_id.as_str()).copied();
        let folded: Vec<&VoiceRow> = raws
            .iter()
            .filter(|raw| aliases[raw.as_str()] == row.voice_id)
            .filter_map(|raw| earlier_by_id.get(raw.as_str()).copied())
            .collect();
        if !own.is_some_and(is_manual) {
            if let Some(src) = folded.iter().find(|v| is_manual(v)) {
                row.assigned_participant = src.assigned_participant.clone();
                row.confirmed = true;
                row.auto_confirmed = false;
            }
        }
        let target = own
            .and_then(|v| v.merged_into.clone())
            .or_else(|| folded.iter().find_map(|v| v.merged_into.clone()))
            .map(|t| aliases.get(&t).cloned().unwrap_or(t));
        row.merged_into = target.filter(|t| *t != row.voice_id && row_ids.contains(t));
    }
    store.put_meeting_voices(meeting_id, &rows).map_err(err)?;
    // `put_meeting_voices` keeps the stored merge of an existing row; apply remapped targets.
    for row in &rows {
        if let Some(prev) = earlier_by_id.get(row.voice_id.as_str()) {
            if prev.merged_into != row.merged_into {
                store
                    .set_voice_merge(meeting_id, &row.voice_id, row.merged_into.as_deref())
                    .map_err(err)?;
            }
        }
    }
    Ok(rows.len())
}

// ----- clips -----

/// Mono 16-bit PCM of a WAV file: the `data` chunk, whatever the header size.
fn read_pcm(path: &Path) -> std::io::Result<Vec<i16>> {
    let bytes = fs::read(path)?;
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let body = pos + 8;
        if id == b"data" {
            let end = (body + size).min(bytes.len());
            return Ok(bytes[body..end]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect());
        }
        pos = body + size + (size & 1);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "no data chunk",
    ))
}

fn write_wav(path: &Path, samples: &[i16]) -> std::io::Result<()> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE as u32).to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE as u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    fs::write(path, out)
}

/// Share of 20 ms frames that carry sound (louder than a tenth of the clip's loud level).
/// Synthesized and real turns alike contain pauses; a clip that is mostly pause is useless.
pub fn voiced_ratio(samples: &[i16]) -> f32 {
    let frame = (SAMPLE_RATE as usize) / 50;
    let levels: Vec<f64> = samples
        .chunks_exact(frame)
        .map(|f| {
            (f.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>() / frame as f64).sqrt()
        })
        .collect();
    if levels.is_empty() {
        return 0.0;
    }
    let mut sorted = levels.clone();
    sorted.sort_by(f64::total_cmp);
    let loud = sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)];
    let floor = (loud * 0.1).max(30.0);
    levels.iter().filter(|l| **l > floor).count() as f32 / levels.len() as f32
}

/// Minimum voiced share for a clip to be offered.
pub const MIN_VOICED_RATIO: f32 = 0.6;

/// Reads time ranges of one track from its segment files.
struct TrackAudio {
    offset_ms: f64,
    /// `(first sample index, path)` of each segment in order.
    segments: Vec<(u64, PathBuf)>,
    total: u64,
}

impl TrackAudio {
    fn new(meeting_dir: &Path, track: &store::Track, segments: &[store::Segment]) -> Self {
        let mut sorted: Vec<&store::Segment> =
            segments.iter().filter(|s| s.track == track.name).collect();
        sorted.sort_by_key(|s| s.segment);
        let mut first = 0u64;
        let mut list = Vec::new();
        for s in sorted {
            list.push((first, meeting_dir.join(&s.file)));
            first += s.samples;
        }
        Self {
            offset_ms: track.offset_ms,
            segments: list,
            total: first,
        }
    }

    /// Samples between two times on the session clock; `None` when a needed file is missing.
    fn read(&self, start_ms: u64, end_ms: u64) -> Option<Vec<i16>> {
        let to_index = |ms: u64| -> u64 {
            (((ms as f64 - self.offset_ms).max(0.0)) * SAMPLE_RATE as f64 / 1000.0) as u64
        };
        let (from, to) = (to_index(start_ms), to_index(end_ms).min(self.total));
        if to <= from {
            return None;
        }
        let mut out = Vec::with_capacity((to - from) as usize);
        for (i, (first, path)) in self.segments.iter().enumerate() {
            let next = self.segments.get(i + 1).map_or(self.total, |s| s.0);
            if next <= from || *first >= to {
                continue;
            }
            let pcm = read_pcm(path).ok()?;
            let a = from.saturating_sub(*first) as usize;
            let b = ((to - first) as usize).min(pcm.len());
            if a < b {
                out.extend_from_slice(&pcm[a..b]);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

fn segment_distance_ms(s: &crate::transcript::RawSegment, start_ms: u64, end_ms: u64) -> u64 {
    if s.end_ms < start_ms {
        start_ms - s.end_ms
    } else {
        s.start_ms.saturating_sub(end_ms)
    }
}

const MAX_NEAREST_SNIPPET_DISTANCE_MS: u64 = 5_000;

fn intervals_overlap(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    if b_start == b_end {
        a_end >= b_start && a_start <= b_end
    } else {
        a_end > b_start && a_start < b_end
    }
}

fn overlap_words<'a>(
    segments: impl Iterator<Item = &'a crate::transcript::RawSegment>,
    start_ms: u64,
    end_ms: u64,
) -> String {
    let words: Vec<&str> = segments
        .filter(|s| intervals_overlap(s.start_ms, s.end_ms, start_ms, end_ms))
        .flat_map(|s| s.words.iter())
        .filter(|w| intervals_overlap(w.start_ms, w.end_ms, start_ms, end_ms))
        .map(|w| w.text.trim())
        .filter(|t| !t.is_empty())
        .collect();
    words.join(" ")
}

fn overlap_segment_text<'a>(
    segments: impl Iterator<Item = &'a crate::transcript::RawSegment>,
    start_ms: u64,
    end_ms: u64,
) -> String {
    let parts: Vec<&str> = segments
        .filter(|s| intervals_overlap(s.start_ms, s.end_ms, start_ms, end_ms))
        .map(|s| s.text.trim())
        .filter(|t| !t.is_empty())
        .collect();
    parts.join(" ")
}

fn nearest_segment_text<'a>(
    segments: impl Iterator<Item = &'a crate::transcript::RawSegment>,
    start_ms: u64,
    end_ms: u64,
    max_distance_ms: u64,
) -> String {
    segments
        .filter(|s| !s.text.trim().is_empty())
        .filter_map(|s| {
            let dist = segment_distance_ms(s, start_ms, end_ms);
            (dist <= max_distance_ms).then_some((dist, s.start_ms, s.text.trim()))
        })
        .min_by_key(|(dist, s_start, _)| (*dist, *s_start))
        .map(|(_, _, text)| text.to_string())
        .unwrap_or_default()
}

/// Returns the transcript snippet overlapping `[start_ms, end_ms]` for a voice clip,
/// exhausting matches for `voice_id` first (words -> segment -> nearby segment within 5 s),
/// then falling back to unlabeled segments on the same `track`. Never borrows text from a
/// different speaker or a different track.
pub fn snippet_for_clip(
    raw: &RawTranscript,
    voice_id: &str,
    track: &str,
    start_ms: u64,
    end_ms: u64,
) -> String {
    let cand = overlap_words(
        raw.segments.iter().filter(|s| s.speaker == voice_id),
        start_ms,
        end_ms,
    );
    if !cand.is_empty() {
        return cand;
    }
    let cand = overlap_segment_text(
        raw.segments.iter().filter(|s| s.speaker == voice_id),
        start_ms,
        end_ms,
    );
    if !cand.is_empty() {
        return cand;
    }
    let cand = nearest_segment_text(
        raw.segments.iter().filter(|s| s.speaker == voice_id),
        start_ms,
        end_ms,
        MAX_NEAREST_SNIPPET_DISTANCE_MS,
    );
    if !cand.is_empty() {
        return cand;
    }
    let cand = overlap_words(
        raw.segments
            .iter()
            .filter(|s| s.track == track && s.speaker.is_empty()),
        start_ms,
        end_ms,
    );
    if !cand.is_empty() {
        return cand;
    }
    overlap_segment_text(
        raw.segments
            .iter()
            .filter(|s| s.track == track && s.speaker.is_empty()),
        start_ms,
        end_ms,
    )
}

fn file_stem(voice_id: &str) -> String {
    voice_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// Folder of a meeting's clips.
pub fn clips_dir(meeting_dir: &Path) -> PathBuf {
    meeting_dir.join("clips")
}

/// Hidden folder under `<recordings_root>` where 1 retained preview clip per enrolled
/// participant is kept.
pub const VOICE_SAMPLES_DIR: &str = ".voice-samples";

fn safe_clip_filename(participant_id: &str) -> String {
    let stem: String = participant_id
        .chars()
        .map(|c| {
            if matches!(c, ':' | '/' | '\\' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    format!("{stem}.wav")
}

/// Relative path (under `<recordings_root>`) of a participant's retained preview clip.
pub fn participant_sample_clip_rel(participant_id: &str) -> String {
    format!("{VOICE_SAMPLES_DIR}/{}", safe_clip_filename(participant_id))
}

/// Absolute path of a participant's retained preview clip under `meeting_root`.
pub fn participant_sample_clip_path(meeting_root: &Path, participant_id: &str) -> PathBuf {
    meeting_root
        .join(VOICE_SAMPLES_DIR)
        .join(safe_clip_filename(participant_id))
}

/// Preserve 1 best sample clip file under `<recordings_root>/.voice-samples/<participant_id>.wav`
/// and record its path via `Store::set_participant_sample_clip` for every confirmed voice of
/// `meeting_id` before temporary meeting clips are cleaned up.
pub fn preserve_confirmed_clips(
    store: &Store,
    meeting_id: &str,
    meeting_root: &Path,
    speaker_threshold: f32,
) -> Result<usize, store::StoreError> {
    let voices = store.list_meeting_voices(meeting_id)?;
    if voices.is_empty() {
        return Ok(0);
    }
    let clips = store.list_clips(meeting_id)?;
    if clips.is_empty() {
        return Ok(0);
    }
    let mut best_by_participant: BTreeMap<String, &ClipRow> = BTreeMap::new();
    for v in &voices {
        let confirmed = store::voice_confirmed_at_threshold(v, speaker_threshold)
            || is_merged_with_confirmed(&voices, &v.voice_id, speaker_threshold);
        if !confirmed {
            continue;
        }
        let Some(participant_id) = effective_participant(&voices, &v.voice_id) else {
            continue;
        };
        let Some(candidate) = clips
            .iter()
            .filter(|c| c.voice_id == v.voice_id && meeting_root.join(&c.file).is_file())
            .max_by_key(|c| {
                (
                    c.end_ms.saturating_sub(c.start_ms),
                    std::cmp::Reverse(c.idx),
                )
            })
        else {
            continue;
        };
        let replace = match best_by_participant.get(&participant_id) {
            None => true,
            Some(existing) => {
                candidate.end_ms.saturating_sub(candidate.start_ms)
                    > existing.end_ms.saturating_sub(existing.start_ms)
            }
        };
        if replace {
            best_by_participant.insert(participant_id, candidate);
        }
    }

    let mut preserved = 0;
    let samples_dir = meeting_root.join(VOICE_SAMPLES_DIR);
    for (participant_id, clip) in best_by_participant {
        let src = meeting_root.join(&clip.file);
        let rel = participant_sample_clip_rel(&participant_id);
        let dst = meeting_root.join(&rel);
        if fs::create_dir_all(&samples_dir).is_ok() && fs::copy(&src, &dst).is_ok() {
            store.set_participant_sample_clip(&participant_id, Some(&rel))?;
            preserved += 1;
        }
    }
    Ok(preserved)
}

/// Stage `clips`: a few clear, non-overlapping samples of each detected voice, cut from the
/// full audio. When the audio is already gone the stage does nothing: the user then names
/// voices without listening, or by their transcript text.
pub fn run_clips(
    store: &Store,
    meeting_id: &str,
    meeting_root: &Path,
    settings: &VoiceSettings,
    now_ms: i64,
) -> Result<usize, RunError> {
    let details = store
        .get_meeting(meeting_id)
        .map_err(err)?
        .ok_or_else(|| RunError::new("the meeting no longer exists"))?;
    let meeting_dir = meeting_root.join(&details.meeting.dir);
    let raw = TranscriptFiles::new(&meeting_dir).load_raw().ok();
    let _ = remove_clip_files(store, meeting_id, meeting_root);

    let mut docs: HashMap<String, DiarizeDoc> = HashMap::new();
    for track in details.tracks.iter().filter(|t| t.source != "microphone") {
        if let Some(doc) = read_diarization(&meeting_dir, &track.name)? {
            docs.insert(track.name.clone(), doc);
        }
    }
    let aliases = resolve_continuation_aliases(store, meeting_id, &meeting_dir)?;

    let mut total = 0;
    let mut by_voice: BTreeMap<String, Vec<ClipRow>> = BTreeMap::new();
    let dir = clips_dir(&meeting_dir);
    for track in details.tracks.iter().filter(|t| t.source != "microphone") {
        let Some(doc) = docs.get(&track.name) else {
            continue;
        };
        let turns: Vec<Turn> = doc
            .turns
            .iter()
            .map(|t| Turn {
                start_ms: t.start_ms,
                end_ms: t.end_ms,
                speaker: t.speaker.clone(),
            })
            .collect();
        let audio = TrackAudio::new(&meeting_dir, track, &details.segments);
        let speakers: Vec<String> = doc.speakers.clone();
        let mut cache: HashMap<(u64, u64), Vec<i16>> = HashMap::new();
        let spans =
            select_clips_with(
                &turns,
                &speakers,
                &settings.clips,
                |span: &ClipSpan| match audio.read(span.start_ms, span.end_ms) {
                    Some(pcm) if voiced_ratio(&pcm) >= MIN_VOICED_RATIO => {
                        cache.insert((span.start_ms, span.end_ms), pcm);
                        true
                    }
                    _ => false,
                },
            );
        for span in spans {
            let Some(pcm) = cache.remove(&(span.start_ms, span.end_ms)) else {
                continue;
            };
            let raw_id = voice_id(&track.name, &span.speaker);
            let id = aliases.get(&raw_id).cloned().unwrap_or(raw_id);
            let rows = by_voice.entry(id.clone()).or_default();
            if rows.len() >= settings.clips.count {
                continue;
            }
            let idx = rows.len() as u32;
            let name = format!("{}-{idx}.wav", file_stem(&id));
            fs::create_dir_all(&dir).map_err(err)?;
            write_wav(&dir.join(&name), &pcm).map_err(err)?;
            rows.push(ClipRow {
                voice_id: id.clone(),
                idx,
                file: format!("{}/clips/{name}", details.meeting.dir),
                start_ms: span.start_ms,
                end_ms: span.end_ms,
                text: raw
                    .as_ref()
                    .map(|r| snippet_for_clip(r, &id, &track.name, span.start_ms, span.end_ms))
                    .unwrap_or_default(),
            });
        }
    }
    for (id, rows) in by_voice {
        total += rows.len();
        store
            .replace_clips(meeting_id, &id, &rows, now_ms)
            .map_err(err)?;
    }
    let _ = preserve_confirmed_clips(store, meeting_id, meeting_root, settings.thresholds.accept);
    Ok(total)
}

/// Delete the clip rows and files of a meeting. Returns the number of files removed.
pub fn remove_clip_files(
    store: &Store,
    meeting_id: &str,
    meeting_root: &Path,
) -> Result<usize, store::StoreError> {
    let files = store.clear_clips(meeting_id)?;
    Ok(remove_files(meeting_root, &files))
}

/// A path that stays inside the folder it is joined to: relative, with plain components only
/// (no root, drive prefix, `.` or `..`).
fn is_safe_relative(file: &str) -> bool {
    use std::path::Component;
    let path = Path::new(file);
    !file.is_empty()
        && !path.is_absolute()
        && path.components().all(|c| matches!(c, Component::Normal(_)))
        && !file.starts_with('/')
        && !file.starts_with(std::path::MAIN_SEPARATOR)
}

/// Delete files given relative to the recordings root, and the emptied `clips` folders.
/// Absolute paths and paths with `..` are logged and skipped.
pub fn remove_files(meeting_root: &Path, files: &[String]) -> usize {
    let mut removed = 0;
    let mut folders = HashSet::new();
    for f in files {
        if !is_safe_relative(f) {
            tracing::warn!(file = %f, "skipping a clip file outside the recordings folder");
            continue;
        }
        let path = meeting_root.join(f);
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
        if let Some(parent) = path.parent() {
            folders.insert(parent.to_path_buf());
        }
    }
    for folder in folders {
        let _ = fs::remove_dir(folder);
    }
    removed
}

/// Whether every voice of the meeting is confirmed at `speaker_threshold` (manually or
/// auto-confirmed with score >= `speaker_threshold`).
pub fn all_voices_confirmed(voices: &[VoiceRow], speaker_threshold: f32) -> bool {
    !voices.is_empty() && store::voices_confirmed_at_threshold(voices, speaker_threshold)
}

/// Delete the clips of meetings whose voices are all confirmed at `speaker_threshold`, or whose
/// clips are older than the limit. Before removing temporary meeting clips, preserves 1 best sample
/// clip per confirmed participant under `<recordings_root>/.voice-samples/<participant_id>.wav`.
/// Returns the number of meetings cleaned.
pub fn sweep_clips(
    store: &Store,
    meeting_root: &Path,
    clip_max_days: u32,
    now_ms: i64,
    speaker_threshold: f32,
) -> Result<usize, store::StoreError> {
    let mut cleaned = 0;
    for (meeting_id, oldest) in store.meetings_with_clips()? {
        preserve_confirmed_clips(store, &meeting_id, meeting_root, speaker_threshold)?;
        let confirmed =
            all_voices_confirmed(&store.list_meeting_voices(&meeting_id)?, speaker_threshold);
        let expired = now_ms - oldest >= i64::from(clip_max_days) * 86_400_000;
        if confirmed || expired {
            remove_clip_files(store, &meeting_id, meeting_root)?;
            cleaned += 1;
        }
    }
    Ok(cleaned)
}

fn remove_participant_sample_clip_file(
    store: &Store,
    participant_id: &str,
    meeting_root: &Path,
) -> Result<(), store::StoreError> {
    let mut to_remove = Vec::new();
    if let Some(p) = store.get_participant(participant_id)? {
        if let Some(rel) = p.sample_clip_file {
            to_remove.push(rel);
        }
    }
    let default_rel = participant_sample_clip_rel(participant_id);
    if !to_remove.contains(&default_rel) {
        to_remove.push(default_rel);
    }
    remove_files(meeting_root, &to_remove);
    store.set_participant_sample_clip(participant_id, None)?;
    Ok(())
}

/// Forget a participant's voice profile, delete `<recordings_root>/.voice-samples/<participant_id>.wav`
/// and clear `sample_clip_file`, keeping the participant row itself.
pub fn reset_profile(
    store: &Store,
    participant_id: &str,
    meeting_root: &Path,
) -> Result<usize, store::StoreError> {
    remove_participant_sample_clip_file(store, participant_id, meeting_root)?;
    store.reset_profile(participant_id)
}

/// Delete a participant and their voice profile, removing `<recordings_root>/.voice-samples/<participant_id>.wav`
/// and clearing `sample_clip_file`.
pub fn delete_participant_profile(
    store: &Store,
    participant_id: &str,
    meeting_root: &Path,
) -> Result<bool, store::StoreError> {
    remove_participant_sample_clip_file(store, participant_id, meeting_root)?;
    store.reset_profile(participant_id)?;
    store.delete_participant(participant_id)
}

// ----- naming voices and learning -----

/// The participant a voice is named after, following merges.
pub fn effective_participant(voices: &[VoiceRow], voice_id: &str) -> Option<String> {
    let by_id: HashMap<&str, &VoiceRow> = voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
    let mut current = by_id.get(voice_id)?;
    for _ in 0..voices.len() {
        match current.merged_into.as_deref().and_then(|id| by_id.get(id)) {
            Some(next) => current = next,
            None => break,
        }
    }
    current.assigned_participant.clone()
}

fn source_key(meeting_id: &str, voice_id: &str) -> String {
    format!("{meeting_id}/{voice_id}")
}

/// Teach the profile of `participant_id` the voice from this meeting under `max_samples`.
///
/// The limit only prevents growth: a profile that already holds more samples than the limit
/// is never shrunk by learning (see [`SampleSet::add_protected`]). A new sample may replace the
/// weakest automatic sample of another meeting one-for-one; the other voices of the current
/// meeting and manual samples are never replaced. The database changes (drop the replaced
/// sample, its clip rows, store the new sample) happen in one transaction; clip files are
/// deleted only after it committed, and only when `recordings_root` is known (otherwise the
/// clip rows are kept so no row ends up without its file being handled).
fn learn_with_limit(
    store: &Store,
    participant_id: &str,
    meeting_id: &str,
    voice: &VoiceRow,
    now_ms: i64,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> Result<AddOutcome, store::StoreError> {
    let mut set = SampleSet::new(
        store
            .samples_of(participant_id)?
            .into_iter()
            .map(|r| Sample {
                key: r.source_key,
                embedding: r.embedding,
                speech_ms: r.speech_ms,
            })
            .collect(),
    );
    let before: Vec<String> = set.samples().iter().map(|s| s.key.clone()).collect();
    let new_key = source_key(meeting_id, &voice.voice_id);
    let current_meeting_prefix = format!("{meeting_id}/");
    let outcome = set.add_protected(
        Sample {
            key: new_key.clone(),
            embedding: voice.embedding.clone(),
            speech_ms: voice.speech_ms,
        },
        max_samples,
        |key| key.starts_with(&current_meeting_prefix),
    );
    let kept: HashSet<&str> = set.samples().iter().map(|s| s.key.as_str()).collect();
    let evicted: Vec<String> = before
        .iter()
        .filter(|key| !kept.contains(key.as_str()))
        .cloned()
        .collect();
    if !matches!(
        outcome,
        AddOutcome::Added | AddOutcome::Replaced | AddOutcome::Trimmed
    ) && evicted.is_empty()
    {
        return Ok(outcome);
    }
    let new_row = set
        .samples()
        .iter()
        .find(|s| s.key == new_key)
        .map(|s| SampleRow {
            source_key: s.key.clone(),
            embedding: s.embedding.clone(),
            speech_ms: s.speech_ms,
        });
    let files = store.replace_samples_atomic(
        participant_id,
        &evicted,
        new_row.as_ref(),
        now_ms,
        recordings_root.is_some(),
    )?;
    // Files go only after the transaction committed.
    if let Some(root) = recordings_root {
        remove_files(root, &files);
    }
    Ok(outcome)
}

/// One person affected by an explicit "Trim now".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrimPerson {
    pub participant_id: String,
    pub name: String,
    /// Automatic samples that are (or were) removed.
    pub samples: usize,
    /// Clip rows of the voices those samples came from.
    pub clips: usize,
}

/// What an explicit "Trim now" affects (preview) or affected (after the run).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrimReport {
    pub people: Vec<TrimPerson>,
    pub samples: usize,
    pub clips: usize,
}

/// The automatic samples an explicit trim would remove per person: only for people who hold
/// more than `max_samples` samples, the weakest automatic ones, never manual enrollments.
fn plan_trim(
    store: &Store,
    max_samples: usize,
) -> Result<Vec<(String, Vec<String>)>, store::StoreError> {
    let mut plan = Vec::new();
    for (participant_id, rows) in store.all_profiles()? {
        if rows.len() <= max_samples {
            continue;
        }
        let mut set = SampleSet::new(
            rows.into_iter()
                .map(|r| Sample {
                    key: r.source_key,
                    embedding: r.embedding,
                    speech_ms: r.speech_ms,
                })
                .collect(),
        );
        let removed = set.trim_to_limit(max_samples);
        if !removed.is_empty() {
            plan.push((participant_id, removed));
        }
    }
    Ok(plan)
}

/// Dry run of [`trim_profiles`]: counts the samples and clips that would be removed and
/// names the people affected. Changes nothing.
pub fn preview_trim(store: &Store, max_samples: usize) -> Result<TrimReport, store::StoreError> {
    let mut report = TrimReport::default();
    for (participant_id, keys) in plan_trim(store, max_samples)? {
        let mut clips = 0;
        for key in &keys {
            if let Some((meeting, voice)) = key.split_once('/') {
                clips += store.count_voice_clips(meeting, voice)?;
            }
        }
        let name = store
            .get_participant(&participant_id)?
            .map_or_else(|| participant_id.clone(), |p| p.name);
        report.samples += keys.len();
        report.clips += clips;
        report.people.push(TrimPerson {
            participant_id,
            name,
            samples: keys.len(),
            clips,
        });
    }
    Ok(report)
}

/// Explicit "Trim now": bring every profile that holds more than `max_samples` samples down
/// to the limit by removing its weakest automatic samples and their clips. Manual enrollments
/// are never removed, so a profile with many manual samples may stay above the limit. Each
/// person is handled in one transaction; clip files are deleted only after it committed.
/// This is the only code that shrinks a profile on purpose.
pub fn trim_profiles(
    store: &Store,
    max_samples: usize,
    recordings_root: &Path,
) -> Result<TrimReport, store::StoreError> {
    let preview = preview_trim(store, max_samples)?;
    for (participant_id, keys) in plan_trim(store, max_samples)? {
        let files = store.replace_samples_atomic(
            &participant_id,
            &keys,
            None,
            crate::supervisor::now_ms(),
            true,
        )?;
        remove_files(recordings_root, &files);
    }
    Ok(preview)
}

/// Re-learn the voices of one meeting using the default per-person sample cap.
pub fn refresh_learning(
    store: &Store,
    meeting_id: &str,
    now_ms: i64,
    speaker_threshold: f32,
) -> Result<(), store::StoreError> {
    refresh_learning_with_limit(
        store,
        meeting_id,
        now_ms,
        speaker_threshold,
        DEFAULT_MAX_SAMPLES,
        None,
    )
}

/// Re-learn the voices of one meeting: every voice that is named (directly or through a
/// merge) and confirmed teaches its participant's profile under `max_samples`; any earlier
/// sample from the same source under another name is removed first, so a correction replaces
/// a wrong label.
pub fn refresh_learning_with_limit(
    store: &Store,
    meeting_id: &str,
    now_ms: i64,
    speaker_threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> Result<(), store::StoreError> {
    let voices = store.list_meeting_voices(meeting_id)?;
    for v in &voices {
        store.remove_samples_of_source(&source_key(meeting_id, &v.voice_id))?;
        let group_confirmed = store::voice_confirmed_at_threshold(v, speaker_threshold)
            || is_merged_with_confirmed(&voices, &v.voice_id, speaker_threshold);
        if !group_confirmed {
            continue;
        }
        if let Some(p) = effective_participant(&voices, &v.voice_id) {
            learn_with_limit(
                store,
                &p,
                meeting_id,
                v,
                now_ms,
                max_samples,
                recordings_root,
            )?;
        }
    }
    Ok(())
}

fn is_merged_with_confirmed(voices: &[VoiceRow], voice_id: &str, speaker_threshold: f32) -> bool {
    // A merged voice carries the confirmation of the voice it was merged into.
    let by_id: HashMap<&str, &VoiceRow> = voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
    let mut current = voice_id;
    for _ in 0..voices.len() {
        let Some(v) = by_id.get(current) else {
            return false;
        };
        match v.merged_into.as_deref() {
            Some(next) => current = next,
            None => return store::voice_confirmed_at_threshold(v, speaker_threshold),
        }
    }
    false
}

/// The participants a meeting can name its voices after: those of its cycle and no others,
/// or the legacy local list when the meeting has no cycle.
pub fn participants_for_meeting(
    store: &Store,
    meeting_id: &str,
) -> Result<Vec<ParticipantInfo>, store::StoreError> {
    let cycle = store
        .get_report_settings(meeting_id)?
        .and_then(|s| s.cycle_id);
    store.list_participants_for(cycle.as_deref())
}

/// The participant to name a voice after when the user types `name`: the one of the
/// meeting's cycle (or of the legacy list for a meeting without a cycle) with that name,
/// ignoring case, created with `new_id` when there is none. Participants of other cycles
/// are never found. Returns the participant's id.
pub fn find_or_create_participant(
    store: &Store,
    meeting_id: &str,
    name: &str,
    new_id: &str,
    now_ms: i64,
) -> Result<String, store::StoreError> {
    let cycle = store
        .get_report_settings(meeting_id)?
        .and_then(|s| s.cycle_id);
    if let Some(p) = store.find_participant_by_name_in(cycle.as_deref(), name)? {
        return Ok(p.id);
    }
    store.create_participant_in(cycle.as_deref(), new_id, name, now_ms)?;
    Ok(new_id.to_string())
}

/// Name a voice as the user's decision (`None` leaves it deliberately unnamed), then update
/// the profiles.
pub fn assign_voice(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    participant_id: Option<&str>,
    now_ms: i64,
) -> Result<bool, store::StoreError> {
    assign_voice_at(
        store,
        meeting_id,
        voice_id,
        participant_id,
        now_ms,
        speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD,
    )
}

/// Name a voice as the user's decision (`None` leaves it deliberately unnamed), then update
/// the profiles using `speaker_threshold` to gate auto-confirmed voices.
pub fn assign_voice_at(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    participant_id: Option<&str>,
    now_ms: i64,
    speaker_threshold: f32,
) -> Result<bool, store::StoreError> {
    assign_voice_with_limit(
        store,
        meeting_id,
        voice_id,
        participant_id,
        now_ms,
        speaker_threshold,
        DEFAULT_MAX_SAMPLES,
        None,
    )
}

/// Name a voice and update learned profiles under `max_samples`, cleaning clip files of any
/// dropped automatic samples under `recordings_root`.
#[allow(clippy::too_many_arguments)]
pub fn assign_voice_with_limit(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    participant_id: Option<&str>,
    now_ms: i64,
    speaker_threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> Result<bool, store::StoreError> {
    if !store.set_voice_assignment(meeting_id, voice_id, participant_id)? {
        return Ok(false);
    }
    refresh_learning_with_limit(
        store,
        meeting_id,
        now_ms,
        speaker_threshold,
        max_samples,
        recordings_root,
    )?;
    Ok(true)
}

/// Undo a naming decision on a voice: clears its confirmed assignment, refreshes learned
/// voice samples for the meeting (removing samples from this voice and any voices merged into
/// it), and optionally unlinks the previously assigned participant from `unlink_cycle_id`.
pub fn undo_voice_decision(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    unlink_cycle_id: Option<&str>,
    now_ms: i64,
) -> Result<bool, store::StoreError> {
    undo_voice_decision_at(
        store,
        meeting_id,
        voice_id,
        unlink_cycle_id,
        now_ms,
        speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD,
    )
}

/// Undo a naming decision on a voice, refreshing learned samples at `speaker_threshold`.
pub fn undo_voice_decision_at(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    unlink_cycle_id: Option<&str>,
    now_ms: i64,
    speaker_threshold: f32,
) -> Result<bool, store::StoreError> {
    undo_voice_decision_with_limit(
        store,
        meeting_id,
        voice_id,
        unlink_cycle_id,
        now_ms,
        speaker_threshold,
        DEFAULT_MAX_SAMPLES,
        None,
    )
}

/// Undo a naming decision on a voice, refreshing learned samples under `max_samples`.
#[allow(clippy::too_many_arguments)]
pub fn undo_voice_decision_with_limit(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    unlink_cycle_id: Option<&str>,
    now_ms: i64,
    speaker_threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> Result<bool, store::StoreError> {
    let voices = store.list_meeting_voices(meeting_id)?;
    let Some(voice) = voices.iter().find(|v| v.voice_id == voice_id) else {
        return Ok(false);
    };
    let prev_participant = voice.assigned_participant.clone();
    if !store.clear_voice_assignment(meeting_id, voice_id)? {
        return Ok(false);
    }
    refresh_learning_with_limit(
        store,
        meeting_id,
        now_ms,
        speaker_threshold,
        max_samples,
        recordings_root,
    )?;
    if let (Some(cid), Some(pid)) = (unlink_cycle_id, prev_participant.as_deref()) {
        store.remove_participant_from_project(pid, cid)?;
    }
    Ok(true)
}

/// Merge a voice into another one of the same meeting (or undo with `None`). A voice cannot
/// be merged into itself or into a voice that is merged into it.
pub fn merge_voice(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    into: Option<&str>,
    now_ms: i64,
) -> Result<bool, store::StoreError> {
    merge_voice_at(
        store,
        meeting_id,
        voice_id,
        into,
        now_ms,
        speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD,
    )
}

/// Merge a voice into another one of the same meeting, refreshing learned samples at
/// `speaker_threshold`.
pub fn merge_voice_at(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    into: Option<&str>,
    now_ms: i64,
    speaker_threshold: f32,
) -> Result<bool, store::StoreError> {
    merge_voice_with_limit(
        store,
        meeting_id,
        voice_id,
        into,
        now_ms,
        speaker_threshold,
        DEFAULT_MAX_SAMPLES,
        None,
    )
}

/// Merge a voice into another one of the same meeting, refreshing learned samples under
/// `max_samples`.
#[allow(clippy::too_many_arguments)]
pub fn merge_voice_with_limit(
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    into: Option<&str>,
    now_ms: i64,
    speaker_threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> Result<bool, store::StoreError> {
    if let Some(target) = into {
        let voices = store.list_meeting_voices(meeting_id)?;
        if target == voice_id || !voices.iter().any(|v| v.voice_id == target) {
            return Ok(false);
        }
        // Walk up from the target: reaching `voice_id` would make a cycle.
        let mut current = target;
        for _ in 0..voices.len() {
            if current == voice_id {
                return Ok(false);
            }
            match voices
                .iter()
                .find(|v| v.voice_id == current)
                .and_then(|v| v.merged_into.as_deref())
            {
                Some(next) => current = next,
                None => break,
            }
        }
    }
    if !store.set_voice_merge(meeting_id, voice_id, into)? {
        return Ok(false);
    }
    refresh_learning_with_limit(
        store,
        meeting_id,
        now_ms,
        speaker_threshold,
        max_samples,
        recordings_root,
    )?;
    Ok(true)
}

/// Accept every automatic match of a meeting as correct (one click for the common case).
pub fn confirm_automatic(
    store: &Store,
    meeting_id: &str,
    now_ms: i64,
) -> Result<usize, store::StoreError> {
    confirm_automatic_at(
        store,
        meeting_id,
        now_ms,
        speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD,
    )
}

/// Accept every automatic match of a meeting that is not yet confirmed at `threshold`.
pub fn confirm_automatic_at(
    store: &Store,
    meeting_id: &str,
    now_ms: i64,
    threshold: f32,
) -> Result<usize, store::StoreError> {
    confirm_automatic_with_limit(
        store,
        meeting_id,
        now_ms,
        threshold,
        DEFAULT_MAX_SAMPLES,
        None,
    )
}

/// Accept every automatic match of a meeting that is not yet confirmed at `threshold`, updating
/// learned samples under `max_samples`.
pub fn confirm_automatic_with_limit(
    store: &Store,
    meeting_id: &str,
    now_ms: i64,
    threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> Result<usize, store::StoreError> {
    let mut n = 0;
    for v in store.list_meeting_voices(meeting_id)? {
        if v.decision == VoiceDecision::Auto && !store::voice_confirmed_at_threshold(&v, threshold)
        {
            if let Some(p) = v.assigned_participant.as_deref() {
                store.set_voice_assignment(meeting_id, &v.voice_id, Some(p))?;
                n += 1;
            }
        }
    }
    refresh_learning_with_limit(
        store,
        meeting_id,
        now_ms,
        threshold,
        max_samples,
        recordings_root,
    )?;
    Ok(n)
}

/// Display names for transcript speakers: voice id to the participant's name.
pub fn speaker_names(
    voices: &[VoiceRow],
    participants: &[ParticipantInfo],
) -> HashMap<String, String> {
    let names: HashMap<&str, &str> = participants
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    voices
        .iter()
        .filter_map(|v| {
            let p = effective_participant(voices, &v.voice_id)?;
            Some((v.voice_id.clone(), (*names.get(p.as_str())?).to_string()))
        })
        .collect()
}

/// Put participant names into the transcript's speaker list. A voice merged into another one
/// without a name shows the label of the voice it was merged into.
pub fn apply_names(
    view: &mut TranscriptView,
    voices: &[VoiceRow],
    names: &HashMap<String, String>,
) {
    let labels: HashMap<String, String> = view
        .speakers
        .iter()
        .map(|s| (s.id.clone(), s.label.clone()))
        .collect();
    for sp in &mut view.speakers {
        if let Some(name) = names.get(&sp.id).or_else(|| {
            (!sp.id.contains(':'))
                .then_some(sp.track.as_deref())
                .flatten()
                .and_then(|t| names.get(&format!("{t}:{}", sp.id)))
        }) {
            sp.label = name.clone();
            continue;
        }
        let voice_opt = voices.iter().find(|v| v.voice_id == sp.id).or_else(|| {
            (!sp.id.contains(':'))
                .then_some(sp.track.as_deref())
                .flatten()
                .and_then(|t| {
                    let qualified = format!("{t}:{}", sp.id);
                    voices.iter().find(|v| v.voice_id == qualified)
                })
        });
        if let Some(v) = voice_opt {
            // Follow the merge chain to the voice that carries the label.
            let mut target = v;
            for _ in 0..voices.len() {
                match target
                    .merged_into
                    .as_deref()
                    .and_then(|id| voices.iter().find(|x| x.voice_id == id))
                {
                    Some(next) => target = next,
                    None => break,
                }
            }
            if let Some(label) = labels.get(&target.voice_id) {
                sp.label = label.clone();
            }
        }
    }
}

/// The people of a meeting for the `{participants}` header of its report: everyone with at least
/// one non-excluded segment, in order of first appearance. A detected voice is listed by the
/// assigned name, otherwise by its transcript label; the microphone (`user`) by the name of the
/// owner profile, and not at all without one. Without a readable transcript only the named voices
/// are listed. Empty when nothing was found: the report then keeps the project's participants.
pub fn meeting_people(
    view: Option<&TranscriptView>,
    voices: &[VoiceRow],
    participants: &[ParticipantInfo],
) -> Vec<String> {
    let names = speaker_names(voices, participants);
    let Some(view) = view else {
        return cycle_store::dedupe_participant_names(
            voices
                .iter()
                .filter_map(|v| names.get(&v.voice_id).cloned())
                .collect(),
        );
    };
    let mut view = view.clone();
    apply_names(&mut view, voices, &names);
    let owner = participants.iter().find(|p| p.is_owner);
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for segment in view.segments.iter().filter(|s| !s.excluded) {
        if !seen.insert(segment.speaker.as_str()) {
            continue;
        }
        let Some(speaker) = view.speakers.iter().find(|s| s.id == segment.speaker) else {
            continue;
        };
        match speaker.kind.as_str() {
            "voice" => out.push(speaker.label.clone()),
            "user" => out.extend(owner.map(|p| p.name.clone())),
            _ => {}
        }
    }
    cycle_store::dedupe_participant_names(out)
}

/// The microphone recorded speech that is published, but no voice profile is marked as the
/// owner's, so the person recording is missing from the report header.
pub fn recorder_unnamed(view: Option<&TranscriptView>, participants: &[ParticipantInfo]) -> bool {
    !participants.iter().any(|p| p.is_owner) && view.is_some_and(microphone_spoke)
}

/// The microphone recorded speech that is not excluded: the owner profile is in the header.
pub fn microphone_spoke(view: &TranscriptView) -> bool {
    view.segments.iter().filter(|s| !s.excluded).any(|segment| {
        view.speakers
            .iter()
            .any(|s| s.id == segment.speaker && s.kind == "user")
    })
}

/// Effective display name for each detected voice of a meeting (following `merged_into`
/// chains, falling back to the transcript's `"Speaker N"` label when available, and finally
/// to the voice's raw `label`).
pub fn voice_display_names(
    voices: &[VoiceRow],
    participants: &[ParticipantInfo],
    meeting_dir: Option<&Path>,
) -> HashMap<String, String> {
    let names = speaker_names(voices, participants);
    let transcript_labels: HashMap<String, String> = meeting_dir
        .and_then(|dir| TranscriptFiles::new(dir).load_raw().ok())
        .map(|raw| raw.speakers.into_iter().map(|s| (s.id, s.label)).collect())
        .unwrap_or_default();
    let by_id: HashMap<&str, &VoiceRow> = voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
    let mut out = HashMap::with_capacity(voices.len());
    for v in voices {
        let mut target = v;
        let mut hops = 0;
        while let Some(into) = target.merged_into.as_deref() {
            hops += 1;
            if hops > voices.len() {
                break;
            }
            match by_id.get(into) {
                Some(next) => target = next,
                None => break,
            }
        }
        let display = names
            .get(&target.voice_id)
            .cloned()
            .or_else(|| transcript_labels.get(&target.voice_id).cloned())
            .unwrap_or_else(|| target.label.clone());
        out.insert(v.voice_id.clone(), display);
    }
    out
}

/// Computes `(old_name, new_name)` pairs for every voice whose effective display name changed,
/// skipping `old_name` when another voice in the same meeting still carries that name.
pub fn diff_voice_display_names(
    before: &HashMap<String, String>,
    after: &HashMap<String, String>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (id, old) in before {
        if let Some(new) = after.get(id) {
            if old != new
                && !after.values().any(|still| still == old)
                && !out.iter().any(|(o, n)| o == old && n == new)
            {
                out.push((old.clone(), new.clone()));
            }
        }
    }
    out
}

/// Database snapshot needed to sync speaker names on disk without holding the store mutex.
pub struct SpeakerSyncSnapshot {
    pub meeting_id: String,
    pub meeting_dir: PathBuf,
    pub title: String,
    pub title_edited: bool,
    pub title_auto: bool,
    pub voices: Vec<VoiceRow>,
    pub participants: Vec<ParticipantInfo>,
    /// Participants of the meeting's project only (every participant when the meeting has no
    /// project). Used for task assignment so a person outside the project is never matched to
    /// a participant of another project.
    pub cycle_participants: Vec<ParticipantInfo>,
    /// An outbox operation of the meeting is sending right now (or the operations cannot be
    /// read), so the draft must not be rewritten. A published meeting is not held back.
    pub draft_locked: bool,
}

/// Participants scoped to the project the meeting belongs to (report settings first, then the
/// draft's cycle). Meetings without a project see every participant; a project with no synced
/// participants only sees the unscoped (project-less) ones, never other projects' people.
fn meeting_cycle_participants(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    all: &[ParticipantInfo],
) -> Vec<ParticipantInfo> {
    let report_cycle = store
        .get_report_settings(meeting_id)
        .ok()
        .flatten()
        .and_then(|s| s.cycle_id);
    let cycle = report_cycle.or_else(|| {
        crate::draft::DraftFiles::new(meeting_dir)
            .load()
            .ok()
            .map(|d| d.cycle)
            .filter(|c| !c.trim().is_empty())
    });
    match cycle.as_deref() {
        Some(cid) => match store.participants_for_cycle(cid) {
            Ok(list) if !list.is_empty() => list,
            // A project without synced participants (or a placeholder cycle such as
            // `general`): only people who belong to no project, never another project's.
            _ => store.list_participants_for(None).unwrap_or_default(),
        },
        None => all.to_vec(),
    }
}

/// Collects the database snapshot for [`apply_speaker_sync_files`].
pub fn collect_speaker_sync_snapshot(
    store: &Store,
    meeting_id: &str,
    meeting_root: &Path,
) -> Result<Option<SpeakerSyncSnapshot>, RunError> {
    let Some(details) = store.get_meeting(meeting_id).map_err(err)? else {
        return Ok(None);
    };
    let (title_edited, title_auto) = store.meeting_title_flags(meeting_id).map_err(err)?;
    let meeting_dir = meeting_root.join(&details.meeting.dir);
    let voices = store.list_meeting_voices(meeting_id).map_err(err)?;
    let participants = store.list_participants().map_err(err)?;
    let cycle_participants =
        meeting_cycle_participants(store, meeting_id, &meeting_dir, &participants);
    let draft_locked = store
        .list_ops(Some(meeting_id))
        .map(|ops| ops.iter().any(|o| o.state == store::OpState::Running))
        .unwrap_or(true);
    Ok(Some(SpeakerSyncSnapshot {
        meeting_id: meeting_id.to_string(),
        meeting_dir,
        title: details.meeting.title,
        title_edited,
        title_auto,
        voices,
        participants,
        cycle_participants,
        draft_locked,
    }))
}

fn diarization_digits_of(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let suffix = trimmed
        .rsplit_once(':')
        .map(|(_, s)| s.trim())
        .unwrap_or(trimmed);
    let sep_idx = suffix.find(['_', '-'])?;
    if !matches!(
        suffix[..sep_idx].to_lowercase().as_str(),
        "speaker" | "mówca" | "mowca" | "participant" | "uczestnik"
    ) {
        return None;
    }
    let digits = &suffix[sep_idx + 1..];
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits.parse::<u32>().ok()
    } else {
        None
    }
}

fn push_unique_pair(out: &mut Vec<(String, String)>, from: String, to: &str) {
    if !out.iter().any(|(existing, _)| existing == &from) {
        out.push((from, to.to_string()));
    }
}

/// Runs all filesystem work for syncing speaker names (named transcript + `draft.json`)
/// outside the database lock. Returns `(changed, new_meeting_title)` where `new_meeting_title`
/// is `Some` when the meeting's auto-generated title in SQLite should be updated.
pub fn apply_speaker_sync_files(
    snap: &SpeakerSyncSnapshot,
    extra_replacements: &[(String, String)],
) -> Result<(bool, Option<String>), RunError> {
    let names = speaker_names(&snap.voices, &snap.participants);

    // Track diarization numbers that belong to more than one distinct speaker identity.
    let by_id: HashMap<&str, &VoiceRow> = snap
        .voices
        .iter()
        .map(|v| (v.voice_id.as_str(), v))
        .collect();
    let mut num_identities: HashMap<u32, HashSet<String>> = HashMap::new();
    for v in &snap.voices {
        let Some(n) =
            diarization_digits_of(&v.voice_id).or_else(|| diarization_digits_of(&v.label))
        else {
            continue;
        };
        let identity = if let Some(name) = names.get(&v.voice_id) {
            format!("name:{}", name.trim().to_lowercase())
        } else {
            let mut root = v;
            for _ in 0..snap.voices.len() {
                match root
                    .merged_into
                    .as_deref()
                    .and_then(|id| by_id.get(id).copied())
                {
                    Some(next) => root = next,
                    None => break,
                }
            }
            format!("voice:{}", root.voice_id)
        };
        num_identities.entry(n).or_default().insert(identity);
    }
    let colliding_nums: HashSet<u32> = num_identities
        .into_iter()
        .filter_map(|(n, ids)| (ids.len() > 1).then_some(n))
        .collect();

    let mut replacements: Vec<(String, String)> = Vec::new();
    if let Ok(raw) = TranscriptFiles::new(&snap.meeting_dir).load_raw() {
        let mut view = crate::transcript::compose(&raw, &crate::transcript::Edits::default());
        apply_names(&mut view, &snap.voices, &names);
        for (orig, updated) in raw.speakers.iter().zip(view.speakers.iter()) {
            if orig.label != updated.label {
                // A bare diarization label (`SPEAKER_01`) shared by two speakers on different
                // tracks must not be rewritten to just one of the names.
                let bare_collides = !orig.label.contains(':')
                    && diarization_digits_of(&orig.label)
                        .is_some_and(|n| colliding_nums.contains(&n));
                if !bare_collides {
                    push_unique_pair(&mut replacements, orig.label.clone(), &updated.label);
                }
            }
        }
        if let Err(e) = crate::context::write_named_transcript_from(
            &snap.meeting_dir,
            &snap.voices,
            &snap.participants,
        ) {
            tracing::warn!(
                meeting = %snap.meeting_id,
                error = %e,
                "failed to write named transcript"
            );
        }
    }

    for v in &snap.voices {
        if let Some(name) = names.get(&v.voice_id) {
            let num =
                diarization_digits_of(&v.voice_id).or_else(|| diarization_digits_of(&v.label));
            let collides = num.is_some_and(|n| colliding_nums.contains(&n));
            if v.voice_id != *name {
                push_unique_pair(&mut replacements, v.voice_id.clone(), name);
            }
            if let Some(n) = num {
                let padded = format!("{n:02}");
                let mut forms = vec![padded.clone()];
                let unpadded = n.to_string();
                if unpadded != padded {
                    forms.push(unpadded);
                }
                if !v.track.is_empty() {
                    for d in &forms {
                        push_unique_pair(
                            &mut replacements,
                            format!("{}:SPEAKER_{d}", v.track),
                            name,
                        );
                        push_unique_pair(
                            &mut replacements,
                            format!("{}:Speaker_{d}", v.track),
                            name,
                        );
                    }
                }
                if !collides {
                    for d in &forms {
                        push_unique_pair(&mut replacements, format!("SPEAKER_{d}"), name);
                        push_unique_pair(&mut replacements, format!("Speaker_{d}"), name);
                        push_unique_pair(&mut replacements, format!("speaker_{d}"), name);
                        push_unique_pair(&mut replacements, format!("SPEAKER-{d}"), name);
                        push_unique_pair(&mut replacements, format!("Speaker-{d}"), name);
                    }
                }
            }
            if v.label != *name && !collides {
                push_unique_pair(&mut replacements, v.label.clone(), name);
            }
        }
    }
    for (from, to) in extra_replacements {
        push_unique_pair(&mut replacements, from.clone(), to);
    }

    let id_to_slug: HashMap<String, String> = snap
        .cycle_participants
        .iter()
        .map(|p| {
            let slug = p
                .cycle_participant_id
                .clone()
                .unwrap_or_else(|| p.id.clone());
            (p.id.clone(), slug)
        })
        .collect();
    let participants: Vec<(String, String)> = snap
        .cycle_participants
        .iter()
        .map(|p| {
            let slug = p
                .cycle_participant_id
                .clone()
                .unwrap_or_else(|| p.id.clone());
            (slug, p.name.clone())
        })
        .collect();
    let mut voice_to_participant: HashMap<String, String> = HashMap::new();
    for v in &snap.voices {
        let mut root = v;
        for _ in 0..snap.voices.len() {
            match root
                .merged_into
                .as_deref()
                .and_then(|id| by_id.get(id).copied())
            {
                Some(next) => root = next,
                None => break,
            }
        }
        if !root.confirmed {
            continue;
        }
        if let Some(slug) = root
            .assigned_participant
            .as_deref()
            .and_then(|pid| id_to_slug.get(pid))
        {
            voice_to_participant.insert(v.voice_id.clone(), slug.clone());
        }
    }

    if replacements.is_empty() && voice_to_participant.is_empty() {
        return Ok((false, None));
    }

    let draft_files = crate::draft::DraftFiles::new(&snap.meeting_dir);
    let mut changed = false;
    let mut draft_short_title_edited = false;

    if draft_files.exists() && !snap.draft_locked {
        let had_edits = draft_files.has_user_edits().map_err(err)?;
        let mut draft = draft_files.load().map_err(err)?;
        draft_short_title_edited = draft.short_title_edited;
        let ctx = cycle_store::draft::SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &voice_to_participant,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: !snap.title_edited,
            colliding_numbers: &colliding_nums,
        };
        if draft.refresh_after_speaker_change(&ctx) {
            draft_files.save(&draft).map_err(err)?;
            if !had_edits {
                let work = snap.meeting_dir.join("work");
                let base_path = work.join(crate::draft::BASE_HASH_FILE);
                if base_path.is_file() {
                    if let Ok(bytes) = fs::read(work.join(crate::draft::DRAFT_FILE)) {
                        let _ = fs::write(&base_path, crate::draft::sha256_hex(&bytes).as_bytes());
                    }
                }
            }
            changed = true;
        }
        // A re-run of `reduce` that left an edited draft alone wrote `draft.new.json`: it gets
        // the names too, so accepting it later does not bring the placeholders back.
        if draft_files.has_new_draft() {
            if let Ok(mut new_draft) = draft_files.load_new() {
                if new_draft.refresh_after_speaker_change(&ctx) {
                    draft_files.save_new(&new_draft).map_err(err)?;
                    changed = true;
                }
            }
        }
    }

    let mut new_title: Option<String> = None;
    if !snap.title_edited
        && !draft_short_title_edited
        && (snap.title_auto || crate::draft::is_auto_generated_title(&snap.title))
    {
        let updated_title = crate::draft::substitute_speaker_labels(&snap.title, &replacements);
        if updated_title != snap.title {
            new_title = Some(updated_title);
            changed = true;
        }
    }

    Ok((changed, new_title))
}

/// After speakers are named, confirmed, merged, or renamed: refreshes `work/transcript.named.json`
/// and substitutes generic speaker labels (`"Speaker 1"`, `"Speaker 2"`, ...) — plus any explicit
/// `(old_name, new_name)` pairs in `extra_replacements` — in the meeting's stored description
/// (`work/draft.json` `summary`) and auto-generated title (`work/draft.json` `short_title` when
/// `!short_title_edited` and auto-generated `meetings.title`). Never overwrites a title the user
/// edited by hand.
pub fn sync_meeting_speaker_names(
    store: &Store,
    meeting_id: &str,
    meeting_root: &Path,
    extra_replacements: &[(String, String)],
) -> Result<bool, RunError> {
    let Some(snap) = collect_speaker_sync_snapshot(store, meeting_id, meeting_root)? else {
        return Ok(false);
    };
    let (changed, new_title) = apply_speaker_sync_files(&snap, extra_replacements)?;
    if let Some(title) = new_title {
        store.rename_meeting_auto(meeting_id, &title).map_err(err)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Meeting, MeetingState, Segment, Track};

    fn tone(len: usize, amp: i16) -> Vec<i16> {
        (0..len)
            .map(|i| ((i as f32 * 0.3).sin() * f32::from(amp)) as i16)
            .collect()
    }

    #[test]
    fn silence_and_pauses_are_not_voiced() {
        assert_eq!(voiced_ratio(&vec![0i16; 16_000]), 0.0);
        let mut mostly_pause = tone(3_200, 8_000);
        mostly_pause.extend(vec![0i16; 16_000]);
        assert!(voiced_ratio(&mostly_pause) < MIN_VOICED_RATIO);
        assert!(voiced_ratio(&tone(32_000, 8_000)) > 0.95);
    }

    #[test]
    fn wav_round_trip() {
        let dir = tempdir("wav");
        let path = dir.join("a.wav");
        let pcm = tone(1_000, 5_000);
        write_wav(&path, &pcm).unwrap();
        assert_eq!(read_pcm(&path).unwrap(), pcm);
    }

    fn tempdir(name: &str) -> crate::test_util::TestDir {
        crate::test_util::TestDir::new(&format!("voices-{name}"))
    }

    fn voice(id: &str, embedding: Vec<f32>, ms: u64) -> VoiceRow {
        VoiceRow {
            voice_id: id.into(),
            track: "t".into(),
            label: id.into(),
            embedding,
            speech_ms: ms,
            decision: VoiceDecision::Unknown,
            score: None,
            matched_participant: None,
            assigned_participant: None,
            confirmed: false,
            auto_confirmed: false,
            merged_into: None,
        }
    }

    fn setup() -> Store {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&Meeting {
            id: "m".into(),
            title: "t".into(),
            started_unix_ms: 0,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m".into(),
        })
        .unwrap();
        s.create_meeting(&Meeting {
            id: "m2".into(),
            title: "t".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m2".into(),
        })
        .unwrap();
        s.create_participant("ola", "Ola", 1).unwrap();
        s.create_participant("jan", "Jan", 1).unwrap();
        s
    }

    #[test]
    fn naming_a_voice_teaches_the_profile_and_a_correction_moves_it() {
        let s = setup();
        s.put_meeting_voices("m", &[voice("t:A", vec![1.0, 0.0], 20_000)])
            .unwrap();
        assign_voice(&s, "m", "t:A", Some("ola"), 1).unwrap();
        assert_eq!(s.samples_of("ola").unwrap().len(), 1);
        assign_voice(&s, "m", "t:A", Some("jan"), 2).unwrap();
        assert!(s.samples_of("ola").unwrap().is_empty());
        assert_eq!(s.samples_of("jan").unwrap().len(), 1);
        assign_voice(&s, "m", "t:A", None, 3).unwrap();
        assert!(s.samples_of("jan").unwrap().is_empty());
    }

    #[test]
    fn short_voices_are_named_but_not_learned() {
        let s = setup();
        s.put_meeting_voices("m", &[voice("t:A", vec![1.0, 0.0], 2_000)])
            .unwrap();
        assign_voice(&s, "m", "t:A", Some("ola"), 1).unwrap();
        assert!(s.samples_of("ola").unwrap().is_empty());
    }

    #[test]
    fn an_automatic_match_teaches_nothing_until_it_is_confirmed() {
        let s = setup();
        let mut v = voice("t:A", vec![1.0, 0.0], 20_000);
        v.decision = VoiceDecision::Auto;
        v.assigned_participant = Some("ola".into());
        s.put_meeting_voices("m", &[v]).unwrap();
        refresh_learning(&s, "m", 1, speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD).unwrap();
        assert!(s.samples_of("ola").unwrap().is_empty());
        assert_eq!(confirm_automatic(&s, "m", 2).unwrap(), 1);
        assert_eq!(s.samples_of("ola").unwrap().len(), 1);
    }

    #[test]
    fn merged_voices_share_the_name_and_both_teach_the_profile() {
        let s = setup();
        s.put_meeting_voices(
            "m",
            &[
                voice("t:A", vec![1.0, 0.0], 20_000),
                voice("t:B", vec![0.9, 0.1], 10_000),
            ],
        )
        .unwrap();
        assert!(merge_voice(&s, "m", "t:B", Some("t:A"), 1).unwrap());
        assign_voice(&s, "m", "t:A", Some("ola"), 2).unwrap();
        let voices = s.list_meeting_voices("m").unwrap();
        assert_eq!(
            effective_participant(&voices, "t:B").as_deref(),
            Some("ola")
        );
        assert_eq!(s.samples_of("ola").unwrap().len(), 2);
        // Undoing the merge removes the second sample.
        merge_voice(&s, "m", "t:B", None, 3).unwrap();
        assert_eq!(s.samples_of("ola").unwrap().len(), 1);
    }

    #[test]
    fn merges_cannot_form_a_cycle() {
        let s = setup();
        s.put_meeting_voices(
            "m",
            &[
                voice("t:A", vec![1.0], 9_000),
                voice("t:B", vec![1.0], 9_000),
            ],
        )
        .unwrap();
        assert!(merge_voice(&s, "m", "t:A", Some("t:B"), 1).unwrap());
        assert!(!merge_voice(&s, "m", "t:B", Some("t:A"), 1).unwrap());
        assert!(!merge_voice(&s, "m", "t:A", Some("t:A"), 1).unwrap());
        assert!(!merge_voice(&s, "m", "t:A", Some("t:missing"), 1).unwrap());
    }

    #[test]
    fn speaker_stage_matches_a_known_voice_and_leaves_an_unknown_one_unknown() {
        let s = setup();
        // Enroll Ola from meeting m2.
        s.put_meeting_voices("m2", &[voice("t:X", vec![1.0, 0.0, 0.0], 30_000)])
            .unwrap();
        assign_voice(&s, "m2", "t:X", Some("ola"), 1).unwrap();

        // Meeting m: one voice like Ola, one different voice.
        let dir = tempdir("stage");
        let work = dir.join("work").join("diarize");
        fs::create_dir_all(&work).unwrap();
        fs::write(
            work.join("t.json"),
            serde_json::json!({
                "track": "t",
                "speakers": ["SPEAKER_00", "SPEAKER_01"],
                "turns": [
                    {"start_ms": 0, "end_ms": 10000, "speaker": "SPEAKER_00"},
                    {"start_ms": 10000, "end_ms": 20000, "speaker": "SPEAKER_01"}
                ],
                "embeddings": [[0.98, 0.1, 0.0], [0.0, 0.0, 1.0]]
            })
            .to_string(),
        )
        .unwrap();
        s.upsert_track(
            "m",
            &Track {
                name: "t".into(),
                source: "system".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();
        run_speaker_id(&s, "m", &dir, &VoiceSettings::default()).unwrap();
        let voices = s.list_meeting_voices("m").unwrap();
        let known = voices.iter().find(|v| v.label == "SPEAKER_00").unwrap();
        let unknown = voices.iter().find(|v| v.label == "SPEAKER_01").unwrap();
        assert_eq!(known.decision, VoiceDecision::Auto);
        assert_eq!(known.assigned_participant.as_deref(), Some("ola"));
        assert!(known.confirmed);
        assert_eq!(unknown.decision, VoiceDecision::Unknown);
        assert_eq!(unknown.assigned_participant, None);
        assert_eq!(known.speech_ms, 10_000);
    }

    #[test]
    fn a_voice_without_a_usable_embedding_stays_unknown_and_does_not_fail_the_stage() {
        let s = setup();
        let dir = tempdir("nan");
        let work = dir.join("work").join("diarize");
        fs::create_dir_all(&work).unwrap();
        // Written by an older worker: NaN is not valid JSON.
        fs::write(
            work.join("t.json"),
            r#"{"track":"t","speakers":["S0","S1"],
                "turns":[{"start_ms":0,"end_ms":1200,"speaker":"S0"},
                         {"start_ms":2000,"end_ms":9000,"speaker":"S1"}],
                "embeddings":[[NaN,NaN],[1.0,0.0]]}"#,
        )
        .unwrap();
        s.upsert_track(
            "m",
            &Track {
                name: "t".into(),
                source: "system".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();
        assert_eq!(
            run_speaker_id(&s, "m", &dir, &VoiceSettings::default()).unwrap(),
            2
        );
        let voices = s.list_meeting_voices("m").unwrap();
        let broken = voices.iter().find(|v| v.label == "S0").unwrap();
        assert!(broken.embedding.is_empty());
        assert_eq!(broken.decision, VoiceDecision::Unknown);
        let fine = voices.iter().find(|v| v.label == "S1").unwrap();
        assert_eq!(fine.embedding, vec![1.0, 0.0]);
    }

    #[test]
    fn clips_are_cut_from_the_audio_and_skip_silence() {
        let s = setup();
        let root = tempdir("clips");
        let dir = root.join("m");
        fs::create_dir_all(dir.join("t")).unwrap();
        // 60 s of audio: speech from 0-6 s and 20-26 s, silence between.
        let mut pcm = tone(96_000, 8_000);
        pcm.extend(vec![0i16; 224_000]);
        pcm.extend(tone(96_000, 8_000));
        pcm.extend(vec![0i16; 544_000]);
        write_wav(&dir.join("t").join("0.wav"), &pcm).unwrap();
        s.upsert_track(
            "m",
            &Track {
                name: "t".into(),
                source: "system".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();
        s.add_segment(
            "m",
            &Segment {
                track: "t".into(),
                segment: 0,
                file: "t/0.wav".into(),
                offset_ms: 0.0,
                samples: pcm.len() as u64,
            },
        )
        .unwrap();
        let work = dir.join("work").join("diarize");
        fs::create_dir_all(&work).unwrap();
        fs::write(
            work.join("t.json"),
            serde_json::json!({
                "track": "t",
                "speakers": ["S0"],
                "turns": [
                    {"start_ms": 0, "end_ms": 6000, "speaker": "S0"},
                    {"start_ms": 20000, "end_ms": 26000, "speaker": "S0"},
                    // A turn the diarization reports over silence must not become a clip.
                    {"start_ms": 40000, "end_ms": 46000, "speaker": "S0"}
                ],
                "embeddings": [[1.0, 0.0]]
            })
            .to_string(),
        )
        .unwrap();
        let n = run_clips(&s, "m", &root, &VoiceSettings::default(), 100).unwrap();
        assert_eq!(n, 2);
        let clips = s.list_clips("m").unwrap();
        assert_eq!(clips.len(), 2);
        for c in &clips {
            let pcm = read_pcm(&root.join(&c.file)).unwrap();
            assert_eq!(pcm.len() as u64, (c.end_ms - c.start_ms) * 16);
        }
        // Confirming the voices preserves 1 preview clip and removes the temporary meeting clips.
        s.put_meeting_voices("m", &[voice("t:S0", vec![1.0, 0.0], 12_000)])
            .unwrap();
        assert_eq!(
            sweep_clips(&s, &root, 30, 200, speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD).unwrap(),
            0
        );
        assign_voice(&s, "m", "t:S0", Some("ola"), 201).unwrap();
        assert_eq!(
            sweep_clips(&s, &root, 30, 202, speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD).unwrap(),
            1
        );
        assert!(s.list_clips("m").unwrap().is_empty());
        assert!(!root.join(&clips[0].file).exists());

        // The retained preview clip exists under .voice-samples/ola.wav and is recorded in SQLite.
        let ola = s.get_participant("ola").unwrap().unwrap();
        assert_eq!(
            ola.sample_clip_file.as_deref(),
            Some(".voice-samples/ola.wav")
        );
        assert!(root.join(".voice-samples/ola.wav").is_file());

        // Resetting the profile removes the preview clip file and clears sample_clip_file.
        reset_profile(&s, "ola", &root).unwrap();
        assert!(!root.join(".voice-samples/ola.wav").exists());
        assert_eq!(
            s.get_participant("ola").unwrap().unwrap().sample_clip_file,
            None
        );
    }

    #[test]
    fn old_clips_expire_even_when_nobody_named_the_voices() {
        let s = setup();
        s.replace_clips(
            "m",
            "t:A",
            &[ClipRow {
                voice_id: "t:A".into(),
                idx: 0,
                file: "m/clips/a.wav".into(),
                start_ms: 0,
                end_ms: 1,
                text: String::new(),
            }],
            0,
        )
        .unwrap();
        let root = tempdir("expire");
        assert_eq!(
            sweep_clips(
                &s,
                &root,
                30,
                29 * 86_400_000,
                speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD
            )
            .unwrap(),
            0
        );
        assert_eq!(
            sweep_clips(
                &s,
                &root,
                30,
                30 * 86_400_000,
                speakers::DEFAULT_AUTO_ACCEPT_THRESHOLD
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn sweep_clips_preserves_clips_when_threshold_exceeds_auto_confirmed_score() {
        let s = setup();
        let root = tempdir("threshold_sweep");
        let clip_rel = "m/clips/a.wav";
        let clip_path = root.join(clip_rel);
        fs::create_dir_all(clip_path.parent().unwrap()).unwrap();
        fs::write(&clip_path, b"RIFF").unwrap();
        s.replace_clips(
            "m",
            "t:A",
            &[ClipRow {
                voice_id: "t:A".into(),
                idx: 0,
                file: clip_rel.into(),
                start_ms: 0,
                end_ms: 5_000,
                text: String::new(),
            }],
            100,
        )
        .unwrap();
        let mut v = voice("t:A", vec![1.0, 0.0], 20_000);
        v.decision = VoiceDecision::Auto;
        v.assigned_participant = Some("ola".into());
        v.score = Some(0.80);
        v.confirmed = true;
        v.auto_confirmed = true;
        s.put_meeting_voices("m", &[v]).unwrap();

        // At 0.90, an auto-confirmed voice at 0.80 is unconfirmed: clips are kept and nothing is learned.
        assert_eq!(sweep_clips(&s, &root, 30, 200, 0.90).unwrap(), 0);
        assert_eq!(s.list_clips("m").unwrap().len(), 1);
        assert!(clip_path.is_file());
        refresh_learning(&s, "m", 201, 0.90).unwrap();
        assert!(s.samples_of("ola").unwrap().is_empty());

        // At 0.75, the same voice qualifies as confirmed: preview clip is preserved and temporary clip is swept.
        assert_eq!(sweep_clips(&s, &root, 30, 202, 0.75).unwrap(), 1);
        assert!(s.list_clips("m").unwrap().is_empty());
        assert!(!clip_path.exists());
        assert!(root.join(".voice-samples/ola.wav").is_file());
    }

    #[test]
    fn names_reach_the_transcript_speakers() {
        use crate::transcript::{Speaker, TranscriptView};
        let voices = vec![
            {
                let mut v = voice("t:A", vec![1.0], 9_000);
                v.assigned_participant = Some("ola".into());
                v
            },
            {
                let mut v = voice("t:B", vec![1.0], 9_000);
                v.merged_into = Some("t:C".into());
                v
            },
            voice("t:C", vec![1.0], 9_000),
        ];
        let participants = vec![ParticipantInfo {
            id: "ola".into(),
            name: "Ola".into(),
            sample_count: 0,
            speech_ms: 0,
            cycle_id: None,
            cycle_participant_id: None,
            projects: Vec::new(),
            sample_clip_file: None,
            is_owner: false,
        }];
        let sp = |id: &str, label: &str| Speaker {
            id: id.into(),
            label: label.into(),
            kind: "voice".into(),
            track: Some("t".into()),
        };
        let mut view = TranscriptView {
            meeting_id: "m".into(),
            language: "en".into(),
            speakers: vec![
                sp("t:A", "Speaker 1"),
                sp("t:B", "Speaker 2"),
                sp("t:C", "Speaker 3"),
            ],
            segments: vec![],
            continuations: vec![],
        };
        let names = speaker_names(&voices, &participants);
        apply_names(&mut view, &voices, &names);
        assert_eq!(view.speakers[0].label, "Ola");
        assert_eq!(view.speakers[1].label, "Speaker 3");
        assert_eq!(view.speakers[2].label, "Speaker 3");
    }

    fn person(id: &str, name: &str, is_owner: bool) -> ParticipantInfo {
        ParticipantInfo {
            id: id.into(),
            name: name.into(),
            sample_count: 0,
            speech_ms: 0,
            cycle_id: None,
            cycle_participant_id: None,
            projects: Vec::new(),
            sample_clip_file: None,
            is_owner,
        }
    }

    /// A transcript with the speakers `(id, label, kind)` and one segment per entry of `spoken`.
    fn transcript(
        speakers: &[(&str, &str, &str)],
        spoken: &[(&str, bool)],
    ) -> crate::transcript::TranscriptView {
        use crate::transcript::{Speaker, TranscriptView, ViewSegment};
        TranscriptView {
            meeting_id: "m".into(),
            language: "en".into(),
            speakers: speakers
                .iter()
                .map(|(id, label, kind)| Speaker {
                    id: (*id).into(),
                    label: (*label).into(),
                    kind: (*kind).into(),
                    track: id.split_once(':').map(|(t, _)| t.to_string()),
                })
                .collect(),
            segments: spoken
                .iter()
                .enumerate()
                .map(|(i, (speaker, excluded))| ViewSegment {
                    id: i as u32,
                    track: "t".into(),
                    speaker: (*speaker).into(),
                    start_ms: i as u64 * 1_000,
                    end_ms: i as u64 * 1_000 + 900,
                    text: "text".into(),
                    original_text: None,
                    excluded: *excluded,
                })
                .collect(),
            continuations: Vec::new(),
        }
    }

    fn named(id: &str, participant: &str) -> VoiceRow {
        let mut v = voice(id, vec![1.0], 9_000);
        v.assigned_participant = Some(participant.into());
        v
    }

    #[test]
    fn the_header_lists_who_spoke_in_order_of_first_appearance() {
        let view = transcript(
            &[
                ("t:A", "Speaker 1", "voice"),
                ("t:B", "Speaker 2", "voice"),
                ("t:C", "Speaker 3", "voice"),
            ],
            &[
                ("t:B", false),
                ("t:C", true),
                ("t:A", false),
                ("t:B", false),
            ],
        );
        // Unnamed voices keep their label; a fully excluded speaker is left out.
        let unnamed = [voice("t:A", vec![1.0], 9_000)];
        assert_eq!(
            meeting_people(Some(&view), &unnamed, &[]),
            ["Speaker 2", "Speaker 1"]
        );
        // A suggested match that nobody accepted stays unnamed.
        let mut suggested = voice("t:A", vec![1.0], 9_000);
        suggested.matched_participant = Some("ola".into());
        suggested.decision = VoiceDecision::Suggested;
        let ola = [person("ola", "Ola", false), person("x", "Silent", false)];
        assert_eq!(
            meeting_people(Some(&view), &[suggested, named("t:B", "ola")], &ola),
            ["Ola", "Speaker 1"]
        );
    }

    #[test]
    fn merged_voices_and_one_person_on_two_tracks_are_listed_once() {
        let view = transcript(
            &[
                ("t:A", "Speaker 1", "voice"),
                ("t:B", "Speaker 2", "voice"),
                ("u:A", "Speaker 3", "voice"),
            ],
            &[("t:A", false), ("t:B", false), ("u:A", false)],
        );
        let mut merged = voice("t:B", vec![1.0], 9_000);
        merged.merged_into = Some("t:A".into());
        let voices = [named("t:A", "ola"), merged, named("u:A", "ola")];
        assert_eq!(
            meeting_people(Some(&view), &voices, &[person("ola", "Ola", false)]),
            ["Ola"]
        );
    }

    #[test]
    fn the_microphone_is_the_owner_and_unknown_or_source_speakers_are_skipped() {
        let view = transcript(
            &[
                ("user", "You", "user"),
                ("t:A", "Speaker 1", "voice"),
                ("unknown", "Unknown", "unknown"),
                ("app", "Discord", "source"),
            ],
            &[
                ("user", false),
                ("unknown", false),
                ("app", false),
                ("t:A", false),
            ],
        );
        let nobody = [person("me", "Radek", false)];
        assert_eq!(meeting_people(Some(&view), &[], &nobody), ["Speaker 1"]);
        assert!(recorder_unnamed(Some(&view), &nobody));
        let owner = [person("me", "Radek", true)];
        assert_eq!(
            meeting_people(Some(&view), &[], &owner),
            ["Radek", "Speaker 1"]
        );
        assert!(!recorder_unnamed(Some(&view), &owner));
        // A microphone that only holds excluded speech needs no name.
        let excluded = transcript(&[("user", "You", "user")], &[("user", true)]);
        assert!(!recorder_unnamed(Some(&excluded), &nobody));
        assert!(meeting_people(Some(&excluded), &[], &owner).is_empty());
    }

    #[test]
    fn the_header_falls_back_when_the_transcript_names_nobody() {
        // No readable transcript: the named voices.
        let voices = [named("t:A", "ola"), voice("t:B", vec![1.0], 9_000)];
        let people = [person("ola", "Ola", false), person("me", "Radek", true)];
        assert_eq!(meeting_people(None, &voices, &people), ["Ola"]);
        assert!(meeting_people(None, &[], &people).is_empty());
        assert!(!recorder_unnamed(None, &[]));
        // No diarization, or only an unmarked microphone: nothing to list.
        let view = transcript(
            &[("user", "You", "user"), ("app", "Discord", "source")],
            &[("user", false), ("app", false)],
        );
        assert!(meeting_people(Some(&view), &[], &[]).is_empty());
    }

    #[test]
    fn a_meeting_is_matched_against_and_names_voices_after_its_own_cycle_only() {
        let s = Store::open_in_memory().unwrap();
        for id in ["with-cycle", "without"] {
            s.create_meeting(&Meeting {
                id: id.into(),
                title: id.into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: id.into(),
            })
            .unwrap();
        }
        s.set_report_settings(
            "with-cycle",
            &store::ReportSettings {
                cycle_id: Some("TEAM".into()),
                ..Default::default()
            },
        )
        .unwrap();
        s.sync_cycle_participants("TEAM", &[("ola", "Ola")])
            .unwrap();
        s.sync_cycle_participants("OTHER", &[("jan", "Jan")])
            .unwrap();
        s.create_participant("legacy", "Ewa", 1).unwrap();

        let names = |meeting: &str| -> Vec<String> {
            participants_for_meeting(&s, meeting)
                .unwrap()
                .into_iter()
                .map(|p| p.name)
                .collect()
        };
        assert_eq!(names("with-cycle"), ["Ola"]);
        assert_eq!(names("without"), ["Ewa"]);

        // Typing a name finds the participant of the meeting's cycle or creates one there.
        let ola = find_or_create_participant(&s, "with-cycle", "OLA", "new-1", 5).unwrap();
        assert_eq!(ola, "TEAM:ola");
        let jan = find_or_create_participant(&s, "with-cycle", "Jan", "new-2", 5).unwrap();
        assert_eq!(jan, "new-2", "Jan of the other cycle is not found");
        assert_eq!(names("with-cycle"), ["Jan", "Ola"]);
        let ewa = find_or_create_participant(&s, "without", "ewa", "new-3", 5).unwrap();
        assert_eq!(ewa, "legacy");

        // Matching only looks at the cycle's own voice profiles.
        let sample = SampleRow {
            source_key: "k".into(),
            embedding: vec![1.0, 0.0],
            speech_ms: 12_000,
        };
        for id in ["TEAM:ola", "legacy"] {
            s.put_sample(id, &sample, 1).unwrap();
        }
        s.put_sample(
            &s.participants_for_cycle("OTHER").unwrap()[0].id,
            &sample,
            1,
        )
        .unwrap();
        let ids = |cycle: Option<&str>| -> Vec<String> {
            load_profiles_for(&s, cycle)
                .unwrap()
                .into_iter()
                .map(|p| p.participant_id)
                .collect()
        };
        assert_eq!(ids(Some("TEAM")), ["TEAM:ola"]);
        assert_eq!(ids(None), ["legacy"]);
        assert_eq!(load_profiles(&s).unwrap().len(), 3);
    }

    #[test]
    fn speaker_id_matches_global_profile_into_cycle_meeting_and_auto_links_participant() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&Meeting {
            id: "m-cycle".into(),
            title: "Cycle meeting".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m-cycle".into(),
        })
        .unwrap();
        s.set_report_settings(
            "m-cycle",
            &store::ReportSettings {
                cycle_id: Some("NOMAD".into()),
                ..Default::default()
            },
        )
        .unwrap();

        // Enroll a global (`cycle_id IS NULL`) participant with a voice sample and preview clip.
        s.create_participant("global-ewa", "Ewa Global", 1).unwrap();
        s.put_sample(
            "global-ewa",
            &SampleRow {
                source_key: "enroll".into(),
                embedding: vec![1.0, 0.0, 0.0],
                speech_ms: 20_000,
            },
            1,
        )
        .unwrap();
        s.set_participant_sample_clip("global-ewa", Some(".voice-samples/global-ewa.wav"))
            .unwrap();

        let dir = tempdir("global-match");
        let work = dir.join("work").join("diarize");
        fs::create_dir_all(&work).unwrap();
        fs::write(
            work.join("t.json"),
            serde_json::json!({
                "track": "t",
                "speakers": ["SPEAKER_00"],
                "turns": [
                    {"start_ms": 0, "end_ms": 12000, "speaker": "SPEAKER_00"}
                ],
                "embeddings": [[0.99, 0.05, 0.0]]
            })
            .to_string(),
        )
        .unwrap();
        s.upsert_track(
            "m-cycle",
            &Track {
                name: "t".into(),
                source: "system".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();

        run_speaker_id(&s, "m-cycle", &dir, &VoiceSettings::default()).unwrap();
        let voices = s.list_meeting_voices("m-cycle").unwrap();
        assert_eq!(voices.len(), 1);
        assert_eq!(voices[0].decision, VoiceDecision::Auto);
        assert_eq!(
            voices[0].assigned_participant.as_deref(),
            Some("global-ewa")
        );

        // Not eagerly linked into NOMAD during speaker_id.
        let cycle_participants = participants_for_meeting(&s, "m-cycle").unwrap();
        assert!(cycle_participants.is_empty());
    }

    #[test]
    fn run_speaker_id_suggests_tier3_cross_project_and_respects_margin() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&Meeting {
            id: "m-atlas".into(),
            title: "Atlas sync".into(),
            started_unix_ms: 2,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m-atlas".into(),
        })
        .unwrap();
        s.set_report_settings(
            "m-atlas",
            &store::ReportSettings {
                cycle_id: Some("ATLAS".into()),
                ..Default::default()
            },
        )
        .unwrap();

        // Tier 3 participant in NOMAD (outside ATLAS).
        s.create_participant_in(Some("NOMAD"), "NOMAD:kasia", "Kasia", 1)
            .unwrap();
        s.put_sample(
            "NOMAD:kasia",
            &SampleRow {
                source_key: "m0:v0".into(),
                embedding: vec![1.0, 0.0, 0.0],
                speech_ms: 15_000,
            },
            1,
        )
        .unwrap();

        let dir = tempdir("tier3-match");
        let work = dir.join("work").join("diarize");
        fs::create_dir_all(&work).unwrap();
        fs::write(
            work.join("t.json"),
            serde_json::json!({
                "track": "t",
                "speakers": ["SPEAKER_00"],
                "turns": [{"start_ms": 0, "end_ms": 12000, "speaker": "SPEAKER_00"}],
                "embeddings": [[0.99, 0.05, 0.0]]
            })
            .to_string(),
        )
        .unwrap();
        s.upsert_track(
            "m-atlas",
            &Track {
                name: "t".into(),
                source: "system".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();

        run_speaker_id(&s, "m-atlas", &dir, &VoiceSettings::default()).unwrap();
        let voices = s.list_meeting_voices("m-atlas").unwrap();
        assert_eq!(voices.len(), 1);
        // Cross-project Tier 3 match is always emitted as Suggested, never Auto.
        assert_eq!(voices[0].decision, VoiceDecision::Suggested);
        assert_eq!(
            voices[0].matched_participant.as_deref(),
            Some("NOMAD:kasia")
        );
        assert_eq!(voices[0].assigned_participant, None);

        // Adding a close Tier 2 unlinked global competitor within the 0.10 margin prevents
        // Auto-assignment (downgrading to Suggested instead of Auto).
        s.create_participant("global-twin", "Twin", 2).unwrap();
        s.put_sample(
            "global-twin",
            &SampleRow {
                source_key: "m0:v1".into(),
                embedding: vec![0.995, 0.01, 0.0],
                speech_ms: 15_000,
            },
            2,
        )
        .unwrap();
        run_speaker_id(&s, "m-atlas", &dir, &VoiceSettings::default()).unwrap();
        let voices_after = s.list_meeting_voices("m-atlas").unwrap();
        assert_eq!(voices_after[0].decision, VoiceDecision::Suggested);
        assert_eq!(voices_after[0].assigned_participant, None);
    }

    #[test]
    fn run_speaker_id_skips_microphone_track_and_undo_restores_suggestion() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&Meeting {
            id: "m".into(),
            title: "m".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m".into(),
        })
        .unwrap();
        s.set_report_settings(
            "m",
            &store::ReportSettings {
                cycle_id: Some("ATLAS".into()),
                ..Default::default()
            },
        )
        .unwrap();
        s.create_participant_in(Some("NOMAD"), "NOMAD:kasia", "Kasia", 1)
            .unwrap();
        s.put_sample(
            "NOMAD:kasia",
            &SampleRow {
                source_key: "m0:v0".into(),
                embedding: vec![1.0, 0.0, 0.0],
                speech_ms: 15_000,
            },
            1,
        )
        .unwrap();

        let dir = tempdir("mic-skip-undo");
        let work = dir.join("work").join("diarize");
        fs::create_dir_all(&work).unwrap();
        for trk in ["mic", "sys"] {
            fs::write(
                work.join(format!("{trk}.json")),
                serde_json::json!({
                    "track": trk,
                    "speakers": ["SPEAKER_00"],
                    "turns": [{"start_ms": 0, "end_ms": 12000, "speaker": "SPEAKER_00"}],
                    "embeddings": [[0.99, 0.05, 0.0]]
                })
                .to_string(),
            )
            .unwrap();
        }
        s.upsert_track(
            "m",
            &Track {
                name: "mic".into(),
                source: "microphone".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();
        s.upsert_track(
            "m",
            &Track {
                name: "sys".into(),
                source: "system".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();

        run_speaker_id(&s, "m", &dir, &VoiceSettings::default()).unwrap();
        let voices = s.list_meeting_voices("m").unwrap();
        assert_eq!(voices.len(), 1);
        assert_eq!(voices[0].track, "sys");

        // Accept + link to ATLAS, then undo.
        s.add_participant_to_project("NOMAD:kasia", "ATLAS", Some("kasia"), 2)
            .unwrap();
        assert!(assign_voice(&s, "m", "sys:SPEAKER_00", Some("NOMAD:kasia"), 3).unwrap());
        assert_eq!(s.samples_of("NOMAD:kasia").unwrap().len(), 2);

        assert!(undo_voice_decision(&s, "m", "sys:SPEAKER_00", Some("ATLAS"), 4).unwrap());
        let after = &s.list_meeting_voices("m").unwrap()[0];
        assert!(!after.confirmed);
        assert_eq!(after.assigned_participant, None);
        assert_eq!(after.decision, VoiceDecision::Suggested);
        assert_eq!(s.samples_of("NOMAD:kasia").unwrap().len(), 1);
        assert!(s.participants_for_cycle("ATLAS").unwrap().is_empty());
    }

    #[test]
    fn undo_voice_decision_removes_samples_of_merged_voices_too() {
        let s = setup();
        s.put_meeting_voices(
            "m",
            &[
                voice("t:A", vec![1.0, 0.0], 20_000),
                voice("t:B", vec![0.95, 0.05], 12_000),
            ],
        )
        .unwrap();
        assert!(merge_voice(&s, "m", "t:B", Some("t:A"), 1).unwrap());
        assert!(assign_voice(&s, "m", "t:A", Some("ola"), 2).unwrap());
        assert_eq!(s.samples_of("ola").unwrap().len(), 2);

        assert!(undo_voice_decision(&s, "m", "t:A", None, 3).unwrap());
        assert!(s.samples_of("ola").unwrap().is_empty());
        let after = s.list_meeting_voices("m").unwrap();
        let a = after.iter().find(|v| v.voice_id == "t:A").unwrap();
        assert!(!a.confirmed);
        assert_eq!(a.assigned_participant, None);
    }

    #[test]
    fn run_speaker_id_auto_approves_at_075_and_suggests_at_0749() {
        let s = setup();
        s.put_sample(
            "ola",
            &SampleRow {
                source_key: "old/0".into(),
                embedding: vec![1.0, 0.0],
                speech_ms: 20_000,
            },
            1,
        )
        .unwrap();
        s.upsert_track(
            "m",
            &Track {
                name: "t".into(),
                source: "system".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            },
        )
        .unwrap();

        let dir = tempdir("auto-approve-boundary");
        let work = dir.join("work").join("diarize");
        fs::create_dir_all(&work).unwrap();

        // 0.749 -> proposal only (Suggested, unconfirmed, no assigned participant).
        let y_below = (1.0f64 - 0.749f64 * 0.749f64).sqrt() as f32;
        fs::write(
            work.join("t.json"),
            serde_json::json!({
                "track": "t",
                "speakers": ["SPEAKER_00"],
                "turns": [{"start_ms": 0, "end_ms": 10000, "speaker": "SPEAKER_00"}],
                "embeddings": [[0.749f32, y_below]]
            })
            .to_string(),
        )
        .unwrap();
        run_speaker_id(&s, "m", &dir, &VoiceSettings::default()).unwrap();
        let below = &s.list_meeting_voices("m").unwrap()[0];
        assert_eq!(below.decision, VoiceDecision::Suggested);
        assert!(!below.confirmed);
        assert_eq!(below.assigned_participant, None);
        assert_eq!(below.matched_participant.as_deref(), Some("ola"));

        // 0.75 -> auto-approved without asking (Auto, confirmed = true, assigned_participant = ola).
        let y_exact = (7.0f64).sqrt() as f32;
        fs::write(
            work.join("t.json"),
            serde_json::json!({
                "track": "t",
                "speakers": ["SPEAKER_00"],
                "turns": [{"start_ms": 0, "end_ms": 10000, "speaker": "SPEAKER_00"}],
                "embeddings": [[3.0f32, y_exact]]
            })
            .to_string(),
        )
        .unwrap();
        run_speaker_id(&s, "m", &dir, &VoiceSettings::default()).unwrap();
        let at = &s.list_meeting_voices("m").unwrap()[0];
        assert_eq!(at.decision, VoiceDecision::Auto);
        assert!(at.confirmed);
        assert_eq!(at.assigned_participant.as_deref(), Some("ola"));
    }

    #[test]
    fn sync_meeting_speaker_names_updates_auto_title_and_summary_but_keeps_hand_edited_title() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sync-names");

        // 1) Auto-generated title + draft short_title & summary containing Speaker 1 / Speaker 2.
        let m1_dir = root.join("m1");
        fs::create_dir_all(m1_dir.join("work")).unwrap();
        s.create_meeting(&Meeting {
            id: "m1".into(),
            title: "Speaker 1 and Speaker 2 sync".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        s.create_participant("ola", "Ola", 1).unwrap();
        s.create_participant("jan", "Jan", 1).unwrap();
        s.put_meeting_voices(
            "m1",
            &[
                voice("t:A", vec![1.0, 0.0], 10_000),
                voice("t:B", vec![0.0, 1.0], 10_000),
            ],
        )
        .unwrap();
        fs::write(
            m1_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "language": "en",
                "speakers": [
                    {"id": "t:A", "label": "Speaker 1", "kind": "voice", "track": "t"},
                    {"id": "t:B", "label": "Speaker 2", "kind": "voice", "track": "t"}
                ],
                "segments": []
            })
            .to_string(),
        )
        .unwrap();
        let draft_json = serde_json::json!({
            "version": 1,
            "meeting_id": "m1",
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "en",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Speaker 1 and Speaker 2 discussed Speaker 10.",
            "short_title": "Speaker 1 and Speaker 2 review",
            "items": [],
            "warnings": []
        })
        .to_string();
        fs::write(m1_dir.join("work").join("draft.json"), &draft_json).unwrap();
        fs::write(
            m1_dir.join("work").join("draft.base.sha256"),
            crate::draft::sha256_hex(draft_json.as_bytes()),
        )
        .unwrap();

        assign_voice(&s, "m1", "t:A", Some("ola"), 2).unwrap();
        assign_voice(&s, "m1", "t:B", Some("jan"), 2).unwrap();
        assert!(sync_meeting_speaker_names(&s, "m1", &root, &[]).unwrap());

        // Auto-generated meetings.title ("Speaker 1 and Speaker 2 sync") AND draft short_title
        // & summary are all updated.
        let m1 = s.get_meeting("m1").unwrap().unwrap();
        assert_eq!(m1.meeting.title, "Ola and Jan sync");
        assert_eq!(s.meeting_title_flags("m1").unwrap(), (false, true));
        let df1 = crate::draft::DraftFiles::new(&m1_dir);
        let d1 = df1.load().unwrap();
        assert_eq!(d1.short_title.as_deref(), Some("Ola and Jan review"));
        assert_eq!(d1.summary, "Ola and Jan discussed Speaker 10.");
        assert!(!df1.has_user_edits().unwrap());

        // Subsequent rename of Ola -> Aleksandra still updates auto-generated meetings.title,
        // short_title & summary (via the stored title_auto flag).
        assert!(sync_meeting_speaker_names(
            &s,
            "m1",
            &root,
            &[("Ola".into(), "Aleksandra".into())]
        )
        .unwrap());
        let m1_renamed = s.get_meeting("m1").unwrap().unwrap();
        assert_eq!(m1_renamed.meeting.title, "Aleksandra and Jan sync");
        let d1_renamed = df1.load().unwrap();
        assert_eq!(
            d1_renamed.short_title.as_deref(),
            Some("Aleksandra and Jan review")
        );
        assert_eq!(
            d1_renamed.summary,
            "Aleksandra and Jan discussed Speaker 10."
        );

        // 2) Hand-edited title / short_title (even containing "Speaker 1") must never be
        // overwritten, while description still updates.
        let m2_dir = root.join("m2");
        fs::create_dir_all(m2_dir.join("work")).unwrap();
        s.create_meeting(&Meeting {
            id: "m2".into(),
            title: "Speaker 1 custom title".into(),
            started_unix_ms: 2,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m2".into(),
        })
        .unwrap();
        s.set_meeting_title_edited("m2", true).unwrap();
        s.put_meeting_voices("m2", &[voice("t:A", vec![1.0, 0.0], 10_000)])
            .unwrap();
        fs::write(
            m2_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m2",
                "language": "en",
                "speakers": [
                    {"id": "t:A", "label": "Speaker 1", "kind": "voice", "track": "t"}
                ],
                "segments": []
            })
            .to_string(),
        )
        .unwrap();
        let draft2_json = serde_json::json!({
            "version": 1,
            "meeting_id": "m2",
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "en",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Speaker 1 agreed to ship.",
            "short_title": "Speaker 1 Q4 Launch Review",
            "short_title_edited": true,
            "items": [],
            "warnings": []
        })
        .to_string();
        fs::write(m2_dir.join("work").join("draft.json"), &draft2_json).unwrap();
        assign_voice(&s, "m2", "t:A", Some("ola"), 3).unwrap();
        assert!(sync_meeting_speaker_names(&s, "m2", &root, &[]).unwrap());

        let m2 = s.get_meeting("m2").unwrap().unwrap();
        assert_eq!(m2.meeting.title, "Speaker 1 custom title");
        let d2 = crate::draft::DraftFiles::new(&m2_dir).load().unwrap();
        assert_eq!(
            d2.short_title.as_deref(),
            Some("Speaker 1 Q4 Launch Review")
        );
        assert_eq!(d2.summary, "Ola agreed to ship.");
    }

    #[test]
    fn voice_display_names_uses_transcript_speaker_label_for_unnamed_voices() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("display-names-unnamed");
        let m_dir = root.join("m1");
        fs::create_dir_all(m_dir.join("work")).unwrap();
        s.create_meeting(&Meeting {
            id: "m1".into(),
            title: "Meeting 2026-11-13 14:00".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        s.create_participant("ola", "Ola", 1).unwrap();
        let mut v = voice("discord:SPEAKER_00", vec![1.0, 0.0], 10_000);
        v.label = "SPEAKER_00".into();
        s.put_meeting_voices("m1", &[v]).unwrap();
        fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "language": "en",
                "speakers": [
                    {"id": "discord:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "discord"}
                ],
                "segments": []
            })
            .to_string(),
        )
        .unwrap();

        // Unnamed voice resolves to transcript's "Speaker 1", NOT raw "SPEAKER_00".
        let voices_before = s.list_meeting_voices("m1").unwrap();
        let participants = s.list_participants().unwrap();
        let unnamed = voice_display_names(&voices_before, &participants, Some(&m_dir));
        assert_eq!(
            unnamed.get("discord:SPEAKER_00").map(String::as_str),
            Some("Speaker 1")
        );

        // Assign -> Ola, then unassign (None): diff must revert "Ola" -> "Speaker 1".
        assign_voice(&s, "m1", "discord:SPEAKER_00", Some("ola"), 2).unwrap();
        let named = voice_display_names(
            &s.list_meeting_voices("m1").unwrap(),
            &participants,
            Some(&m_dir),
        );
        assert_eq!(
            named.get("discord:SPEAKER_00").map(String::as_str),
            Some("Ola")
        );

        assign_voice(&s, "m1", "discord:SPEAKER_00", None, 3).unwrap();
        let reverted = voice_display_names(
            &s.list_meeting_voices("m1").unwrap(),
            &participants,
            Some(&m_dir),
        );
        assert_eq!(
            diff_voice_display_names(&named, &reverted),
            vec![("Ola".to_string(), "Speaker 1".to_string())]
        );
    }

    #[test]
    fn title_edited_in_store_protects_draft_short_title_even_when_short_title_edited_is_false() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("title-edited-blocks-draft-short-title");
        let m_dir = root.join("m1");
        fs::create_dir_all(m_dir.join("work")).unwrap();
        s.create_meeting(&Meeting {
            id: "m1".into(),
            title: "Meeting 2026-11-13 14:00".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        // User renamed the meeting in SQLite (or gave a custom title at recording start).
        s.rename_meeting("m1", "Speaker 1 custom title").unwrap();
        s.create_participant("ola", "Ola", 1).unwrap();
        s.put_meeting_voices("m1", &[voice("t:A", vec![1.0, 0.0], 10_000)])
            .unwrap();
        fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "language": "en",
                "speakers": [
                    {"id": "t:A", "label": "Speaker 1", "kind": "voice", "track": "t"}
                ],
                "segments": []
            })
            .to_string(),
        )
        .unwrap();
        // draft.json has short_title_edited: false (LLM-generated draft).
        let draft_json = serde_json::json!({
            "version": 1,
            "meeting_id": "m1",
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "en",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Speaker 1 agreed to ship.",
            "short_title": "Speaker 1 roadmap",
            "short_title_edited": false,
            "items": [],
            "warnings": []
        })
        .to_string();
        fs::write(m_dir.join("work").join("draft.json"), &draft_json).unwrap();

        assign_voice(&s, "m1", "t:A", Some("ola"), 2).unwrap();
        assert!(sync_meeting_speaker_names(&s, "m1", &root, &[]).unwrap());

        let m = s.get_meeting("m1").unwrap().unwrap();
        assert_eq!(m.meeting.title, "Speaker 1 custom title");
        let d = crate::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(
            d.short_title.as_deref(),
            Some("Speaker 1 roadmap"),
            "hand-edited meeting title must also prevent overwriting draft.short_title"
        );
        assert_eq!(d.summary, "Ola agreed to ship.");
    }

    #[test]
    fn diff_voice_display_names_skips_name_still_used_by_another_voice() {
        // Two merged voices both resolved to "Ola"; unmerging t:B reverts t:B to "Speaker 2"
        // while t:A remains "Ola" — must NOT emit ("Ola", "Speaker 2").
        let before = HashMap::from([
            ("t:A".to_string(), "Ola".to_string()),
            ("t:B".to_string(), "Ola".to_string()),
        ]);
        let after_unmerge = HashMap::from([
            ("t:A".to_string(), "Ola".to_string()),
            ("t:B".to_string(), "Speaker 2".to_string()),
        ]);
        assert!(diff_voice_display_names(&before, &after_unmerge).is_empty());

        // Renaming participant "Ola" -> "Aleksandra" changes both voices; emits a single pair.
        let after_rename = HashMap::from([
            ("t:A".to_string(), "Aleksandra".to_string()),
            ("t:B".to_string(), "Aleksandra".to_string()),
        ]);
        assert_eq!(
            diff_voice_display_names(&before, &after_rename),
            vec![("Ola".to_string(), "Aleksandra".to_string())]
        );
    }

    #[test]
    fn continuation_speaker_id_and_clips_reuse_earlier_voices_without_duplicates() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("cont-speaker-id");
        let m_dir = root.join("m1");
        fs::create_dir_all(m_dir.join("work/diarize")).unwrap();
        fs::create_dir_all(m_dir.join("pid-10")).unwrap();
        fs::create_dir_all(m_dir.join("pid-10-2")).unwrap();

        s.create_meeting(&Meeting {
            id: "m1".into(),
            title: "Standup".into(),
            started_unix_ms: 1,
            duration_ms: Some(25_000),
            state: MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        // Part 1 track (offset 0) and Part 2 continuation track (offset 10_000).
        s.upsert_track(
            "m1",
            &Track {
                name: "pid-10".into(),
                source: "process-loopback".into(),
                pid: None,
                offset_ms: 0.0,
                end_offset_ms: Some(10_000.0),
                total_samples: Some(160_000),
                ended: true,
            },
        )
        .unwrap();
        s.upsert_track(
            "m1",
            &Track {
                name: "pid-10-2".into(),
                source: "process-loopback".into(),
                pid: None,
                offset_ms: 10_000.0,
                end_offset_ms: Some(25_000.0),
                total_samples: Some(240_000),
                ended: true,
            },
        )
        .unwrap();
        s.add_continuation("m1", 10_000.0, 2).unwrap();

        // Write audio segments for clips verification.
        write_wav(&m_dir.join("pid-10/000000.wav"), &tone(160_000, 8_000)).unwrap();
        write_wav(&m_dir.join("pid-10-2/000000.wav"), &tone(240_000, 8_000)).unwrap();
        s.add_segment(
            "m1",
            &Segment {
                track: "pid-10".into(),
                segment: 0,
                file: "pid-10/000000.wav".into(),
                samples: 160_000,
                offset_ms: 0.0,
            },
        )
        .unwrap();
        s.add_segment(
            "m1",
            &Segment {
                track: "pid-10-2".into(),
                segment: 0,
                file: "pid-10-2/000000.wav".into(),
                samples: 240_000,
                offset_ms: 10_000.0,
            },
        )
        .unwrap();

        // Enrolled voice profile for Alice.
        s.create_participant("alice", "Alice", 1).unwrap();
        s.put_sample(
            "alice",
            &SampleRow {
                source_key: "prev/t:S0".into(),
                embedding: vec![1.0, 0.0, 0.0, 0.0],
                speech_ms: 20_000,
            },
            1,
        )
        .unwrap();

        // Part 1 diarization: SPEAKER_00 = Alice, SPEAKER_01 = unknown Bob.
        fs::write(
            m_dir.join("work/diarize/pid-10.json"),
            serde_json::json!({
                "track": "pid-10",
                "speakers": ["SPEAKER_00", "SPEAKER_01"],
                "turns": [
                    {"start_ms": 0, "end_ms": 4000, "speaker": "SPEAKER_00"},
                    {"start_ms": 5000, "end_ms": 9000, "speaker": "SPEAKER_01"}
                ],
                "embeddings": [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]]
            })
            .to_string(),
        )
        .unwrap();

        // Part 2 diarization: SPEAKER_00 = Bob (swapped!), SPEAKER_01 = Alice, SPEAKER_02 = new Charlie.
        fs::write(
            m_dir.join("work/diarize/pid-10-2.json"),
            serde_json::json!({
                "track": "pid-10-2",
                "speakers": ["SPEAKER_00", "SPEAKER_01", "SPEAKER_02"],
                "turns": [
                    {"start_ms": 10000, "end_ms": 14000, "speaker": "SPEAKER_00"},
                    {"start_ms": 15000, "end_ms": 19000, "speaker": "SPEAKER_01"},
                    {"start_ms": 20000, "end_ms": 24000, "speaker": "SPEAKER_02"}
                ],
                "embeddings": [
                    [0.05, 0.99, 0.0, 0.0],
                    [0.98, 0.05, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0]
                ]
            })
            .to_string(),
        )
        .unwrap();

        // The worker decides the aliases and writes them next to the transcript.
        fs::write(
            m_dir.join("work/diarize/speaker_centroids.json"),
            serde_json::json!({
                "version": 1,
                "threshold": 0.70,
                "aliases": {
                    "pid-10-2:SPEAKER_00": "pid-10:SPEAKER_01",
                    "pid-10-2:SPEAKER_01": "pid-10:SPEAKER_00"
                },
                "centroids": {}
            })
            .to_string(),
        )
        .unwrap();
        let count = run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
        assert_eq!(count, 3, "expected 3 canonical voices, not 5 duplicates");

        let voices = s.list_meeting_voices("m1").unwrap();
        let by_id: HashMap<&str, &VoiceRow> =
            voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
        assert_eq!(voices.len(), 3);

        // Alice (pid-10:SPEAKER_00) is auto-matched and combines speech_ms from both parts.
        let alice = by_id["pid-10:SPEAKER_00"];
        assert_eq!(alice.decision, VoiceDecision::Auto);
        assert_eq!(alice.assigned_participant.as_deref(), Some("alice"));
        assert_eq!(alice.speech_ms, 8_000);

        // Bob (pid-10:SPEAKER_01) stays one unknown voice with combined speech_ms.
        let bob = by_id["pid-10:SPEAKER_01"];
        assert_eq!(bob.decision, VoiceDecision::Unknown);
        assert_eq!(bob.speech_ms, 8_000);

        // Charlie (pid-10-2:SPEAKER_02) is a new voice.
        let charlie = by_id["pid-10-2:SPEAKER_02"];
        assert_eq!(charlie.decision, VoiceDecision::Unknown);
        assert_eq!(charlie.speech_ms, 4_000);

        // Clips are stored only under canonical voice ids and never exceed max_per_speaker.
        let clips_n = run_clips(&s, "m1", &root, &VoiceSettings::default(), 10).unwrap();
        assert!(clips_n >= 3);
        let clips = s.list_clips("m1").unwrap();
        let clip_voices: HashSet<&str> = clips.iter().map(|c| c.voice_id.as_str()).collect();
        assert!(clip_voices.contains("pid-10:SPEAKER_00"));
        assert!(clip_voices.contains("pid-10:SPEAKER_01"));
        assert!(clip_voices.contains("pid-10-2:SPEAKER_02"));
        assert!(!clip_voices.contains("pid-10-2:SPEAKER_00"));
        assert!(!clip_voices.contains("pid-10-2:SPEAKER_01"));

        // Manual decision on part 1 voice (Bob) survives reprocessing after continuation
        // and when speaker_centroids.json written by the worker is present.
        s.create_participant("bob", "Bob", 2).unwrap();
        assign_voice(&s, "m1", "pid-10:SPEAKER_01", Some("bob"), 11).unwrap();
        fs::write(
            m_dir.join("work/diarize/speaker_centroids.json"),
            serde_json::json!({
                "version": 1,
                "threshold": 0.70,
                "aliases": {
                    "pid-10-2:SPEAKER_00": "pid-10:SPEAKER_01",
                    "pid-10-2:SPEAKER_01": "pid-10:SPEAKER_00"
                },
                "centroids": {}
            })
            .to_string(),
        )
        .unwrap();
        let count_after = run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
        assert_eq!(count_after, 3);
        let voices_after = s.list_meeting_voices("m1").unwrap();
        let bob_after = voices_after
            .iter()
            .find(|v| v.voice_id == "pid-10:SPEAKER_01")
            .unwrap();
        assert!(bob_after.confirmed);
        assert_eq!(bob_after.assigned_participant.as_deref(), Some("bob"));
    }

    /// Two-part meeting `m1` (tracks `pid-10`, `pid-10-2`) with diarization on disk and no
    /// `speaker_centroids.json`, like a meeting processed before the worker wrote it.
    fn two_part_meeting(name: &str) -> (Store, crate::test_util::TestDir, PathBuf) {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir(name);
        let m_dir = root.join("m1");
        fs::create_dir_all(m_dir.join("work/diarize")).unwrap();
        s.create_meeting(&Meeting {
            id: "m1".into(),
            title: "Standup".into(),
            started_unix_ms: 1,
            duration_ms: Some(25_000),
            state: MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        for (track, offset, end) in [("pid-10", 0.0, 10_000.0), ("pid-10-2", 10_000.0, 25_000.0)] {
            s.upsert_track(
                "m1",
                &Track {
                    name: track.into(),
                    source: "process-loopback".into(),
                    pid: None,
                    offset_ms: offset,
                    end_offset_ms: Some(end),
                    total_samples: Some(160_000),
                    ended: true,
                },
            )
            .unwrap();
        }
        s.add_continuation("m1", 10_000.0, 2).unwrap();
        s.create_participant("ola", "Ola", 1).unwrap();
        s.create_participant("jan", "Jan", 1).unwrap();
        fs::write(
            m_dir.join("work/diarize/pid-10.json"),
            serde_json::json!({
                "speakers": ["SPEAKER_00", "SPEAKER_01"],
                "turns": [
                    {"start_ms": 0, "end_ms": 4000, "speaker": "SPEAKER_00"},
                    {"start_ms": 5000, "end_ms": 9000, "speaker": "SPEAKER_01"}
                ],
                "embeddings": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            m_dir.join("work/diarize/pid-10-2.json"),
            serde_json::json!({
                "speakers": ["SPEAKER_00", "SPEAKER_01", "SPEAKER_02"],
                "turns": [
                    {"start_ms": 10000, "end_ms": 14000, "speaker": "SPEAKER_00"},
                    {"start_ms": 15000, "end_ms": 19000, "speaker": "SPEAKER_01"},
                    {"start_ms": 20000, "end_ms": 24000, "speaker": "SPEAKER_02"}
                ],
                "embeddings": [[0.05, 0.99, 0.0], [0.98, 0.05, 0.0], [0.0, 0.0, 1.0]]
            })
            .to_string(),
        )
        .unwrap();
        (s, root, m_dir)
    }

    fn write_aliases(m_dir: &Path) {
        fs::write(
            m_dir.join("work/diarize/speaker_centroids.json"),
            serde_json::json!({
                "version": 1,
                "aliases": {
                    "pid-10-2:SPEAKER_00": "pid-10:SPEAKER_01",
                    "pid-10-2:SPEAKER_01": "pid-10:SPEAKER_00"
                },
                "centroids": {}
            })
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn corrupt_or_unknown_centroids_file_is_ignored_not_fatal() {
        let (s, _root, m_dir) = two_part_meeting("cont-corrupt");
        let path = m_dir.join("work/diarize/speaker_centroids.json");
        for text in [
            "{ not json",
            r#"{"version": 99, "aliases": {"pid-10-2:SPEAKER_00": "pid-10:SPEAKER_01"}}"#,
            r#"{"aliases": ["wrong", "shape"]}"#,
        ] {
            fs::write(&path, text).unwrap();
            let count = run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
            assert_eq!(count, 5, "no aliases: every raw voice stays its own row");
        }
    }

    #[test]
    fn missing_centroids_file_means_no_aliases_even_with_matching_embeddings() {
        // The transcript of such a meeting still has raw ids, so the voices must too.
        let (s, _root, m_dir) = two_part_meeting("cont-nofile");
        let count = run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
        assert_eq!(count, 5);
        let ids: HashSet<String> = s
            .list_meeting_voices("m1")
            .unwrap()
            .into_iter()
            .map(|v| v.voice_id)
            .collect();
        assert!(ids.contains("pid-10-2:SPEAKER_00"));
        assert!(ids.contains("pid-10-2:SPEAKER_01"));
    }

    #[test]
    fn reprocessing_carries_manual_naming_and_merges_from_raw_rows_to_canonical_rows() {
        let (s, _root, m_dir) = two_part_meeting("cont-carry");
        run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
        // The user named raw part-2 voice 00 (Bob-like voice, alias of pid-10:SPEAKER_01) and
        // merged the new voice 02 into raw part-2 voice 01 (alias of pid-10:SPEAKER_00).
        assign_voice(&s, "m1", "pid-10-2:SPEAKER_00", Some("jan"), 5).unwrap();
        assert!(merge_voice(
            &s,
            "m1",
            "pid-10-2:SPEAKER_02",
            Some("pid-10-2:SPEAKER_01"),
            6
        )
        .unwrap());

        write_aliases(&m_dir);
        let count = run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
        assert_eq!(count, 3);
        let voices = s.list_meeting_voices("m1").unwrap();
        let by_id: HashMap<&str, &VoiceRow> =
            voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
        assert!(!by_id.contains_key("pid-10-2:SPEAKER_00"));
        let jan = by_id["pid-10:SPEAKER_01"];
        assert!(jan.confirmed && !jan.auto_confirmed);
        assert_eq!(jan.assigned_participant.as_deref(), Some("jan"));
        assert_eq!(
            by_id["pid-10-2:SPEAKER_02"].merged_into.as_deref(),
            Some("pid-10:SPEAKER_00"),
            "merge target follows the alias"
        );
    }

    #[test]
    fn an_alias_never_overrides_a_manual_decision_on_a_different_person() {
        let (s, _root, m_dir) = two_part_meeting("cont-conflict");
        run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
        assign_voice(&s, "m1", "pid-10:SPEAKER_01", Some("ola"), 5).unwrap();
        assign_voice(&s, "m1", "pid-10-2:SPEAKER_00", Some("jan"), 6).unwrap();

        write_aliases(&m_dir);
        let count = run_speaker_id(&s, "m1", &m_dir, &VoiceSettings::default()).unwrap();
        // The conflicting pair stays separate; the other alias still folds.
        assert_eq!(count, 4);
        let voices = s.list_meeting_voices("m1").unwrap();
        let by_id: HashMap<&str, &VoiceRow> =
            voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
        assert_eq!(
            by_id["pid-10:SPEAKER_01"].assigned_participant.as_deref(),
            Some("ola")
        );
        assert_eq!(
            by_id["pid-10-2:SPEAKER_00"].assigned_participant.as_deref(),
            Some("jan")
        );
        assert!(!by_id.contains_key("pid-10-2:SPEAKER_01"));
    }

    #[test]
    fn sample_cap_drops_lowest_quality_auto_and_clip_file_and_recomputes_centroid() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sample-cap-trim");
        s.create_participant("p1", "Alice", 1).unwrap();

        // 1 manual enrollment (shorter than auto samples, must never be deleted).
        s.put_sample(
            "p1",
            &SampleRow {
                source_key: "manual_enroll".into(),
                embedding: vec![1.0, 0.0],
                speech_ms: 6_000,
            },
            1,
        )
        .unwrap();

        // Create 3 meetings with clips on disk for automatic samples.
        let meetings = [
            ("m1", 8_000u64, vec![0.0f32, 1.0]), // lowest-quality auto -> should be dropped
            ("m2", 15_000u64, vec![1.0f32, 0.0]), // kept
            ("m3", 20_000u64, vec![1.0f32, 0.0]), // triggers cap of 3
        ];
        for (idx, (mid, speech_ms, emb)) in meetings.iter().enumerate() {
            s.create_meeting(&Meeting {
                id: (*mid).into(),
                title: (*mid).into(),
                started_unix_ms: (idx as i64 + 1) * 1000,
                duration_ms: Some(30_000),
                state: MeetingState::Stopped,
                dir: (*mid).into(),
            })
            .unwrap();
            s.put_meeting_voices(
                mid,
                &[VoiceRow {
                    voice_id: "sys:SPEAKER_00".into(),
                    track: "sys".into(),
                    label: "SPEAKER_00".into(),
                    embedding: emb.clone(),
                    speech_ms: *speech_ms,
                    decision: VoiceDecision::Unknown,
                    score: None,
                    matched_participant: None,
                    assigned_participant: None,
                    confirmed: false,
                    auto_confirmed: false,
                    merged_into: None,
                }],
            )
            .unwrap();
            let clip_rel = format!("{mid}/clips/sys_SPEAKER_00-0.wav");
            let clip_abs = root.join(&clip_rel);
            fs::create_dir_all(clip_abs.parent().unwrap()).unwrap();
            fs::write(&clip_abs, b"RIFFdemo").unwrap();
            s.replace_clips(
                mid,
                "sys:SPEAKER_00",
                &[ClipRow {
                    voice_id: "sys:SPEAKER_00".into(),
                    idx: 0,
                    file: clip_rel,
                    start_ms: 0,
                    end_ms: 2_000,
                    text: "hello".into(),
                }],
                (idx as i64 + 1) * 1000,
            )
            .unwrap();
        }

        // Assign m1 and m2 with limit = 3 -> fills all 3 slots (manual + m1 + m2).
        assign_voice_with_limit(
            &s,
            "m1",
            "sys:SPEAKER_00",
            Some("p1"),
            10,
            0.75,
            3,
            Some(&root),
        )
        .unwrap();
        assign_voice_with_limit(
            &s,
            "m2",
            "sys:SPEAKER_00",
            Some("p1"),
            20,
            0.75,
            3,
            Some(&root),
        )
        .unwrap();
        assert_eq!(s.samples_of("p1").unwrap().len(), 3);
        let centroid_before = load_profiles(&s).unwrap()[0].centroid.clone();
        assert!(
            centroid_before[1] > 0.1,
            "m1 [0,1] should pull centroid before trim"
        );

        // Assign m3 with limit = 3 -> drops m1 (lowest speech_ms auto), deletes m1's clip file
        // and clip row, keeps manual_enroll and m2, and recomputes centroid cleanly.
        assign_voice_with_limit(
            &s,
            "m3",
            "sys:SPEAKER_00",
            Some("p1"),
            30,
            0.75,
            3,
            Some(&root),
        )
        .unwrap();

        let keys: Vec<String> = s
            .samples_of("p1")
            .unwrap()
            .into_iter()
            .map(|r| r.source_key)
            .collect();
        assert_eq!(keys.len(), 3);
        assert!(keys.contains(&"manual_enroll".to_string()));
        assert!(keys.contains(&"m2/sys:SPEAKER_00".to_string()));
        assert!(keys.contains(&"m3/sys:SPEAKER_00".to_string()));
        assert!(!keys.contains(&"m1/sys:SPEAKER_00".to_string()));

        // m1 clip row and file are deleted; m2 and m3 clips remain intact.
        assert!(s.list_clips("m1").unwrap().is_empty());
        assert!(!root.join("m1/clips/sys_SPEAKER_00-0.wav").exists());
        assert!(root.join("m2/clips/sys_SPEAKER_00-0.wav").exists());
        assert!(root.join("m3/clips/sys_SPEAKER_00-0.wav").exists());

        // Recomputed centroid reflects only [1, 0] samples (manual + m2 + m3).
        let centroid_after = load_profiles(&s).unwrap()[0].centroid.clone();
        assert!((centroid_after[0] - 1.0).abs() < 1e-5);
        assert!(centroid_after[1].abs() < 1e-5);
    }

    #[test]
    fn sample_cap_all_manual_never_deletes_manual_or_adds_auto() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sample-cap-manual-only");
        s.create_participant("p1", "Bob", 1).unwrap();
        for key in ["manual_enroll", "manual_enroll:2", "manual_enroll:3"] {
            s.put_sample(
                "p1",
                &SampleRow {
                    source_key: key.into(),
                    embedding: vec![1.0, 0.0],
                    speech_ms: 10_000,
                },
                1,
            )
            .unwrap();
        }
        s.create_meeting(&Meeting {
            id: "m1".into(),
            title: "m1".into(),
            started_unix_ms: 1000,
            duration_ms: Some(60_000),
            state: MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        s.put_meeting_voices(
            "m1",
            &[VoiceRow {
                voice_id: "sys:SPEAKER_00".into(),
                track: "sys".into(),
                label: "SPEAKER_00".into(),
                embedding: vec![0.0, 1.0],
                speech_ms: 60_000,
                decision: VoiceDecision::Unknown,
                score: None,
                matched_participant: None,
                assigned_participant: None,
                confirmed: false,
                auto_confirmed: false,
                merged_into: None,
            }],
        )
        .unwrap();

        assign_voice_with_limit(
            &s,
            "m1",
            "sys:SPEAKER_00",
            Some("p1"),
            10,
            0.75,
            3,
            Some(&root),
        )
        .unwrap();

        let keys: Vec<String> = s
            .samples_of("p1")
            .unwrap()
            .into_iter()
            .map(|r| r.source_key)
            .collect();
        assert_eq!(
            keys,
            vec!["manual_enroll", "manual_enroll:2", "manual_enroll:3"]
        );
    }

    /// A stopped meeting with one more voice (assigned to nobody) and a clip file on disk.
    fn seed_voice(s: &Store, root: &Path, mid: &str, voice_id: &str, ms: u64, emb: &[f32]) {
        if s.get_meeting(mid).unwrap().is_none() {
            s.create_meeting(&Meeting {
                id: mid.into(),
                title: mid.into(),
                started_unix_ms: 1000,
                duration_ms: Some(30_000),
                state: MeetingState::Stopped,
                dir: mid.into(),
            })
            .unwrap();
        }
        let mut rows = s.list_meeting_voices(mid).unwrap();
        rows.push(voice(voice_id, emb.to_vec(), ms));
        s.put_meeting_voices(mid, &rows).unwrap();
        let rel = format!("{mid}/clips/{}-0.wav", voice_id.replace(':', "_"));
        let abs = root.join(&rel);
        fs::create_dir_all(abs.parent().unwrap()).unwrap();
        fs::write(&abs, b"RIFFdemo").unwrap();
        s.replace_clips(
            mid,
            voice_id,
            &[ClipRow {
                voice_id: voice_id.into(),
                idx: 0,
                file: rel,
                start_ms: 0,
                end_ms: 1_000,
                text: String::new(),
            }],
            1,
        )
        .unwrap();
    }

    fn put_auto_sample(s: &Store, pid: &str, mid: &str, voice_id: &str, ms: u64, at: i64) {
        s.put_sample(
            pid,
            &SampleRow {
                source_key: format!("{mid}/{voice_id}"),
                embedding: vec![1.0, 0.0],
                speech_ms: ms,
            },
            at,
        )
        .unwrap();
    }

    fn sample_keys(s: &Store, pid: &str) -> Vec<String> {
        let mut keys: Vec<String> = s
            .samples_of(pid)
            .unwrap()
            .into_iter()
            .map(|r| r.source_key)
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn surplus_profile_over_limit_is_trimmed_automatically_when_adding_sample() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("auto-trim-surplus");
        s.create_participant("p1", "Carol", 1).unwrap();
        for i in 0..12u64 {
            let mid = format!("old{i}");
            seed_voice(&s, &root, &mid, "sys:S0", 6_000 + i * 100, &[1.0, 0.0]);
            put_auto_sample(&s, "p1", &mid, "sys:S0", 6_000 + i * 100, i as i64 + 1);
        }
        // Adding a shorter newcomer still trims the surplus down to the limit (5), keeping the 5 strongest.
        seed_voice(&s, &root, "new1", "sys:S0", 5_100, &[1.0, 0.0]);
        assign_voice_with_limit(&s, "new1", "sys:S0", Some("p1"), 50, 0.75, 5, Some(&root))
            .unwrap();
        let keys = sample_keys(&s, "p1");
        assert_eq!(keys.len(), 5);
        assert!(!keys.contains(&"old0/sys:S0".to_string()));
        assert!(keys.contains(&"old11/sys:S0".to_string()));
        assert!(!root.join("old0/clips/sys_S0-0.wav").exists());
        assert!(root.join("old11/clips/sys_S0-0.wav").exists());

        // Adding a stronger newcomer replaces the weakest of the remaining 5 and stays at 5.
        seed_voice(&s, &root, "new2", "sys:S0", 90_000, &[1.0, 0.0]);
        assign_voice_with_limit(&s, "new2", "sys:S0", Some("p1"), 60, 0.75, 5, Some(&root))
            .unwrap();
        let keys = sample_keys(&s, "p1");
        assert_eq!(keys.len(), 5);
        assert!(keys.contains(&"new2/sys:S0".to_string()));
        assert!(!keys.contains(&"old7/sys:S0".to_string()));
        assert!(!root.join("old7/clips/sys_S0-0.wav").exists());
    }

    #[test]
    fn snippet_for_clip_falls_back_to_segment_text_and_nearest_segment() {
        let raw = RawTranscript {
            version: 1,
            meeting_id: "m1".into(),
            language: "en".into(),
            speakers: vec![],
            continuations: vec![],
            segments: vec![
                crate::transcript::RawSegment {
                    id: 1,
                    start_ms: 1_000,
                    end_ms: 4_000,
                    track: "sys".into(),
                    speaker: "sys:SPEAKER_00".into(),
                    text: "We ship on Friday.".into(),
                    words: vec![],
                },
                crate::transcript::RawSegment {
                    id: 2,
                    start_ms: 10_000,
                    end_ms: 13_000,
                    track: "sys".into(),
                    speaker: "sys:SPEAKER_01".into(),
                    text: "Sounds good to me.".into(),
                    words: vec![],
                },
            ],
        };
        // Overlapping segment without word-level timestamps falls back to segment text.
        assert_eq!(
            snippet_for_clip(&raw, "sys:SPEAKER_00", "sys", 2_000, 3_500),
            "We ship on Friday."
        );
        // Non-overlapping time window falls back to the nearest segment for that speaker.
        assert_eq!(
            snippet_for_clip(&raw, "sys:SPEAKER_01", "sys", 7_500, 9_000),
            "Sounds good to me."
        );
    }

    #[test]
    fn snippet_for_clip_never_borrows_from_another_speaker_or_track_or_touching_boundary() {
        let raw = RawTranscript {
            version: 1,
            meeting_id: "m1".into(),
            language: "en".into(),
            speakers: vec![],
            continuations: vec![],
            segments: vec![
                crate::transcript::RawSegment {
                    id: 1,
                    start_ms: 1_000,
                    end_ms: 4_000,
                    track: "sys".into(),
                    speaker: "sys:SPEAKER_00".into(),
                    text: "Speaker zero line.".into(),
                    words: vec![],
                },
                crate::transcript::RawSegment {
                    id: 2,
                    start_ms: 1_000,
                    end_ms: 4_000,
                    track: "sys".into(),
                    speaker: "sys:SPEAKER_01".into(),
                    text: "Speaker one overlap.".into(),
                    words: vec![crate::transcript::Word {
                        start_ms: 1_500,
                        end_ms: 2_500,
                        text: "other".into(),
                    }],
                },
                crate::transcript::RawSegment {
                    id: 3,
                    start_ms: 4_000,
                    end_ms: 6_000,
                    track: "sys".into(),
                    speaker: "sys:SPEAKER_00".into(),
                    text: "Touching next segment.".into(),
                    words: vec![],
                },
                crate::transcript::RawSegment {
                    id: 4,
                    start_ms: 30_000,
                    end_ms: 32_000,
                    track: "mic".into(),
                    speaker: "mic:SPEAKER_00".into(),
                    text: "Mic track line.".into(),
                    words: vec![],
                },
            ],
        };

        // Speaker 00's own segment text beats speaker 01's word-level timestamps on the same track.
        assert_eq!(
            snippet_for_clip(&raw, "sys:SPEAKER_00", "sys", 1_500, 3_000),
            "Speaker zero line."
        );
        // Touching boundary (end_ms == 4_000 == next.start_ms) must NOT pull in segment 3.
        assert_eq!(
            snippet_for_clip(&raw, "sys:SPEAKER_00", "sys", 2_000, 4_000),
            "Speaker zero line."
        );
        // Silent clip for an unknown/distant speaker must NOT borrow from another speaker or track.
        assert_eq!(
            snippet_for_clip(&raw, "sys:SPEAKER_02", "sys", 1_500, 3_000),
            ""
        );
        assert_eq!(
            snippet_for_clip(&raw, "sys:SPEAKER_00", "sys", 30_500, 31_500),
            ""
        );
    }

    #[test]
    fn two_voices_of_one_person_in_one_meeting_do_not_evict_each_other() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("two-voices");
        s.create_participant("p1", "Dana", 1).unwrap();
        seed_voice(&s, &root, "old1", "sys:S0", 6_000, &[1.0, 0.0]);
        seed_voice(&s, &root, "old2", "sys:S0", 7_000, &[1.0, 0.0]);
        put_auto_sample(&s, "p1", "old1", "sys:S0", 6_000, 1);
        put_auto_sample(&s, "p1", "old2", "sys:S0", 7_000, 2);
        seed_voice(&s, &root, "cur", "sys:S0", 50_000, &[1.0, 0.0]);
        seed_voice(&s, &root, "cur", "mic:S1", 60_000, &[1.0, 0.0]);

        assign_voice_with_limit(&s, "cur", "sys:S0", Some("p1"), 10, 0.75, 2, Some(&root)).unwrap();
        assign_voice_with_limit(&s, "cur", "mic:S1", Some("p1"), 20, 0.75, 2, Some(&root)).unwrap();

        assert_eq!(
            sample_keys(&s, "p1"),
            vec!["cur/mic:S1".to_string(), "cur/sys:S0".to_string()]
        );
        // The clips of the current meeting are untouched; the replaced old ones are gone.
        assert!(root.join("cur/clips/sys_S0-0.wav").exists());
        assert!(root.join("cur/clips/mic_S1-0.wav").exists());
        assert_eq!(s.list_clips("cur").unwrap().len(), 2);
        assert!(!root.join("old1/clips/sys_S0-0.wav").exists());
        assert!(!root.join("old2/clips/sys_S0-0.wav").exists());
    }

    #[test]
    fn without_a_recordings_root_clip_rows_are_kept() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("no-root");
        s.create_participant("p1", "Eve", 1).unwrap();
        seed_voice(&s, &root, "old1", "sys:S0", 6_000, &[1.0, 0.0]);
        put_auto_sample(&s, "p1", "old1", "sys:S0", 6_000, 1);
        seed_voice(&s, &root, "new", "sys:S0", 50_000, &[1.0, 0.0]);
        assign_voice_with_limit(&s, "new", "sys:S0", Some("p1"), 10, 0.75, 1, None).unwrap();
        assert_eq!(sample_keys(&s, "p1"), vec!["new/sys:S0".to_string()]);
        assert_eq!(s.list_clips("old1").unwrap().len(), 1);
        assert!(root.join("old1/clips/sys_S0-0.wav").exists());
    }

    #[test]
    fn remove_files_rejects_absolute_and_parent_paths() {
        let root = tempdir("remove-files-paths");
        let outside = tempdir("remove-files-outside");
        let victim = outside.join("victim.wav");
        fs::write(&victim, b"keep").unwrap();
        fs::create_dir_all(root.join("m/clips")).unwrap();
        fs::write(root.join("m/clips/ok.wav"), b"x").unwrap();
        let escaping =
            "../".to_string() + outside.file_name().unwrap().to_str().unwrap() + "/victim.wav";
        let removed = remove_files(
            &root,
            &[
                victim.to_string_lossy().into_owned(),
                escaping,
                "m/../../escape.wav".into(),
                String::new(),
                "m/clips/ok.wav".into(),
            ],
        );
        assert_eq!(removed, 1);
        assert!(victim.exists(), "files outside the root must survive");
        assert!(!root.join("m/clips/ok.wav").exists());
    }

    #[test]
    fn trim_now_removes_only_weakest_auto_samples_and_their_clips() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("trim-now");
        s.create_participant("p1", "Frank", 1).unwrap();
        s.create_participant("p2", "Gina", 2).unwrap();
        s.put_sample(
            "p1",
            &SampleRow {
                source_key: "manual_enroll".into(),
                embedding: vec![1.0, 0.0],
                speech_ms: 5_000,
            },
            1,
        )
        .unwrap();
        for i in 0..7u64 {
            let mid = format!("a{i}");
            seed_voice(&s, &root, &mid, "sys:S0", 6_000 + i * 1_000, &[1.0, 0.0]);
            put_auto_sample(&s, "p1", &mid, "sys:S0", 6_000 + i * 1_000, i as i64 + 2);
        }
        for i in 0..3u64 {
            let mid = format!("b{i}");
            seed_voice(&s, &root, &mid, "sys:S0", 9_000, &[1.0, 0.0]);
            put_auto_sample(&s, "p2", &mid, "sys:S0", 9_000, i as i64 + 1);
        }

        let preview = preview_trim(&s, 5).unwrap();
        assert_eq!(preview.samples, 3);
        assert_eq!(preview.clips, 3);
        assert_eq!(preview.people.len(), 1);
        assert_eq!(preview.people[0].name, "Frank");
        // The preview changes nothing.
        assert_eq!(s.samples_of("p1").unwrap().len(), 8);

        let done = trim_profiles(&s, 5, &root).unwrap();
        assert_eq!(done, preview);
        let keys = sample_keys(&s, "p1");
        assert_eq!(keys.len(), 5);
        assert!(keys.contains(&"manual_enroll".to_string()));
        for gone in ["a0", "a1", "a2"] {
            assert!(!keys.contains(&format!("{gone}/sys:S0")));
            assert!(!root.join(format!("{gone}/clips/sys_S0-0.wav")).exists());
        }
        assert!(root.join("a3/clips/sys_S0-0.wav").exists());
        // The person under the limit is untouched.
        assert_eq!(s.samples_of("p2").unwrap().len(), 3);
        assert!(root.join("b0/clips/sys_S0-0.wav").exists());
        // A second run has nothing left to do.
        assert!(preview_trim(&s, 5).unwrap().people.is_empty());
    }

    #[test]
    fn trim_now_never_removes_manual_samples() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("trim-now-manual");
        s.create_participant("p1", "Hank", 1).unwrap();
        for key in ["manual_enroll", "manual_enroll:2", "manual_enroll:3"] {
            s.put_sample(
                "p1",
                &SampleRow {
                    source_key: key.into(),
                    embedding: vec![1.0, 0.0],
                    speech_ms: 9_000,
                },
                1,
            )
            .unwrap();
        }
        assert!(preview_trim(&s, 1).unwrap().people.is_empty());
        let done = trim_profiles(&s, 1, &root).unwrap();
        assert_eq!(done.samples, 0);
        assert_eq!(s.samples_of("p1").unwrap().len(), 3);
    }

    #[test]
    fn apply_speaker_sync_files_resolves_speaker_nn_placeholders_and_items_after_reduce() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sync-placeholders-reduce");
        let m_dir = root.join("m1");
        fs::create_dir_all(m_dir.join("work")).unwrap();
        s.create_meeting(&Meeting {
            id: "m1".into(),
            title: "Speaker_01 sync".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        s.create_participant("alice", "Alice Example", 1).unwrap();
        s.add_participant_to_project("alice", "NOMAD", Some("alice"), 1)
            .unwrap();
        let mut v1 = voice("system:SPEAKER_01", vec![1.0, 0.0], 10_000);
        v1.track = "system".into();
        v1.label = "SPEAKER_01".into();
        let mut v2 = voice("system:SPEAKER_02", vec![0.0, 1.0], 8_000);
        v2.track = "system".into();
        v2.label = "SPEAKER_02".into();
        s.put_meeting_voices("m1", &[v1, v2]).unwrap();
        assign_voice(&s, "m1", "system:SPEAKER_01", Some("alice"), 2).unwrap();

        let draft_json = serde_json::json!({
            "version": 1,
            "meeting_id": "m1",
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "en",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Speaker_01 and Speaker_02 reviewed the backlog.",
            "short_title": "Speaker_01 backlog review",
            "items": [
                {
                    "id": "i1",
                    "type": "task",
                    "text": "Speaker_01 prepares the release",
                    "assignee": null,
                    "assignee_name": "Speaker_01",
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": null,
                    "relates_to": null,
                    "source": null,
                    "edited": false
                },
                {
                    "id": "i2",
                    "type": "task",
                    "text": "Speaker_02 checks staging",
                    "assignee": null,
                    "assignee_name": "Speaker_02",
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": null,
                    "relates_to": null,
                    "source": null,
                    "edited": false
                }
            ],
            "warnings": []
        })
        .to_string();
        fs::write(m_dir.join("work").join("draft.json"), &draft_json).unwrap();
        fs::write(
            m_dir.join("work").join("draft.base.sha256"),
            crate::draft::sha256_hex(draft_json.as_bytes()),
        )
        .unwrap();

        let snap = collect_speaker_sync_snapshot(&s, "m1", &root)
            .unwrap()
            .unwrap();
        let (changed, new_title) = apply_speaker_sync_files(&snap, &[]).unwrap();
        assert!(changed);
        assert_eq!(new_title.as_deref(), Some("Alice Example sync"));

        let df = crate::draft::DraftFiles::new(&m_dir);
        let updated = df.load().unwrap();
        assert_eq!(
            updated.summary,
            "Alice Example and Speaker_02 reviewed the backlog."
        );
        assert_eq!(updated.items[0].text, "Alice Example prepares the release");
        assert_eq!(updated.items[0].assignee.as_deref(), Some("alice"));
        assert_eq!(updated.items[0].assignee_name, None);
        assert_eq!(updated.items[1].assignee, None);
        assert_eq!(
            updated.items[1].assignee_name.as_deref(),
            Some("Speaker_02")
        );
        assert!(!df.has_user_edits().unwrap());
    }

    fn sync_test_meeting(s: &Store, root: &Path, name: &str) -> PathBuf {
        let m_dir = root.join(name);
        fs::create_dir_all(m_dir.join("work")).unwrap();
        s.create_meeting(&Meeting {
            id: name.into(),
            title: "Weekly".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: name.into(),
        })
        .unwrap();
        m_dir
    }

    fn sync_test_draft(meeting_id: &str, summary: &str, items: serde_json::Value) -> String {
        serde_json::json!({
            "version": 1,
            "meeting_id": meeting_id,
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "pl",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": summary,
            "short_title": "Weekly review",
            "items": items,
            "warnings": [{
                "code": "assignee_unknown",
                "message": "assignee 'Kasia' is not a participant",
                "t_start_ms": 100,
                "t_end_ms": 200
            }]
        })
        .to_string()
    }

    fn write_sync_test_draft(m_dir: &Path, json: &str) {
        fs::write(m_dir.join("work").join("draft.json"), json).unwrap();
        fs::write(
            m_dir.join("work").join("draft.base.sha256"),
            crate::draft::sha256_hex(json.as_bytes()),
        )
        .unwrap();
    }

    fn task_json(
        id: &str,
        assignee_name: Option<&str>,
        speaker: &str,
        t: u64,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "type": "task",
            "text": "Prepare the plan",
            "assignee": null,
            "assignee_name": assignee_name,
            "due": null,
            "certainty": { "assignee": "unknown", "due": "unknown" },
            "section": null,
            "relates_to": null,
            "source": {
                "track": speaker.split(':').next().unwrap(),
                "speaker": speaker,
                "t_start_ms": t,
                "t_end_ms": t + 100,
                "quote": "Ja przygotuję plan.",
                "verified": true,
                "match": 0.9
            },
            "edited": false
        })
    }

    #[test]
    fn reduce_sync_only_uses_participants_of_the_meeting_project() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sync-project-scope");
        let m_dir = sync_test_meeting(&s, &root, "m1");
        s.create_participant("alice", "Alice Example", 1).unwrap();
        s.create_participant("kasia", "Kasia Nowak", 1).unwrap();
        s.create_participant("owner", "Olek Owner", 1).unwrap();
        s.add_participant_to_project("alice", "NOMAD", Some("alice"), 1)
            .unwrap();
        s.add_participant_to_project("kasia", "OTHER", Some("kasia"), 1)
            .unwrap();
        // The owner is in two projects: the global id differs from the NOMAD slug.
        s.add_participant_to_project("owner", "NOMAD", Some("olek"), 1)
            .unwrap();
        s.add_participant_to_project("owner", "OTHER", Some("owner-other"), 1)
            .unwrap();
        let mut v1 = voice("system:SPEAKER_01", vec![1.0, 0.0], 10_000);
        v1.track = "system".into();
        v1.label = "SPEAKER_01".into();
        s.put_meeting_voices("m1", &[v1]).unwrap();
        assign_voice(&s, "m1", "system:SPEAKER_01", Some("owner"), 2).unwrap();

        // i1: an outsider named Kasia (only a participant of another project).
        // i2: an unassigned first-person task of the confirmed owner voice.
        let mut outsider = task_json("i1", Some("Kasia"), "system:SPEAKER_01", 100);
        outsider["source"]["quote"] = "Kasia will prepare the plan.".into();
        let draft = sync_test_draft(
            "m1",
            "Weekly sync.",
            serde_json::json!([outsider, task_json("i2", None, "system:SPEAKER_01", 300)]),
        );
        write_sync_test_draft(&m_dir, &draft);

        let snap = collect_speaker_sync_snapshot(&s, "m1", &root)
            .unwrap()
            .unwrap();
        assert_eq!(snap.cycle_participants.len(), 2);
        apply_speaker_sync_files(&snap, &[]).unwrap();

        let d = crate::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d.items[0].assignee, None, "an outsider is not matched");
        assert_eq!(d.items[0].assignee_name.as_deref(), Some("Kasia"));
        assert!(
            d.warnings.iter().any(|w| w.message.contains("Kasia")),
            "the outsider warning stays"
        );
        assert_eq!(
            d.items[1].assignee.as_deref(),
            Some("olek"),
            "the project slug is used, not the global id"
        );
    }

    #[test]
    fn reduce_sync_with_empty_project_never_falls_back_to_all_participants() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sync-empty-project");
        let m_dir = sync_test_meeting(&s, &root, "m1");
        s.create_participant("kasia", "Kasia Nowak", 1).unwrap();
        s.add_participant_to_project("kasia", "OTHER", Some("kasia"), 1)
            .unwrap();
        let mut v1 = voice("system:SPEAKER_01", vec![1.0, 0.0], 10_000);
        v1.track = "system".into();
        v1.label = "SPEAKER_01".into();
        s.put_meeting_voices("m1", &[v1]).unwrap();
        assign_voice(&s, "m1", "system:SPEAKER_01", Some("kasia"), 2).unwrap();
        let draft = sync_test_draft(
            "m1",
            "Weekly sync.",
            serde_json::json!([task_json("i1", Some("Kasia"), "system:SPEAKER_01", 100)]),
        );
        write_sync_test_draft(&m_dir, &draft);
        let snap = collect_speaker_sync_snapshot(&s, "m1", &root)
            .unwrap()
            .unwrap();
        assert!(
            snap.cycle_participants.is_empty(),
            "kasia belongs to another project"
        );
        apply_speaker_sync_files(&snap, &[]).unwrap();
        let d = crate::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d.items[0].assignee, None);
    }

    #[test]
    fn reduce_sync_keeps_bare_placeholder_when_the_number_collides_across_tracks() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sync-collision");
        let m_dir = sync_test_meeting(&s, &root, "m1");
        s.create_participant("alice", "Alice Example", 1).unwrap();
        s.add_participant_to_project("alice", "NOMAD", Some("alice"), 1)
            .unwrap();
        let mut sys = voice("system:SPEAKER_01", vec![1.0, 0.0], 10_000);
        sys.track = "system".into();
        sys.label = "SPEAKER_01".into();
        let mut mic = voice("mic:SPEAKER_01", vec![0.0, 1.0], 10_000);
        mic.track = "mic".into();
        mic.label = "SPEAKER_01".into();
        s.put_meeting_voices("m1", &[sys, mic]).unwrap();
        assign_voice(&s, "m1", "system:SPEAKER_01", Some("alice"), 2).unwrap();
        let draft = sync_test_draft(
            "m1",
            "Speaker_01 opened the meeting.",
            serde_json::json!([task_json("i1", Some("Speaker_01"), "mic:SPEAKER_01", 100)]),
        );
        write_sync_test_draft(&m_dir, &draft);
        let snap = collect_speaker_sync_snapshot(&s, "m1", &root)
            .unwrap()
            .unwrap();
        apply_speaker_sync_files(&snap, &[]).unwrap();
        let d = crate::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d.items[0].assignee, None, "the mic speaker is not Alice");
        assert_eq!(d.items[0].assignee_name.as_deref(), Some("Speaker_01"));
        assert_eq!(d.summary, "Speaker_01 opened the meeting.");
    }

    #[test]
    fn reduce_sync_skips_a_locked_draft_and_names_the_new_draft() {
        let s = Store::open_in_memory().unwrap();
        let root = tempdir("sync-locked");
        let m_dir = sync_test_meeting(&s, &root, "m1");
        s.create_participant("alice", "Alice Example", 1).unwrap();
        s.add_participant_to_project("alice", "NOMAD", Some("alice"), 1)
            .unwrap();
        let mut v1 = voice("system:SPEAKER_01", vec![1.0, 0.0], 10_000);
        v1.track = "system".into();
        v1.label = "SPEAKER_01".into();
        s.put_meeting_voices("m1", &[v1]).unwrap();
        assign_voice(&s, "m1", "system:SPEAKER_01", Some("alice"), 2).unwrap();
        let draft = sync_test_draft("m1", "Speaker_01 spoke.", serde_json::json!([]));
        write_sync_test_draft(&m_dir, &draft);
        let new_draft = sync_test_draft("m1", "Speaker_01 spoke again.", serde_json::json!([]));
        fs::write(m_dir.join("work").join("draft.new.json"), &new_draft).unwrap();

        // Not locked: the draft and the pending new draft both get the name.
        let snap = collect_speaker_sync_snapshot(&s, "m1", &root)
            .unwrap()
            .unwrap();
        assert!(!snap.draft_locked);
        apply_speaker_sync_files(&snap, &[]).unwrap();
        let files = crate::draft::DraftFiles::new(&m_dir);
        assert_eq!(files.load().unwrap().summary, "Alice Example spoke.");
        assert_eq!(
            files.load_new().unwrap().summary,
            "Alice Example spoke again."
        );

        // Published (done) but not sending: the names still persist.
        write_sync_test_draft(&m_dir, &draft);
        s.enqueue_op(
            &store::NewOp {
                meeting_id: "m1".into(),
                target: store::OutboxTarget::Discord,
                kind: store::OutboxKind::PostDiscord,
                op_key: "discord".into(),
                payload: "{}".into(),
                after_op_key: None,
            },
            1,
        )
        .unwrap();
        let op = s.claim_next_op(5, &[]).unwrap().unwrap();
        s.complete_op(op.id, "{}", 6).unwrap();
        let snap = collect_speaker_sync_snapshot(&s, "m1", &root)
            .unwrap()
            .unwrap();
        assert!(!snap.draft_locked);
        apply_speaker_sync_files(&snap, &[]).unwrap();
        assert_eq!(files.load().unwrap().summary, "Alice Example spoke.");

        // Sending (an operation is in flight): nothing is rewritten.
        write_sync_test_draft(&m_dir, &draft);
        s.enqueue_op(
            &store::NewOp {
                meeting_id: "m1".into(),
                target: store::OutboxTarget::Discord,
                kind: store::OutboxKind::PostDiscord,
                op_key: "discord2".into(),
                payload: "{}".into(),
                after_op_key: None,
            },
            1,
        )
        .unwrap();
        s.claim_next_op(10, &[]).unwrap().unwrap();
        let snap = collect_speaker_sync_snapshot(&s, "m1", &root)
            .unwrap()
            .unwrap();
        assert!(snap.draft_locked);
        apply_speaker_sync_files(&snap, &[]).unwrap();
        assert_eq!(files.load().unwrap().summary, "Speaker_01 spoke.");
    }
}
