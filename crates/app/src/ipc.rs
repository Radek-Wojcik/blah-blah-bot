//! IPC conventions shared with the UI (`ui/src/ipc/types.ts`).
//!
//! - Commands are snake_case functions and return `Result<T, IpcError>`.
//! - Payloads are camelCase JSON.
//! - Errors carry a stable machine-readable `code` and a human-readable `message`.
//! - Events are kebab-case names (`recording-state`, `meetings-changed`) with the full new
//!   state as payload, so the UI never has to merge partial updates.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// Error returned to the UI.
#[derive(Debug, Clone, Serialize)]
pub struct IpcError {
    pub code: &'static str,
    pub message: String,
}

impl IpcError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// The error of a background task that panicked or was cancelled. The text of a panic can
/// hold anything the task was handling (a webhook, a token, a path), so neither the UI nor
/// the log gets it: the UI gets a fixed message, the log the fact only.
pub fn background_task_error(e: &impl std::fmt::Display) -> IpcError {
    let _ = e;
    tracing::error!("a background task failed (panic text withheld)");
    IpcError::new(
        "internal",
        "an internal error stopped this step; try again, and report it if it keeps happening",
    )
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for IpcError {}

impl From<store::StoreError> for IpcError {
    fn from(e: store::StoreError) -> Self {
        tracing::error!(error = %e, "store error");
        Self::new("internal", e.to_string())
    }
}

impl From<cycle_store::CycleError> for IpcError {
    fn from(e: cycle_store::CycleError) -> Self {
        use cycle_store::CycleError as E;
        let code = match &e {
            E::Invalid { .. } | E::InvalidName(_) => "invalid",
            E::CycleExists(_) => "duplicate",
            E::CycleNotFound(_) | E::TemplateNotFound(_) => "not_found",
            E::GitUnavailable(_) => "git_unavailable",
            E::Git { .. } => "git_failed",
            E::Io { .. } => "io",
            E::Other(_) => "internal",
        };
        tracing::warn!(error = %e, code, "project repository error");
        Self::new(code, e.to_string())
    }
}

impl From<std::io::Error> for IpcError {
    fn from(e: std::io::Error) -> Self {
        tracing::error!(error = %e, "io error");
        Self::new("io", e.to_string())
    }
}

pub type IpcResult<T> = Result<T, IpcError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingState {
    Recording,
    Stopped,
    Recoverable,
    Recovered,
}

impl From<store::MeetingState> for MeetingState {
    fn from(s: store::MeetingState) -> Self {
        match s {
            store::MeetingState::Recording => Self::Recording,
            store::MeetingState::Stopped => Self::Stopped,
            store::MeetingState::Recoverable => Self::Recoverable,
            store::MeetingState::Recovered => Self::Recovered,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingSummary {
    pub id: String,
    pub title: String,
    pub started_unix_ms: i64,
    pub duration_ms: Option<i64>,
    pub state: MeetingState,
    pub track_count: u32,
    pub screenshot_count: u32,
    /// State of the processing job, when the meeting has one.
    pub job: Option<crate::processing::JobState>,
    #[serde(default)]
    pub cycle_id: Option<String>,
    #[serde(default)]
    pub short_title: Option<String>,
    #[serde(default)]
    pub report_url: Option<String>,
    /// The draft is read-only because the meeting was published or has outbox operations.
    #[serde(default)]
    pub publish_locked: bool,
    /// True when the meeting's project publishes in Automatic mode and some speakers are not
    /// yet confirmed at or above the recognition threshold.
    #[serde(default)]
    pub speakers_confirmation_needed: bool,
    /// Proposed status changes of the draft that were neither approved nor rejected.
    #[serde(default)]
    pub undecided_status_changes: u32,
    /// Post-recording/processing warning when a selected application track yielded almost no speech.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_warning: Option<String>,
    /// True when an already-processed meeting received a continuation recording and needs reprocessing.
    #[serde(default)]
    pub needs_reprocess: bool,
    /// True when this meeting is the newest meeting in its project (eligible for continuation).
    #[serde(default)]
    pub is_latest_in_project: bool,
    /// True when `work/draft.json` exists for this meeting.
    #[serde(default)]
    pub has_draft: bool,
    /// True when "Don't create tasks" is enabled for this recording.
    #[serde(default)]
    pub skip_tasks: bool,
}

impl From<store::MeetingSummary> for MeetingSummary {
    fn from(s: store::MeetingSummary) -> Self {
        Self {
            id: s.meeting.id,
            title: s.meeting.title,
            started_unix_ms: s.meeting.started_unix_ms,
            duration_ms: s.meeting.duration_ms,
            state: s.meeting.state.into(),
            track_count: s.track_count,
            screenshot_count: s.screenshot_count,
            job: None,
            cycle_id: None,
            short_title: None,
            report_url: None,
            publish_locked: false,
            speakers_confirmation_needed: false,
            undecided_status_changes: 0,
            audio_warning: None,
            needs_reprocess: false,
            is_latest_in_project: false,
            has_draft: false,
            skip_tasks: s.skip_tasks,
        }
    }
}

/// Derive a concise short title (up to 8 words, 70 characters) from the first summary phrase.
pub fn derive_short_title(summary_text: &str) -> Option<String> {
    let first = summary_text
        .split(['.', '!', '?', '\n', ';'])
        .map(str::trim)
        .find(|s| !s.is_empty())?;
    let words: Vec<&str> = first.split_whitespace().take(8).collect();
    if words.is_empty() {
        return None;
    }
    let mut out = words.join(" ");
    if out.chars().count() > 70 {
        out = out.chars().take(67).collect::<String>();
        out.push_str("...");
    }
    Some(out)
}

/// What the meeting list and detail show about a meeting's draft.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DraftFacts {
    /// `short_title`, or one derived from `summary`.
    pub short_title: Option<String>,
    /// Status proposals still waiting for a decision.
    pub undecided_status_changes: u32,
}

/// Read [`DraftFacts`] from `<meeting_dir>/work/draft.json`; empty when there is no usable draft.
pub fn read_draft_facts(meeting_dir: &Path) -> DraftFacts {
    read_draft_facts_from_path(&meeting_dir.join("work").join("draft.json")).unwrap_or_default()
}

/// `Err(())` means the file could not be read or parsed (possibly transient): callers must not
/// cache that outcome.
fn read_draft_facts_from_path(draft_path: &Path) -> Result<DraftFacts, ()> {
    let bytes = std::fs::read(draft_path).map_err(|_| ())?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
    let short_title = val
        .get("short_title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            val.get("summary")
                .and_then(|v| v.as_str())
                .and_then(derive_short_title)
        });
    // A proposal without a decision is a proposed one, as in the draft contract.
    let undecided = val
        .get("status_proposals")
        .and_then(|v| v.as_array())
        .map_or(0, |list| {
            list.iter()
                .filter(|p| {
                    p.get("decision")
                        .and_then(|d| d.as_str())
                        .is_none_or(|d| d == "proposed")
                })
                .count()
        });
    Ok(DraftFacts {
        short_title,
        undecided_status_changes: u32::try_from(undecided).unwrap_or(u32::MAX),
    })
}

#[derive(Debug, Clone)]
struct DraftTitleCacheEntry {
    modified: Option<SystemTime>,
    len: u64,
    facts: DraftFacts,
}

const DRAFT_TITLE_CACHE_LIMIT: usize = 2_048;

/// A file this fresh is read every time: a rewrite within the same timestamp tick can keep both
/// its mtime and its length (`proposed`, `approved` and `rejected` are equally long).
const DRAFT_CACHE_MIN_AGE: std::time::Duration = std::time::Duration::from_secs(3);

fn draft_title_cache() -> &'static Mutex<HashMap<PathBuf, DraftTitleCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, DraftTitleCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns `(has_draft, facts)` for `<meeting_dir>/work/draft.json`, caching the parsed
/// facts by file `(mtime, len)` so repeated `list_meetings` calls do not re-read and
/// re-parse every `draft.json` on disk.
pub fn read_draft_facts_cached(meeting_dir: &Path) -> (bool, DraftFacts) {
    let draft_path = meeting_dir.join("work").join("draft.json");
    let Ok(meta) = std::fs::metadata(&draft_path) else {
        if let Ok(mut cache) = draft_title_cache().lock() {
            cache.remove(&draft_path);
        }
        return (false, DraftFacts::default());
    };
    if !meta.is_file() {
        if let Ok(mut cache) = draft_title_cache().lock() {
            cache.remove(&draft_path);
        }
        return (false, DraftFacts::default());
    }
    let modified = meta.modified().ok();
    let len = meta.len();
    let settled = modified
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|age| age >= DRAFT_CACHE_MIN_AGE);
    if settled {
        if let Ok(cache) = draft_title_cache().lock() {
            if let Some(entry) = cache.get(&draft_path) {
                if entry.modified == modified && entry.len == len {
                    return (true, entry.facts.clone());
                }
            }
        }
    }
    let Ok(facts) = read_draft_facts_from_path(&draft_path) else {
        // Transient IO/parse error: report nothing now, retry on the next call.
        return (true, DraftFacts::default());
    };
    if !settled {
        // The (mtime, len) key cannot detect a same-length edit of a file written just now.
        return (true, facts);
    }
    if let Ok(mut cache) = draft_title_cache().lock() {
        if cache.len() >= DRAFT_TITLE_CACHE_LIMIT && !cache.contains_key(&draft_path) {
            cache.clear();
        }
        cache.insert(
            draft_path,
            DraftTitleCacheEntry {
                modified,
                len,
                facts: facts.clone(),
            },
        );
    }
    (true, facts)
}

/// Detect when a recorded application track (`process-loopback`) yielded almost no speech
/// (< 5% of recording duration) while the microphone track had speech, unless the user already
/// switched to `system-loopback` during the meeting.
pub fn compute_audio_warning(
    duration_ms: Option<i64>,
    track_speech: &[(String, u64)],
) -> Option<String> {
    let duration_ms = u64::try_from(duration_ms?).ok()?;
    if duration_ms == 0 || track_speech.is_empty() {
        return None;
    }
    if track_speech
        .iter()
        .any(|(source, _)| source == "system-loopback")
    {
        return None;
    }
    let mic_speech_ms: u64 = track_speech
        .iter()
        .filter(|(source, _)| source == "mic" || source == "microphone")
        .map(|(_, speech_ms)| *speech_ms)
        .sum();
    if mic_speech_ms < 1_000 {
        return None;
    }
    let has_app_track = track_speech
        .iter()
        .any(|(source, _)| source == "process-loopback");
    if !has_app_track {
        return None;
    }
    let total_app_speech_ms: u64 = track_speech
        .iter()
        .filter(|(source, _)| source == "process-loopback")
        .map(|(_, speech_ms)| *speech_ms)
        .sum();
    let low_app_speech = total_app_speech_ms.saturating_mul(100) < duration_ms.saturating_mul(5);
    low_app_speech.then(|| {
        "Application audio captured almost no speech (< 5% of recording). Try System audio next time."
            .to_string()
    })
}

/// Populate `cycle_id`, `short_title`, `report_url`, `publish_locked` and `audio_warning` on a [`MeetingSummary`].
pub fn enrich_meeting_summary(
    store: &store::Store,
    recordings_root: &std::path::Path,
    dir: &str,
    summary: &mut MeetingSummary,
) {
    enrich_meeting_summary_with_speech(store, recordings_root, dir, None, summary);
}

/// Same as [`enrich_meeting_summary`], reusing pre-fetched per-track speech totals when available.
pub fn enrich_meeting_summary_with_speech(
    store: &store::Store,
    recordings_root: &std::path::Path,
    dir: &str,
    track_speech: Option<&[(String, u64)]>,
    summary: &mut MeetingSummary,
) {
    let publication = store.get_publication(&summary.id).ok().flatten();
    summary.cycle_id = store
        .get_report_settings(&summary.id)
        .ok()
        .flatten()
        .and_then(|r| r.cycle_id)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            publication
                .as_ref()
                .map(|p| p.cycle_id.clone())
                .filter(|s| !s.trim().is_empty())
        });
    let meeting_dir = recordings_root.join(dir);
    summary.has_draft = meeting_dir.join("work").join("draft.json").is_file();
    let facts = read_draft_facts(&meeting_dir);
    summary.short_title = facts.short_title;
    summary.undecided_status_changes = facts.undecided_status_changes;
    summary.report_url = publication.and_then(|p| p.report_url);
    summary.publish_locked = publishers::flow::is_locked(store, &summary.id).unwrap_or(false);
    summary.needs_reprocess = store.meeting_needs_reprocess(&summary.id).unwrap_or(false);
    summary.is_latest_in_project = summary.cycle_id.as_deref().is_some_and(|cid| {
        store.latest_meeting_in_cycle(cid).ok().flatten().as_deref() == Some(summary.id.as_str())
    });
    let owned_speech;
    let speech = match track_speech {
        Some(s) => s,
        None => {
            owned_speech = match store.meeting_track_speech(&summary.id) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(meeting = %summary.id, error = %e, "could not query meeting track speech");
                    Vec::new()
                }
            };
            &owned_speech
        }
    };
    summary.audio_warning = compute_audio_warning(summary.duration_ms, speech);
}

/// Pure-SQLite portion of [`enrich_meeting_summary_with_speech`] (no disk I/O or git calls).
pub fn enrich_meeting_summary_from_store(store: &store::Store, summary: &mut MeetingSummary) {
    let publication = store.get_publication(&summary.id).ok().flatten();
    summary.cycle_id = store
        .get_report_settings(&summary.id)
        .ok()
        .flatten()
        .and_then(|r| r.cycle_id)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            publication
                .as_ref()
                .map(|p| p.cycle_id.clone())
                .filter(|s| !s.trim().is_empty())
        });
    summary.report_url = publication.and_then(|p| p.report_url);
    summary.publish_locked = publishers::flow::is_locked(store, &summary.id).unwrap_or(false);
    summary.needs_reprocess = store.meeting_needs_reprocess(&summary.id).unwrap_or(false);
    summary.is_latest_in_project = summary.cycle_id.as_deref().is_some_and(|cid| {
        store.latest_meeting_in_cycle(cid).ok().flatten().as_deref() == Some(summary.id.as_str())
    });
    let speech = match store.meeting_track_speech(&summary.id) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(meeting = %summary.id, error = %e, "could not query meeting track speech");
            Vec::new()
        }
    };
    summary.audio_warning = compute_audio_warning(summary.duration_ms, &speech);
}

/// Snapshot of SQLite data required to build the meeting list in O(1) queries.
pub struct MeetingListSnapshot {
    pub rows: Vec<store::EnrichedMeetingRow>,
    pub speech_by_meeting: HashMap<String, Vec<(String, u64)>>,
    pub locking_ops: Vec<(String, store::OutboxKind, store::OpState, Option<String>)>,
}

/// Load all SQLite data needed for `list_meetings` in a handful of batch queries (no N+1,
/// no embedding BLOB reads, no outbox payload reads, no disk I/O, no git subprocesses).
pub fn load_meeting_list_snapshot(
    store: &store::Store,
    speaker_threshold: f32,
) -> store::Result<MeetingListSnapshot> {
    let rows = store.list_meetings_enriched(speaker_threshold)?;
    let speech_by_meeting = match store.list_all_track_speech() {
        Ok(map) => map,
        Err(e) => {
            tracing::warn!(error = %e, "could not query track speech totals");
            HashMap::new()
        }
    };
    let locking_ops = store.list_locking_op_candidates()?;
    Ok(MeetingListSnapshot {
        rows,
        speech_by_meeting,
        locking_ops,
    })
}

fn is_locking_op(kind: store::OutboxKind, state: store::OpState, result: Option<&str>) -> bool {
    match state {
        store::OpState::Running => true,
        store::OpState::Done => {
            let unpushed_local = matches!(
                kind,
                store::OutboxKind::CommitMeeting | store::OutboxKind::CommitCorrection
            ) && result
                .and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok())
                .and_then(|v| v.get("pushed").and_then(serde_json::Value::as_bool))
                == Some(false);
            !unpushed_local
        }
        store::OpState::Queued | store::OpState::Failed | store::OpState::Cancelled => false,
    }
}

/// Assemble [`MeetingSummary`] items from a [`MeetingListSnapshot`] **outside** the `Store`
/// mutex: resolves cached `draft.json` short titles and calls `cycle_has_auto_target` at most
/// once per distinct cycle that has unconfirmed speakers.
pub fn assemble_meeting_summaries(
    snapshot: MeetingListSnapshot,
    recordings_root: &Path,
    jobs: &HashMap<String, crate::processing::JobState>,
    mut cycle_has_auto_target: impl FnMut(&str) -> bool,
) -> Vec<MeetingSummary> {
    let locked_meetings: HashSet<String> = snapshot
        .locking_ops
        .into_iter()
        .filter(|(_, kind, state, result)| is_locking_op(*kind, *state, result.as_deref()))
        .map(|(meeting_id, _, _, _)| meeting_id)
        .collect();

    let mut auto_target_by_cycle: HashMap<String, bool> = HashMap::new();
    let mut out = Vec::with_capacity(snapshot.rows.len());
    for row in snapshot.rows {
        let dir = row.summary.meeting.dir.clone();
        let mut summary: MeetingSummary = row.summary.into();
        summary.job = jobs.get(&summary.id).copied();
        summary.cycle_id = row.cycle_id;
        summary.report_url = row.report_url;
        summary.needs_reprocess = row.needs_reprocess;
        summary.is_latest_in_project = row.is_latest_in_project;
        summary.publish_locked = locked_meetings.contains(&summary.id);
        let (has_draft, facts) = read_draft_facts_cached(&recordings_root.join(&dir));
        summary.has_draft = has_draft;
        summary.short_title = facts.short_title;
        summary.undecided_status_changes = facts.undecided_status_changes;
        let speech = snapshot
            .speech_by_meeting
            .get(&summary.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        summary.audio_warning = compute_audio_warning(summary.duration_ms, speech);
        summary.speakers_confirmation_needed =
            if !summary.publish_locked && row.has_unconfirmed_speakers {
                summary.cycle_id.as_deref().is_some_and(|cid| {
                    *auto_target_by_cycle
                        .entry(cid.to_string())
                        .or_insert_with(|| cycle_has_auto_target(cid))
                })
            } else {
                false
            };
        out.push(summary);
    }
    out
}

/// Set `speakers_confirmation_needed` when the meeting is not yet published/locked, has
/// unconfirmed speakers under `threshold`, and its project has at least one Automatic target.
#[allow(dead_code)]
pub fn populate_speakers_confirmation_needed(
    store: &store::Store,
    summary: &mut MeetingSummary,
    threshold: f32,
    has_auto_target: impl FnOnce(&str) -> bool,
) {
    if summary.publish_locked {
        summary.speakers_confirmation_needed = false;
        return;
    }
    let Some(cycle_id) = summary.cycle_id.as_deref() else {
        summary.speakers_confirmation_needed = false;
        return;
    };
    let Ok(voices) = store.list_meeting_voices(&summary.id) else {
        summary.speakers_confirmation_needed = false;
        return;
    };
    if store::voices_confirmed_at_threshold(&voices, threshold) {
        summary.speakers_confirmation_needed = false;
        return;
    }
    summary.speakers_confirmation_needed = has_auto_target(cycle_id);
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackInfo {
    pub name: String,
    pub source: String,
    pub offset_ms: f64,
    pub ended: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotInfo {
    pub file: String,
    pub offset_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingDetails {
    pub summary: MeetingSummary,
    pub tracks: Vec<TrackInfo>,
    pub screenshots: Vec<ScreenshotInfo>,
}

impl MeetingDetails {
    /// Builds the DTO and reads the per-meeting `skip_tasks` flag from the store
    /// (`store::MeetingDetails` does not carry it).
    pub fn from_store(store: &store::Store, details: store::MeetingDetails) -> Self {
        let skip_tasks = store
            .meeting_skip_tasks(&details.meeting.id)
            .unwrap_or(false);
        let mut dto = Self::from(details);
        dto.summary.skip_tasks = skip_tasks;
        dto
    }
}

impl From<store::MeetingDetails> for MeetingDetails {
    fn from(d: store::MeetingDetails) -> Self {
        let summary = store::MeetingSummary {
            track_count: d.tracks.len() as u32,
            screenshot_count: d.screenshots.len() as u32,
            meeting: d.meeting,
            skip_tasks: false,
        };
        Self {
            summary: summary.into(),
            tracks: d
                .tracks
                .into_iter()
                .map(|t| TrackInfo {
                    name: t.name,
                    source: t.source,
                    offset_ms: t.offset_ms,
                    ended: t.ended,
                })
                .collect(),
            screenshots: d
                .screenshots
                .into_iter()
                .map(|s| ScreenshotInfo {
                    file: s.file,
                    offset_ms: s.offset_ms,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod background_error_tests {
    use super::*;

    #[test]
    fn a_failed_background_task_never_shows_its_panic_text() {
        let err = background_task_error(
            &"task 1 panicked with message \"https://discord.com/api/webhooks/1/SECRET\"",
        );
        assert_eq!(err.code, "internal");
        assert!(!err.message.contains("SECRET"));
        assert!(!err.message.contains("panicked"));
    }

    #[test]
    fn short_title_cache_does_not_pin_unreadable_draft() {
        let dir = test_tmp::TestDir::new("ipc-title-cache-err");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let draft = work.join("draft.json");
        // Same byte length for the broken and the valid content.
        let broken = r#"{"short_title": "Weekly"#;
        let valid = r#"{"short_title": "Weekly"}"#;
        std::fs::write(&draft, broken).unwrap();
        assert_eq!(
            read_draft_facts_cached(dir.path()),
            (true, DraftFacts::default())
        );
        std::fs::write(&draft, valid).unwrap();
        assert_eq!(
            read_draft_facts_cached(dir.path()).1.short_title,
            Some("Weekly".to_string())
        );
    }

    #[test]
    fn draft_facts_see_a_same_length_rewrite_of_a_fresh_file() {
        let dir = test_tmp::TestDir::new("ipc-same-length");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let draft = work.join("draft.json");
        // Writes the decision with a chosen mtime, as two writes within one clock tick would.
        let write = |decision: &str, modified: SystemTime| {
            let json = format!(r#"{{"status_proposals": [{{"decision": "{decision}"}}]}}"#);
            std::fs::write(&draft, json).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&draft)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        };
        let undecided = || {
            read_draft_facts_cached(dir.path())
                .1
                .undecided_status_changes
        };

        let now = SystemTime::now();
        write("proposed", now);
        assert_eq!(undecided(), 1);
        write("approved", now);
        assert_eq!(undecided(), 0);

        // A file that has settled is still answered from the cache.
        let old = now - std::time::Duration::from_secs(60);
        write("proposed", old);
        assert_eq!(undecided(), 1);
        write("rejected", old);
        assert_eq!(undecided(), 1);
    }

    #[test]
    fn draft_facts_count_the_undecided_status_changes() {
        let dir = test_tmp::TestDir::new("ipc-undecided");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let draft = work.join("draft.json");
        std::fs::write(
            &draft,
            r#"{"status_proposals": [{"decision": "proposed"}, {"decision": "approved"}, {}]}"#,
        )
        .unwrap();
        assert_eq!(
            read_draft_facts_cached(dir.path())
                .1
                .undecided_status_changes,
            2
        );
        std::fs::write(
            &draft,
            r#"{"status_proposals": [{"decision": "rejected"}]}"#,
        )
        .unwrap();
        assert_eq!(
            read_draft_facts_cached(dir.path())
                .1
                .undecided_status_changes,
            0
        );
    }

    #[test]
    fn enrich_meeting_summary_reads_short_title_and_report_url() {
        let dir = test_tmp::TestDir::new("ipc-enrich");
        let store = store::Store::open_in_memory().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Meeting 1".into(),
                started_unix_ms: 1000,
                duration_ms: Some(5000),
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        store
            .put_publication(&store::Publication {
                meeting_id: "m1".into(),
                cycle_id: "C1".into(),
                folder: Some("C1/2026-11-24".into()),
                repo_key: Some("github.com/o/r".into()),
                commit_sha: Some("abc".into()),
                report_url: Some("https://github.com/o/r/blob/main/report.md".into()),
                snapshot_dir: "snap".into(),
                published_unix_ms: Some(2000),
            })
            .unwrap();
        let work = dir.path().join("m1").join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(
            work.join("draft.json"),
            r#"{"short_title":"Sprint Launch Plan","summary":"Ignored fallback"}"#,
        )
        .unwrap();

        let mut summary: MeetingSummary = store.list_summaries().unwrap().remove(0).into();
        enrich_meeting_summary(&store, dir.path(), "m1", &mut summary);
        assert_eq!(summary.cycle_id.as_deref(), Some("C1"));
        assert_eq!(summary.short_title.as_deref(), Some("Sprint Launch Plan"));
        assert_eq!(
            summary.report_url.as_deref(),
            Some("https://github.com/o/r/blob/main/report.md")
        );
    }

    #[test]
    fn enrich_meeting_summary_populates_cycle_id_for_unprocessed_zero_participant_meeting() {
        let dir = test_tmp::TestDir::new("ipc-cycle-id");
        let store = store::Store::open_in_memory().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "m-imported".into(),
                title: "Imported Sync".into(),
                started_unix_ms: 2000,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m-imported".into(),
            })
            .unwrap();
        store
            .set_report_settings(
                "m-imported",
                &store::ReportSettings {
                    cycle_id: Some("ZERO-PROJ".into()),
                    report_mode: Some("fixed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(store
            .participants_for_cycle("ZERO-PROJ")
            .unwrap()
            .is_empty());

        let mut summary: MeetingSummary = store.list_summaries().unwrap().remove(0).into();
        enrich_meeting_summary(&store, dir.path(), "m-imported", &mut summary);
        assert_eq!(summary.cycle_id.as_deref(), Some("ZERO-PROJ"));
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["cycleId"], "ZERO-PROJ");
    }

    #[test]
    fn post_recording_audio_warning_triggers_when_app_track_has_low_speech() {
        // N-39 case: 1972 s recording, mic 568 s speech, app 3.9 s (< 5%).
        let low = vec![("mic".into(), 568_000), ("process-loopback".into(), 3_900)];
        assert!(compute_audio_warning(Some(1_972_000), &low).is_some());

        // Also matches "microphone" source name.
        let low_microphone = vec![
            ("microphone".into(), 568_000),
            ("process-loopback".into(), 3_900),
        ];
        assert!(compute_audio_warning(Some(1_972_000), &low_microphone).is_some());

        // User switched to System audio mid-meeting -> no false-positive warning.
        let switched = vec![
            ("mic".into(), 568_000),
            ("process-loopback".into(), 0),
            ("system-loopback".into(), 400_000),
        ];
        assert!(compute_audio_warning(Some(1_972_000), &switched).is_none());

        // Normal call: app track has 300 s (> 5%) -> no warning.
        let ok = vec![
            ("mic".into(), 568_000),
            ("process-loopback".into(), 300_000),
        ];
        assert!(compute_audio_warning(Some(1_972_000), &ok).is_none());

        // Silent meeting (mic also < 1 s) -> no warning.
        let silent = vec![("mic".into(), 200), ("process-loopback".into(), 0)];
        assert!(compute_audio_warning(Some(1_972_000), &silent).is_none());

        // Multi-track process-loopback (silent UI root PID + active ExtraTrack PID) -> no warning.
        let multi_app = vec![
            ("mic".into(), 568_000),
            ("process-loopback".into(), 0),
            ("process-loopback".into(), 300_000),
        ];
        assert!(compute_audio_warning(Some(1_972_000), &multi_app).is_none());
    }

    #[test]
    fn real_store_track_speech_queries_and_enrich_summary_work_end_to_end() {
        let dir = test_tmp::TestDir::new("ipc-track-speech");
        let store = store::Store::open_in_memory().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "m-warn".into(),
                title: "Discord call".into(),
                started_unix_ms: 1_000,
                duration_ms: Some(1_000_000),
                state: store::MeetingState::Stopped,
                dir: "m-warn".into(),
            })
            .unwrap();
        store
            .upsert_track(
                "m-warn",
                &store::Track {
                    name: "mic".into(),
                    source: "mic".into(),
                    pid: None,
                    offset_ms: 0.0,
                    ended: true,
                    end_offset_ms: Some(1_000_000.0),
                    total_samples: Some(16_000_000),
                },
            )
            .unwrap();
        store
            .upsert_track(
                "m-warn",
                &store::Track {
                    name: "pid-2864".into(),
                    source: "process-loopback".into(),
                    pid: Some(2864),
                    offset_ms: 0.0,
                    ended: true,
                    end_offset_ms: Some(1_000_000.0),
                    total_samples: Some(16_000_000),
                },
            )
            .unwrap();
        store
            .put_meeting_voices(
                "m-warn",
                &[
                    store::VoiceRow {
                        voice_id: "mic:S0".into(),
                        track: "mic".into(),
                        label: "S0".into(),
                        embedding: vec![],
                        speech_ms: 400_000,
                        decision: store::VoiceDecision::Unknown,
                        score: None,
                        matched_participant: None,
                        assigned_participant: None,
                        confirmed: false,
                        auto_confirmed: false,
                        merged_into: None,
                    },
                    store::VoiceRow {
                        voice_id: "pid-2864:S0".into(),
                        track: "pid-2864".into(),
                        label: "S0".into(),
                        embedding: vec![],
                        speech_ms: 2_000,
                        decision: store::VoiceDecision::Unknown,
                        score: None,
                        matched_participant: None,
                        assigned_participant: None,
                        confirmed: false,
                        auto_confirmed: false,
                        merged_into: None,
                    },
                ],
            )
            .unwrap();

        let single = store.meeting_track_speech("m-warn").unwrap();
        assert_eq!(single.len(), 2);
        let all = store.list_all_track_speech().unwrap();
        let batch = all.get("m-warn").unwrap();
        assert_eq!(batch.len(), 2);

        let mut summary: MeetingSummary = store.list_summaries().unwrap().remove(0).into();
        enrich_meeting_summary_with_speech(&store, dir.path(), "m-warn", Some(batch), &mut summary);
        assert!(summary.audio_warning.is_some());

        let mut summary_single: MeetingSummary = store.list_summaries().unwrap().remove(0).into();
        enrich_meeting_summary_with_speech(&store, dir.path(), "m-warn", None, &mut summary_single);
        assert_eq!(summary.audio_warning, summary_single.audio_warning);

        // Second meeting with tracks that have 0 rows in meeting_voices: verifies LEFT JOIN +
        // COALESCE(..., 0) and that speech from m-warn does not leak into m-zero-voices.
        store
            .create_meeting(&store::Meeting {
                id: "m-zero-voices".into(),
                title: "Empty voices call".into(),
                started_unix_ms: 2_000,
                duration_ms: Some(600_000),
                state: store::MeetingState::Stopped,
                dir: "m-zero-voices".into(),
            })
            .unwrap();
        store
            .upsert_track(
                "m-zero-voices",
                &store::Track {
                    name: "mic".into(),
                    source: "mic".into(),
                    pid: None,
                    offset_ms: 0.0,
                    ended: true,
                    end_offset_ms: Some(600_000.0),
                    total_samples: Some(9_600_000),
                },
            )
            .unwrap();
        store
            .upsert_track(
                "m-zero-voices",
                &store::Track {
                    name: "pid-9999".into(),
                    source: "process-loopback".into(),
                    pid: Some(9999),
                    offset_ms: 0.0,
                    ended: true,
                    end_offset_ms: Some(600_000.0),
                    total_samples: Some(9_600_000),
                },
            )
            .unwrap();

        let all_two = store.list_all_track_speech().unwrap();
        let zero_batch = all_two.get("m-zero-voices").unwrap();
        assert_eq!(zero_batch.len(), 2);
        assert!(zero_batch.iter().all(|(_, ms)| *ms == 0));
        assert_eq!(
            all_two
                .get("m-warn")
                .unwrap()
                .iter()
                .map(|(_, ms)| *ms)
                .sum::<u64>(),
            402_000
        );
        assert!(compute_audio_warning(Some(600_000), zero_batch).is_none());
    }

    #[test]
    fn meeting_summary_maps_skip_tasks_from_store_and_enriches_has_draft() {
        let dir = test_tmp::TestDir::new("ipc-summary-skip-tasks");
        let store = store::Store::open_in_memory().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "m-skip".into(),
                title: "Standup".into(),
                started_unix_ms: 1_700_000_000_000,
                duration_ms: Some(60_000),
                state: store::MeetingState::Stopped,
                dir: "m-skip".into(),
            })
            .unwrap();
        store.set_meeting_skip_tasks("m-skip", true).unwrap();

        let raw_summary = store.list_summaries().unwrap().remove(0);
        let mut summary: MeetingSummary = raw_summary.into();
        // Exposed directly from store::MeetingSummary without needing an extra N+1 query.
        assert!(summary.skip_tasks);
        assert!(!summary.has_draft);

        std::fs::create_dir_all(dir.join("m-skip").join("work")).unwrap();
        std::fs::write(dir.join("m-skip").join("work").join("draft.json"), "{}").unwrap();
        enrich_meeting_summary_with_speech(&store, dir.path(), "m-skip", Some(&[]), &mut summary);
        assert!(summary.skip_tasks);
        assert!(summary.has_draft);
    }

    #[test]
    fn get_meeting_dto_reports_real_skip_tasks_flag() {
        let store = store::Store::open_in_memory().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "m-d".into(),
                title: "Standup".into(),
                started_unix_ms: 1_700_000_000_000,
                duration_ms: Some(60_000),
                state: store::MeetingState::Stopped,
                dir: "m-d".into(),
            })
            .unwrap();
        let off = MeetingDetails::from_store(&store, store.get_meeting("m-d").unwrap().unwrap());
        assert!(!off.summary.skip_tasks);
        store.set_meeting_skip_tasks("m-d", true).unwrap();
        let on = MeetingDetails::from_store(&store, store.get_meeting("m-d").unwrap().unwrap());
        assert!(on.summary.skip_tasks);
    }

    #[test]
    fn list_meetings_batch_handles_200_real_rows_outside_store_lock() {
        let dir = test_tmp::TestDir::new("bug45-list-meetings-200");
        let db_path = dir.path().join("meetings.db");
        let store = std::sync::Arc::new(Mutex::new(store::Store::open(&db_path).unwrap()));

        let embedding = vec![0.25_f32; 192];
        {
            let s = store.lock().unwrap();
            for i in 0..200_u32 {
                let id = format!("m-{i:03}");
                let cycle_id = format!("cycle-{}", i % 4);
                s.create_meeting(&store::Meeting {
                    id: id.clone(),
                    title: format!("Meeting {i}"),
                    started_unix_ms: 1_700_000_000_000 + i64::from(i) * 60_000,
                    duration_ms: Some(120_000),
                    state: store::MeetingState::Stopped,
                    dir: id.clone(),
                })
                .unwrap();
                s.set_report_settings(
                    &id,
                    &store::ReportSettings {
                        cycle_id: Some(cycle_id.clone()),
                        ..Default::default()
                    },
                )
                .unwrap();
                if i % 10 == 0 {
                    s.set_meeting_needs_reprocess(&id, true).unwrap();
                }
                if i % 5 == 0 {
                    s.set_meeting_skip_tasks(&id, true).unwrap();
                }
                // Write a real draft.json for half the meetings.
                if i % 2 == 0 {
                    let work = dir.path().join(&id).join("work");
                    std::fs::create_dir_all(&work).unwrap();
                    std::fs::write(
                        work.join("draft.json"),
                        format!(r#"{{"short_title":"Short {i}","summary":"Body {i}"}}"#),
                    )
                    .unwrap();
                }
                // Give every meeting an unconfirmed voice with a realistic 192-float embedding BLOB
                // except every 4th meeting (confirmed).
                let confirmed = i % 4 == 0;
                s.put_meeting_voices(
                    &id,
                    &[store::VoiceRow {
                        voice_id: "mic:SPEAKER_00".into(),
                        track: "mic".into(),
                        label: "SPEAKER_00".into(),
                        embedding: embedding.clone(),
                        speech_ms: 15_000,
                        decision: store::VoiceDecision::Unknown,
                        score: None,
                        matched_participant: None,
                        assigned_participant: None,
                        confirmed,
                        auto_confirmed: false,
                        merged_into: None,
                    }],
                )
                .unwrap();

                // Seed outbox ops:
                // - i == 199: Done & pushed -> publish_locked = true
                // - i == 198: Done & local-only unpushed commit -> publish_locked = false
                // - i == 197: Running -> publish_locked = true
                // - i == 196: Queued -> publish_locked = false
                if matches!(i, 197..=199) {
                    let (op, _) = s
                        .enqueue_op(
                            &store::NewOp {
                                meeting_id: id.clone(),
                                kind: store::OutboxKind::CommitMeeting,
                                target: store::OutboxTarget::Github,
                                op_key: format!("commit:{id}"),
                                payload: r#"{"large":"payload"}"#.into(),
                                after_op_key: None,
                            },
                            1_000,
                        )
                        .unwrap();
                    let claimed = s.claim_next_op(2_000, &[]).unwrap();
                    assert_eq!(claimed.map(|c| c.id), Some(op.id));
                    match i {
                        199 => {
                            s.complete_op(op.id, r#"{"pushed":true}"#, 2_100).unwrap();
                        }
                        198 => {
                            s.complete_op(op.id, r#"{"pushed":false}"#, 2_100).unwrap();
                        }
                        _ => {}
                    }
                }
                if i == 199 {
                    // Enqueue a Queued op for m-196 after 197..199 were claimed.
                    s.enqueue_op(
                        &store::NewOp {
                            meeting_id: "m-196".into(),
                            kind: store::OutboxKind::CommitMeeting,
                            target: store::OutboxTarget::Github,
                            op_key: "commit:m-196".into(),
                            payload: r#"{"large":"payload"}"#.into(),
                            after_op_key: None,
                        },
                        2_200,
                    )
                    .unwrap();
                    s.put_publication(&store::Publication {
                        meeting_id: id.clone(),
                        cycle_id,
                        folder: Some("cycle-3/2026-11-24".into()),
                        repo_key: Some("github.com/o/r".into()),
                        commit_sha: Some("deadbeef".into()),
                        report_url: Some("https://example.invalid/report/199".into()),
                        snapshot_dir: "snap".into(),
                        published_unix_ms: Some(3_000),
                    })
                    .unwrap();
                }
            }
        }

        // Simulate `commands::list_meetings`: acquire Store mutex only for snapshot, then release.
        let snapshot = {
            let guard = store.lock().unwrap();
            load_meeting_list_snapshot(
                &guard,
                crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
            )
            .unwrap()
        };

        let jobs = HashMap::new();
        let mut auto_target_calls: HashMap<String, usize> = HashMap::new();
        let summaries = assemble_meeting_summaries(snapshot, dir.path(), &jobs, |cid| {
            // Proves zero git/cycle auto-target lookups happen while the Store mutex is held.
            assert!(
                store.try_lock().is_ok(),
                "Store mutex must NOT be held during cycle_has_auto_target lookup"
            );
            *auto_target_calls.entry(cid.to_string()).or_insert(0) += 1;
            cid == "cycle-1" || cid == "cycle-3"
        });

        assert_eq!(summaries.len(), 200);
        // Ordered newest first (m-199 down to m-000).
        assert_eq!(summaries[0].id, "m-199");
        assert_eq!(summaries[199].id, "m-000");

        // Auto-target lookup must happen at most once per distinct cycle with unconfirmed speakers
        // (cycle-0 has all voices confirmed because i % 4 == 0, so only cycle-1, cycle-2, cycle-3).
        assert_eq!(auto_target_calls.len(), 3);
        assert!(auto_target_calls.values().all(|&count| count == 1));

        let by_id: HashMap<&str, &MeetingSummary> =
            summaries.iter().map(|m| (m.id.as_str(), m)).collect();

        // Locking rules match publishers::flow::op_locks_draft:
        assert!(by_id["m-199"].publish_locked);
        assert!(!by_id["m-198"].publish_locked);
        assert!(by_id["m-197"].publish_locked);
        assert!(!by_id["m-196"].publish_locked);

        // Publication metadata, flags, draft short_title:
        assert_eq!(
            by_id["m-199"].report_url.as_deref(),
            Some("https://example.invalid/report/199")
        );
        assert!(by_id["m-190"].needs_reprocess);
        assert!(!by_id["m-191"].needs_reprocess);
        assert!(by_id["m-195"].skip_tasks);
        assert!(by_id["m-198"].has_draft);
        assert_eq!(by_id["m-198"].short_title.as_deref(), Some("Short 198"));
        assert!(!by_id["m-199"].has_draft);
        assert_eq!(by_id["m-199"].short_title, None);

        // Exactly 4 meetings are `is_latest_in_project` (m-196..m-199, one per cycle):
        let latest_ids: HashSet<&str> = summaries
            .iter()
            .filter(|m| m.is_latest_in_project)
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(
            latest_ids,
            HashSet::from(["m-196", "m-197", "m-198", "m-199"])
        );

        // Speakers confirmation needed:
        // - m-199 is locked -> false
        // - m-197 is locked -> false
        // - m-195 (cycle-3, unconfirmed, unlocked, auto_target=true) -> true
        // - m-193 (cycle-1, unconfirmed, unlocked, auto_target=true) -> true
        // - m-194 (cycle-2, unconfirmed, unlocked, auto_target=false) -> false
        // - m-192 (cycle-0, confirmed) -> false
        assert!(!by_id["m-199"].speakers_confirmation_needed);
        assert!(!by_id["m-197"].speakers_confirmation_needed);
        assert!(by_id["m-195"].speakers_confirmation_needed);
        assert!(by_id["m-193"].speakers_confirmation_needed);
        assert!(!by_id["m-194"].speakers_confirmation_needed);
        assert!(!by_id["m-192"].speakers_confirmation_needed);

        // Second pass exercises the cached draft.json title path and yields identical results.
        let snapshot2 = {
            let guard = store.lock().unwrap();
            load_meeting_list_snapshot(
                &guard,
                crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
            )
            .unwrap()
        };
        let summaries2 = assemble_meeting_summaries(snapshot2, dir.path(), &jobs, |cid| {
            cid == "cycle-1" || cid == "cycle-3"
        });
        assert_eq!(summaries2[1].short_title.as_deref(), Some("Short 198"));
    }
}
