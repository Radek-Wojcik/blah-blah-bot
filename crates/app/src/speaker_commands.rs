//! IPC commands for speakers: detected voices, naming, merging and voice profiles.
//!
//! Voice profiles, embeddings and sample clips are biometric data. They are kept in the local
//! database and recordings folder only; no command here sends them anywhere.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cycle_store::draft::SpeakerRefreshContext;
use queue::voices;
use serde::{Deserialize, Serialize};
use store::{ParticipantInfo, SampleRow, Store, VoiceDecision, VoiceRow};
use tauri::ipc::Response;
use tauri::{AppHandle, Emitter, State};

use crate::cycles;
use crate::ipc::{IpcError, IpcResult};
use crate::settings::CycleRepoSetting;
use crate::state::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalVoiceProfileDto {
    pub id: String,
    pub name: String,
    pub cycle_id: Option<String>,
    pub projects: Vec<String>,
    pub sample_count: u32,
    pub updated_unix_ms: i64,
    pub has_sample_clip: bool,
    pub is_owner: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipDto {
    pub idx: u32,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceDto {
    pub voice_id: String,
    pub track: String,
    pub label: String,
    pub speech_ms: u64,
    pub decision: VoiceDecision,
    pub score: Option<f32>,
    /// The participant the matcher found, whatever the decision and even after the user named
    /// the voice after somebody else (the score belongs to this person).
    pub matched_participant_id: Option<String>,
    /// The participant the matcher found, for a suggestion.
    pub suggested_participant_id: Option<String>,
    /// Display name of the suggested participant (even when from another project or global).
    pub suggested_participant_name: Option<String>,
    /// Projects the suggested participant belongs to (empty for unlinked global).
    pub suggested_from_projects: Vec<String>,
    /// The participant the voice is named after (automatic match or the user's choice).
    pub assigned_participant_id: Option<String>,
    /// Display name of the assigned participant (available even before linking into the cycle).
    pub assigned_participant_name: Option<String>,
    pub confirmed: bool,
    pub merged_into: Option<String>,
    pub clips: Vec<ClipDto>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantDto {
    /// The key voices are assigned to (for a cycle participant it includes the cycle).
    pub id: String,
    pub name: String,
    pub sample_count: u32,
    pub speech_ms: u64,
    /// The cycle the participant belongs to; absent for the legacy local list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle_id: Option<String>,
    /// The participant's id in `cycle.yaml` (what an item's assignee refers to).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle_participant_id: Option<String>,
}

impl From<ParticipantInfo> for ParticipantDto {
    fn from(p: ParticipantInfo) -> Self {
        Self {
            cycle_participant_id: p.cycle_participant_id,
            id: p.id,
            name: p.name,
            sample_count: p.sample_count,
            speech_ms: p.speech_ms,
            cycle_id: p.cycle_id,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoicesData {
    pub meeting_id: String,
    pub cycle_id: Option<String>,
    pub voices: Vec<VoiceDto>,
    pub participants: Vec<ParticipantDto>,
    pub all_confirmed: bool,
}

fn to_dto(
    v: VoiceRow,
    clips: &[store::ClipRow],
    raw_transcript: Option<&queue::transcript::RawTranscript>,
    all_participants: &[ParticipantInfo],
    current_cycle: Option<&str>,
    threshold: f32,
) -> VoiceDto {
    let suggested_id = (v.decision == VoiceDecision::Suggested)
        .then(|| v.matched_participant.clone())
        .flatten();
    let suggested_info = suggested_id
        .as_deref()
        .and_then(|sid| all_participants.iter().find(|p| p.id == sid));
    let suggested_from_projects = suggested_info
        .map(|p| {
            if current_cycle.is_some_and(|cid| p.projects.iter().any(|c| c == cid)) {
                Vec::new()
            } else {
                p.projects
                    .iter()
                    .filter(|c| Some(c.as_str()) != current_cycle)
                    .cloned()
                    .collect()
            }
        })
        .unwrap_or_default();
    let assigned_participant_name = v
        .assigned_participant
        .as_deref()
        .and_then(|aid| all_participants.iter().find(|p| p.id == aid))
        .map(|p| p.name.clone());
    let confirmed = store::voice_confirmed_at_threshold(&v, threshold);
    VoiceDto {
        clips: clips
            .iter()
            .filter(|c| c.voice_id == v.voice_id)
            .map(|c| {
                let text = if c.text.trim().is_empty() {
                    raw_transcript
                        .map(|raw| {
                            voices::snippet_for_clip(
                                raw,
                                &v.voice_id,
                                &v.track,
                                c.start_ms,
                                c.end_ms,
                            )
                        })
                        .unwrap_or_default()
                } else {
                    c.text.clone()
                };
                ClipDto {
                    idx: c.idx,
                    start_ms: c.start_ms,
                    end_ms: c.end_ms,
                    text,
                }
            })
            .collect(),
        suggested_participant_name: suggested_info.map(|p| p.name.clone()),
        suggested_from_projects,
        suggested_participant_id: suggested_id,
        matched_participant_id: v.matched_participant.clone(),
        voice_id: v.voice_id,
        track: v.track,
        label: v.label,
        speech_ms: v.speech_ms,
        decision: v.decision,
        score: v.score,
        assigned_participant_id: v.assigned_participant.clone(),
        assigned_participant_name,
        confirmed,
        merged_into: v.merged_into,
    }
}

/// The cycle of a meeting, if it has one.
fn meeting_cycle(store: &Store, meeting_id: &str) -> IpcResult<Option<String>> {
    Ok(store
        .get_report_settings(meeting_id)?
        .and_then(|s| s.cycle_id))
}

/// The participants a screen lists: those of `cycle_id`, else those of the meeting's cycle,
/// else the legacy local list. The stored participants of a cycle are first brought in line
/// with `cycle.yaml`, so a change made outside the application (a pull) shows up.
fn participants_for(
    repos: &[CycleRepoSetting],
    store: &Store,
    cycle_id: Option<&str>,
    meeting_id: Option<&str>,
) -> IpcResult<Vec<ParticipantInfo>> {
    let cycle = match (cycle_id, meeting_id) {
        (Some(c), _) => Some(c.to_string()),
        (None, Some(m)) => meeting_cycle(store, m)?,
        (None, None) => None,
    };
    if let Some(c) = &cycle {
        if let Err(e) = cycles::sync_cycle(repos, store, c) {
            tracing::warn!(cycle = %c, error = %e, "participant sync failed");
        }
    }
    Ok(store.list_participants_for(cycle.as_deref())?)
}

struct VoicesDataSnapshot {
    cycle_id: Option<String>,
    participants: Vec<ParticipantInfo>,
    voices: Vec<VoiceRow>,
    clips: Vec<store::ClipRow>,
    all_participants: Vec<ParticipantInfo>,
    meeting_dir: Option<PathBuf>,
}

fn load_voices_snapshot(
    repos: &[CycleRepoSetting],
    store: &Store,
    id: &str,
    recordings_root: Option<&Path>,
) -> IpcResult<VoicesDataSnapshot> {
    let cycle_id = meeting_cycle(store, id)?;
    let participants = participants_for(repos, store, cycle_id.as_deref(), Some(id))?;
    let voices = store.list_meeting_voices(id)?;
    let clips = store.list_clips(id)?;
    let meeting_dir = if clips.iter().any(|c| c.text.trim().is_empty()) {
        recordings_root.and_then(|root| {
            store
                .get_meeting(id)
                .ok()
                .flatten()
                .map(|details| root.join(details.meeting.dir))
        })
    } else {
        None
    };
    let all_participants = store.list_participants()?;
    Ok(VoicesDataSnapshot {
        cycle_id,
        participants,
        voices,
        clips,
        all_participants,
        meeting_dir,
    })
}

fn build_voices_data(id: &str, threshold: f32, snap: VoicesDataSnapshot) -> VoicesData {
    let raw_transcript = snap
        .meeting_dir
        .as_deref()
        .and_then(|dir| queue::transcript::TranscriptFiles::new(dir).load_raw().ok());
    let all_confirmed = voices::all_voices_confirmed(&snap.voices, threshold);
    // The labels of the transcript ("Speaker 1") are shown as they are; the screen lists voices
    // by their order of appearance, which is the diarization label order.
    VoicesData {
        meeting_id: id.to_string(),
        voices: snap
            .voices
            .into_iter()
            .map(|v| {
                to_dto(
                    v,
                    &snap.clips,
                    raw_transcript.as_ref(),
                    &snap.all_participants,
                    snap.cycle_id.as_deref(),
                    threshold,
                )
            })
            .collect(),
        participants: snap.participants.into_iter().map(Into::into).collect(),
        all_confirmed,
        cycle_id: snap.cycle_id,
    }
}

#[cfg(test)]
fn voices_data_in(repos: &[CycleRepoSetting], store: &Store, id: &str) -> IpcResult<VoicesData> {
    voices_data_in_at(
        repos,
        store,
        id,
        crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
        None,
    )
}

#[cfg(test)]
fn voices_data_in_at(
    repos: &[CycleRepoSetting],
    store: &Store,
    id: &str,
    threshold: f32,
    recordings_root: Option<&Path>,
) -> IpcResult<VoicesData> {
    let snap = load_voices_snapshot(repos, store, id, recordings_root)?;
    Ok(build_voices_data(id, threshold, snap))
}

fn voices_data(state: &AppState, id: &str) -> IpcResult<VoicesData> {
    let repos = state.cycle_repos();
    let threshold = state
        .settings()
        .map(|s| s.speaker_recognition_threshold)
        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
    let root = state.recordings_root().ok();
    let snap = state.with_store_ipc(|s| load_voices_snapshot(&repos, s, id, root.as_deref()))?;
    Ok(build_voices_data(id, threshold, snap))
}

struct VoiceDisplaySnapshot {
    voices: Vec<store::VoiceRow>,
    participants: Vec<store::ParticipantInfo>,
}

fn snapshot_display_names(store: &Store, meeting_id: &str) -> VoiceDisplaySnapshot {
    VoiceDisplaySnapshot {
        voices: store.list_meeting_voices(meeting_id).unwrap_or_default(),
        participants: store.list_participants().unwrap_or_default(),
    }
}

pub(crate) struct MeetingSyncBundle {
    snap: voices::SpeakerSyncSnapshot,
    locked: bool,
    cycle_participants: Vec<(String, String)>,
    voice_to_participant: HashMap<String, String>,
    /// The same mapping before the naming decision (empty when unknown).
    previous_voice_to_participant: HashMap<String, String>,
    /// Store participant id -> cycle participant id.
    id_to_cycle_slug: HashMap<String, String>,
}

/// Maps each voice to the cycle participant it is confirmed as. Unconfirmed (suggested) voices
/// and participants that are not part of the meeting's cycle are skipped.
fn confirmed_voice_map(
    voices: &[store::VoiceRow],
    id_to_cycle_slug: &HashMap<String, String>,
) -> HashMap<String, String> {
    let by_id: HashMap<&str, &store::VoiceRow> =
        voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
    let mut map = HashMap::new();
    for v in voices {
        let mut current = v;
        for _ in 0..voices.len() {
            match current
                .merged_into
                .as_deref()
                .and_then(|id| by_id.get(id).copied())
            {
                Some(next) => current = next,
                None => break,
            }
        }
        if !current.confirmed {
            continue;
        }
        if let Some(slug) = current
            .assigned_participant
            .as_deref()
            .and_then(|pid| id_to_cycle_slug.get(pid))
        {
            map.insert(v.voice_id.clone(), slug.clone());
        }
    }
    map
}

pub(crate) fn collect_meeting_sync_bundle(
    store: &Store,
    meeting_id: &str,
    root: &Path,
) -> Option<MeetingSyncBundle> {
    let snap = voices::collect_speaker_sync_snapshot(store, meeting_id, root)
        .map_err(
            |e| tracing::warn!(meeting = %meeting_id, error = %e, "speaker sync snapshot failed"),
        )
        .ok()
        .flatten()?;
    // Only an operation that is sending right now holds the draft back: after publication the
    // names persist in `work/draft.json` (what was sent stays in `work/publish/<n>`).
    let locked = publishers::flow::is_sending(store, meeting_id).unwrap_or(true);
    let scoped_participants = snap.cycle_participants.clone();
    let id_to_cycle_slug: HashMap<String, String> = scoped_participants
        .iter()
        .map(|p| {
            let slug = p
                .cycle_participant_id
                .clone()
                .unwrap_or_else(|| p.id.clone());
            (p.id.clone(), slug)
        })
        .collect();
    let cycle_participants: Vec<(String, String)> = scoped_participants
        .iter()
        .map(|p| {
            let slug = p
                .cycle_participant_id
                .clone()
                .unwrap_or_else(|| p.id.clone());
            (slug, p.name.clone())
        })
        .collect();
    let voice_to_participant = confirmed_voice_map(&snap.voices, &id_to_cycle_slug);
    Some(MeetingSyncBundle {
        snap,
        locked,
        cycle_participants,
        voice_to_participant,
        previous_voice_to_participant: HashMap::new(),
        id_to_cycle_slug,
    })
}

fn parse_generic_speaker_label(label: &str) -> Option<(Option<&str>, char, &str)> {
    let trimmed = label.trim();
    let (track, suffix) = match trimmed.rsplit_once(':') {
        Some((t, s))
            if !t.is_empty()
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
        {
            (Some(t), s.trim())
        }
        _ => (None, trimmed),
    };
    let sep_idx = suffix.find([' ', '_', '-'])?;
    if !matches!(
        suffix[..sep_idx].to_lowercase().as_str(),
        "speaker" | "mówca" | "mowca" | "participant" | "uczestnik"
    ) {
        return None;
    }
    let sep = suffix[sep_idx..].chars().next()?;
    let num = &suffix[sep_idx + sep.len_utf8()..];
    if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
        Some((track, sep, num))
    } else {
        None
    }
}

fn is_generic_speaker_label(label: &str) -> bool {
    parse_generic_speaker_label(label).is_some()
}

fn diarization_number(label: &str) -> Option<u32> {
    let (_, sep, num) = parse_generic_speaker_label(label)?;
    if sep == ' ' && !num.starts_with('0') {
        return None;
    }
    num.parse::<u32>().ok()
}

fn colliding_diarization_numbers(
    voices: &[store::VoiceRow],
    names: &HashMap<String, String>,
) -> std::collections::HashSet<u32> {
    let by_id: HashMap<&str, &store::VoiceRow> =
        voices.iter().map(|v| (v.voice_id.as_str(), v)).collect();
    let mut identities: HashMap<u32, std::collections::HashSet<String>> = HashMap::new();
    for v in voices {
        let Some(n) = diarization_number(&v.voice_id).or_else(|| diarization_number(&v.label))
        else {
            continue;
        };
        let identity = if let Some(name) = names.get(&v.voice_id) {
            format!("name:{}", name.trim().to_lowercase())
        } else {
            let mut root = v;
            for _ in 0..voices.len() {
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
        identities.entry(n).or_default().insert(identity);
    }
    identities
        .into_iter()
        .filter_map(|(n, ids)| (ids.len() > 1).then_some(n))
        .collect()
}

fn push_unique_replacement(replacements: &mut Vec<(String, String)>, from: String, to: &str) {
    if !replacements.iter().any(|(existing, _)| existing == &from) {
        replacements.push((from, to.to_string()));
    }
}

#[cfg(test)]
fn push_localized_speaker_replacements(
    replacements: &mut Vec<(String, String)>,
    from: &str,
    to: &str,
) {
    push_localized_speaker_replacements_with_collision(replacements, from, to, false);
}

fn push_localized_speaker_replacements_with_collision(
    replacements: &mut Vec<(String, String)>,
    from: &str,
    to: &str,
    bare_diarization_collides: bool,
) {
    let parsed = parse_generic_speaker_label(from);
    let is_bare_diarization = parsed
        .as_ref()
        .is_some_and(|(track, sep, num)| track.is_none() && (*sep != ' ' || num.starts_with('0')));
    if !(bare_diarization_collides && is_bare_diarization) {
        push_unique_replacement(replacements, from.to_string(), to);
    }

    let Some((track, sep, num)) = parsed else {
        return;
    };

    if sep == ' ' && !num.starts_with('0') {
        // 1-based localized transcript labels ("Speaker 1", "Mówca 1"): keep separate from
        // 0-based diarization IDs ("Speaker_01", "SPEAKER_01") so Speaker 1 (SPEAKER_00) never
        // collides with SPEAKER_01.
        for candidate in [
            format!("Speaker {num}"),
            format!("SPEAKER {num}"),
            format!("Mówca {num}"),
            format!("MÓWCA {num}"),
            format!("Mowca {num}"),
            format!("MOWCA {num}"),
            format!("Participant {num}"),
            format!("Uczestnik {num}"),
        ] {
            push_unique_replacement(replacements, candidate, to);
        }
        return;
    }

    // 0-based diarization IDs: emit zero-padded 2-digit form (0 -> 00, 1 -> 01, 11 -> 11) and,
    // for single-digit underscore/hyphen forms, also the unpadded form (Speaker_1 / SPEAKER_1)
    // while keeping space-separated 1-based labels ("Speaker 1") completely separate.
    let parsed_num = num.parse::<u32>().ok();
    let padded = match parsed_num {
        Some(n) => format!("{n:02}"),
        None => num.to_string(),
    };
    let mut digit_forms = vec![padded.clone()];
    if let Some(n) = parsed_num {
        let unpadded = n.to_string();
        if unpadded != padded {
            digit_forms.push(unpadded);
        }
    }
    if let Some(t) = track {
        for digits in &digit_forms {
            for candidate in [
                format!("{t}:SPEAKER_{digits}"),
                format!("{t}:Speaker_{digits}"),
                format!("{t}:speaker_{digits}"),
                format!("{t}:SPEAKER-{digits}"),
                format!("{t}:Speaker-{digits}"),
            ] {
                push_unique_replacement(replacements, candidate, to);
            }
        }
    }
    if bare_diarization_collides {
        return;
    }
    for digits in &digit_forms {
        for candidate in [
            format!("SPEAKER_{digits}"),
            format!("Speaker_{digits}"),
            format!("speaker_{digits}"),
            format!("SPEAKER-{digits}"),
            format!("Speaker-{digits}"),
            format!("MÓWCA_{digits}"),
            format!("Mówca_{digits}"),
            format!("MOWCA_{digits}"),
            format!("Mowca_{digits}"),
            format!("mówca_{digits}"),
            format!("mowca_{digits}"),
            format!("MÓWCA-{digits}"),
            format!("Mówca-{digits}"),
            format!("MOWCA-{digits}"),
            format!("Mowca-{digits}"),
            format!("Participant_{digits}"),
            format!("Uczestnik_{digits}"),
        ] {
            push_unique_replacement(replacements, candidate, to);
        }
    }
    if padded.starts_with('0') {
        for candidate in [
            format!("SPEAKER {padded}"),
            format!("Speaker {padded}"),
            format!("MÓWCA {padded}"),
            format!("Mówca {padded}"),
            format!("MOWCA {padded}"),
            format!("Mowca {padded}"),
        ] {
            push_unique_replacement(replacements, candidate, to);
        }
    }
}

fn build_speaker_replacements(
    snap: &voices::SpeakerSyncSnapshot,
    names: &HashMap<String, String>,
    extra_replacements: &[(String, String)],
    write_named_transcript: bool,
) -> Vec<(String, String)> {
    let mut replacements: Vec<(String, String)> = Vec::new();
    let colliding_nums = colliding_diarization_numbers(&snap.voices, names);

    if let Ok(raw) = queue::transcript::TranscriptFiles::new(&snap.meeting_dir).load_raw() {
        let mut view = queue::transcript::compose(&raw, &queue::transcript::Edits::default());
        voices::apply_names(&mut view, &snap.voices, names);
        for (orig, updated) in raw.speakers.iter().zip(view.speakers.iter()) {
            if orig.label != updated.label {
                let collides =
                    diarization_number(&orig.label).is_some_and(|n| colliding_nums.contains(&n));
                push_localized_speaker_replacements_with_collision(
                    &mut replacements,
                    &orig.label,
                    &updated.label,
                    collides,
                );
            }
        }
        if write_named_transcript {
            if let Err(e) = queue::context::write_named_transcript_from(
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
    }
    for v in &snap.voices {
        if let Some(name) = names.get(&v.voice_id) {
            let voice_collides =
                diarization_number(&v.voice_id).is_some_and(|n| colliding_nums.contains(&n));
            if v.voice_id != *name {
                push_localized_speaker_replacements_with_collision(
                    &mut replacements,
                    &v.voice_id,
                    name,
                    voice_collides,
                );
            }
            if v.label != *name {
                let label_collides =
                    diarization_number(&v.label).is_some_and(|n| colliding_nums.contains(&n));
                push_localized_speaker_replacements_with_collision(
                    &mut replacements,
                    &v.label,
                    name,
                    label_collides,
                );
            }
        }
    }
    // Only generic labels ("Speaker 2") are replaced across the text. A real name (renaming
    // "Aleks" to "Paulina") could also be a different person called Aleks in the summary.
    for (old, new) in extra_replacements {
        if is_generic_speaker_label(old) {
            let collides = diarization_number(old).is_some_and(|n| colliding_nums.contains(&n));
            push_localized_speaker_replacements_with_collision(
                &mut replacements,
                old,
                new,
                collides,
            );
        }
    }

    replacements
}

/// Non-destructively applies the current speaker names from a pre-fetched [`MeetingSyncBundle`]
/// onto an in-memory `Draft` (without writing `draft.json` or `transcript.named.json`). Used
/// before publishing so any remaining generic speaker labels or `Speaker_NN` placeholders are
/// resolved to real names without holding the store mutex across disk I/O.
pub(crate) fn refresh_draft_from_bundle(
    bundle: &MeetingSyncBundle,
    draft: &mut cycle_store::Draft,
) -> bool {
    let names = voices::speaker_names(&bundle.snap.voices, &bundle.snap.participants);
    if names.is_empty() {
        return false;
    }
    let replacements = build_speaker_replacements(&bundle.snap, &names, &[], false);
    let colliding = colliding_diarization_numbers(&bundle.snap.voices, &names);
    let ctx = SpeakerRefreshContext {
        replacements: &replacements,
        voice_to_participant: &bundle.voice_to_participant,
        previous_voice_to_participant: &bundle.previous_voice_to_participant,
        participants: &bundle.cycle_participants,
        update_short_title: !bundle.snap.title_edited,
        colliding_numbers: &colliding,
    };
    draft.refresh_after_speaker_change(&ctx)
}

/// Refreshes `work/transcript.named.json` and, unless the meeting is being sent right now,
/// updates `work/draft.json` (summary, auto short_title, non-edited item text, speaker-assigned
/// tasks, spoken `assignee_name`s, and resolved warnings) and computes any updated auto-generated
/// meeting title for SQLite.
fn apply_meeting_speaker_sync(
    bundle: &MeetingSyncBundle,
    extra_replacements: &[(String, String)],
) -> Result<(bool, Option<String>), String> {
    let snap = &bundle.snap;
    let names = voices::speaker_names(&snap.voices, &snap.participants);
    let replacements = build_speaker_replacements(snap, &names, extra_replacements, true);
    let colliding = colliding_diarization_numbers(&snap.voices, &names);

    // The draft is not rewritten while an outbox operation is sending it.
    if bundle.locked {
        return Ok((false, None));
    }

    let draft_files = queue::draft::DraftFiles::new(&snap.meeting_dir);
    let mut changed = false;
    let mut draft_short_title_edited = false;
    let mut updated_draft_short_title: Option<String> = None;

    if draft_files.exists() {
        let had_edits = draft_files.has_draft_edits().map_err(|e| e.to_string())?;
        let mut draft = draft_files.load().map_err(|e| e.to_string())?;
        draft_short_title_edited = draft.short_title_edited;
        let old_short_title = draft.short_title.clone();
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &bundle.voice_to_participant,
            previous_voice_to_participant: &bundle.previous_voice_to_participant,
            participants: &bundle.cycle_participants,
            update_short_title: !snap.title_edited,
            colliding_numbers: &colliding,
        };
        if draft.refresh_after_speaker_change(&ctx) {
            draft_files.save(&draft).map_err(|e| e.to_string())?;
            if !had_edits {
                let work = snap.meeting_dir.join("work");
                let base_path = work.join(queue::draft::BASE_HASH_FILE);
                if base_path.is_file() {
                    if let Ok(bytes) = std::fs::read(work.join(queue::draft::DRAFT_FILE)) {
                        let _ =
                            std::fs::write(&base_path, queue::draft::sha256_hex(&bytes).as_bytes());
                    }
                }
            }
            if draft.short_title != old_short_title {
                updated_draft_short_title = draft.short_title.clone();
            }
            changed = true;
        }
    }

    let mut new_title: Option<String> = None;
    if !snap.title_edited
        && !draft_short_title_edited
        && (snap.title_auto || queue::draft::is_auto_generated_title(&snap.title))
    {
        let substituted = queue::draft::substitute_speaker_labels(&snap.title, &replacements);
        if substituted != snap.title {
            new_title = Some(substituted);
            changed = true;
        } else if let Some(st) = updated_draft_short_title {
            if st != snap.title {
                new_title = Some(st);
                changed = true;
            }
        }
    }

    Ok((changed, new_title))
}

/// After a naming decision: sync speaker names into the meeting's stored title/description
/// and re-resolve speaker-owned tasks (without overwriting hand-edited titles or approved
/// drafts) outside the store mutex, then drop the clips of a meeting whose voices are all
/// confirmed.
fn meeting_sync_lock(meeting_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(meeting_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

fn finish_voice_change(
    app: &AppHandle,
    state: &AppState,
    meeting_id: &str,
    before: &VoiceDisplaySnapshot,
) -> IpcResult<()> {
    after_change(state, meeting_id, before)?;
    let _ = app.emit(crate::commands::EVENT_MEETINGS, ());
    let _ = app.emit(crate::draft_commands::EVENT_DRAFT, meeting_id);
    Ok(())
}

fn after_change(
    state: &AppState,
    meeting_id: &str,
    before: &VoiceDisplaySnapshot,
) -> IpcResult<()> {
    let sync_mutex = meeting_sync_lock(meeting_id);
    let _sync_guard = sync_mutex.lock().unwrap_or_else(|e| e.into_inner());

    let root = state.recordings_root()?;
    let days = state.processing().settings()?.clip_max_days;
    let mut bundle = state.with_store(|s| Ok(collect_meeting_sync_bundle(s, meeting_id, &root)))?;
    if let Some(b) = bundle.as_mut() {
        b.previous_voice_to_participant = confirmed_voice_map(&before.voices, &b.id_to_cycle_slug);
    }
    let mut new_title: Option<String> = None;
    let mut synced = false;
    let mut names_changed = false;
    if let Some(bundle) = bundle {
        let before_names = voices::voice_display_names(
            &before.voices,
            &before.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let after_names = voices::voice_display_names(
            &bundle.snap.voices,
            &bundle.snap.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let extra = voices::diff_voice_display_names(&before_names, &after_names);
        names_changed = !extra.is_empty();
        match apply_meeting_speaker_sync(&bundle, &extra) {
            Ok((changed, title)) => {
                synced = changed;
                new_title = title;
            }
            Err(e) => {
                tracing::warn!(meeting = %meeting_id, error = %e, "speaker name sync failed");
            }
        }
    }
    let threshold = state
        .settings()
        .map(|s| s.speaker_recognition_threshold)
        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
    state.with_store(|s| {
        if let Some(title) = new_title.as_deref() {
            s.rename_meeting_auto(meeting_id, title)?;
        }
        voices::sweep_clips(s, &root, days, queue::now_ms(), threshold).map(|_| ())
    })?;
    if synced || new_title.is_some() || names_changed {
        // A refresh: a voice change must not write a stub or replace a newer report.
        if let Err(e) = crate::local_export::refresh_export(state, meeting_id) {
            tracing::warn!(
                meeting = %meeting_id,
                error = %e,
                "automatic local markdown export after speaker sync failed"
            );
        }
    }
    // If the meeting is in Automatic publishing mode and all speakers are now confirmed,
    // proceed with automatic publishing.
    state.publishing().draft_completed(meeting_id);
    Ok(())
}

fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "p{:x}{:x}",
        queue::now_ms(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Names a voice after the person called `name`. In a meeting of a cycle the person is one
/// of the cycle's (added to `cycle.yaml` and to the store when new); without a cycle it is
/// one of the legacy list. Returns `false` when the voice does not exist.
#[allow(clippy::too_many_arguments)]
fn name_voice_after_new_at(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    name: &str,
    threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> IpcResult<bool> {
    let name = clean_name(name)?;
    let participant = match meeting_cycle(store, meeting_id)? {
        Some(cycle) => cycles::add_cycle_participant(repos, store, &cycle, &name)?.id,
        None => voices::find_or_create_participant(
            store,
            meeting_id,
            &name,
            &new_id(),
            queue::now_ms(),
        )?,
    };
    Ok(voices::assign_voice_with_limit(
        store,
        meeting_id,
        voice_id,
        Some(&participant),
        queue::now_ms(),
        threshold,
        max_samples,
        recordings_root,
    )?)
}

#[cfg(test)]
fn name_voice_after_new(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    name: &str,
) -> IpcResult<bool> {
    name_voice_after_new_at(
        repos,
        store,
        meeting_id,
        voice_id,
        name,
        crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
        crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize,
        None,
    )
}

/// A new participant: of the cycle (also written to `cycle.yaml`) or of the legacy list.
/// Compound names like `"Aleks i Paulina"` are split into separate participants.
fn create_participant_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    cycle_id: Option<&str>,
    name: &str,
) -> IpcResult<ParticipantDto> {
    let name = clean_name(name)?;
    let duplicate = || IpcError::new("duplicate", "a participant with this name already exists");
    let parts = cycles::split_participant_names(&name);
    let names = if parts.len() > 1 { parts } else { vec![name] };

    match cycle_id {
        Some(cycle) => {
            let existing = store.participants_for_cycle(cycle)?;
            if names.len() == 1 {
                let single = &names[0];
                let taken = existing.iter().any(|p| cycles::same_name(&p.name, single));
                if taken {
                    return Err(duplicate());
                }
                return Ok(cycles::add_cycle_participant(repos, store, cycle, single)?.into());
            }
            let any_new = names
                .iter()
                .any(|n| !existing.iter().any(|p| cycles::same_name(&p.name, n)));
            if !any_new {
                return Err(duplicate());
            }
            let added = cycles::add_cycle_participants(repos, store, cycle, &names.join(", "))?;
            added
                .into_iter()
                .next()
                .map(Into::into)
                .ok_or_else(duplicate)
        }
        None => {
            if names.len() == 1 {
                let single = &names[0];
                if store.find_participant_by_name_in(None, single)?.is_some() {
                    return Err(duplicate());
                }
                let id = new_id();
                store
                    .create_participant(&id, single, queue::now_ms())
                    .map_err(|_| duplicate())?;
                return Ok(ParticipantDto {
                    id,
                    name: single.clone(),
                    sample_count: 0,
                    speech_ms: 0,
                    cycle_id: None,
                    cycle_participant_id: None,
                });
            }
            let mut first: Option<ParticipantDto> = None;
            let mut created_any = false;
            for part in &names {
                if let Some(existing) = store.find_participant_by_name_in(None, part)? {
                    if first.is_none() {
                        let listed = store.list_participants().unwrap_or_default();
                        let stats = listed.iter().find(|p| p.id == existing.id);
                        first = Some(ParticipantDto {
                            id: existing.id.clone(),
                            name: existing.name,
                            sample_count: stats.map_or(0, |p| p.sample_count),
                            speech_ms: stats.map_or(0, |p| p.speech_ms),
                            cycle_id: None,
                            cycle_participant_id: None,
                        });
                    }
                    continue;
                }
                let id = new_id();
                store
                    .create_participant(&id, part, queue::now_ms())
                    .map_err(|_| duplicate())?;
                created_any = true;
                if first.is_none() {
                    first = Some(ParticipantDto {
                        id,
                        name: part.clone(),
                        sample_count: 0,
                        speech_ms: 0,
                        cycle_id: None,
                        cycle_participant_id: None,
                    });
                }
            }
            if !created_any {
                return Err(duplicate());
            }
            first.ok_or_else(duplicate)
        }
    }
}

fn rename_participant_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    participant_id: &str,
    name: &str,
) -> IpcResult<()> {
    let name = clean_name(name)?;
    let info = cycles::find_participant(store, participant_id)?
        .ok_or_else(|| IpcError::new("not_found", "participant not found"))?;
    if !info.projects.is_empty() || info.cycle_id.is_some() {
        return cycles::rename_cycle_participant(repos, store, &info, &name);
    }
    let taken = store
        .list_participants_for(None)?
        .iter()
        .any(|p| p.id != participant_id && cycles::same_name(&p.name, &name));
    if taken {
        return Err(IpcError::new(
            "duplicate",
            "a participant with this name already exists",
        ));
    }
    let renamed = store.rename_participant(participant_id, &name)?;
    if renamed {
        Ok(())
    } else {
        Err(IpcError::new("not_found", "participant not found"))
    }
}

fn sample_clip_shared_by_other(
    store: &Store,
    participant_id: &str,
    rel_path: &str,
) -> IpcResult<bool> {
    let target = rel_path.trim();
    if target.is_empty() {
        return Ok(false);
    }
    let target_norm = target.replace('\\', "/");
    let all = store.list_all_participants_with_profiles()?;
    Ok(all.into_iter().any(|p| {
        p.id != participant_id
            && p.sample_clip_file
                .as_deref()
                .map(str::trim)
                .is_some_and(|other| other.replace('\\', "/") == target_norm)
    }))
}

/// Remove a participant's retained biometric sample clip from disk unless another participant
/// still points to the same file. Returns `true` when both the participant's own clip and default
/// clip path are unshared (so `queue::voices` reset/delete helpers can remove them safely).
fn cleanup_participant_sample_clip(
    store: &Store,
    recordings_root: &Path,
    participant_id: &str,
) -> IpcResult<bool> {
    let own_rel = store
        .get_participant(participant_id)?
        .and_then(|p| p.sample_clip_file)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let default_rel = voices::participant_sample_clip_rel(participant_id);
    let shared_own = own_rel
        .as_deref()
        .is_some_and(|rel| sample_clip_shared_by_other(store, participant_id, rel).unwrap_or(true));
    let shared_default =
        sample_clip_shared_by_other(store, participant_id, &default_rel).unwrap_or(true);

    if !shared_own && !shared_default {
        return Ok(true);
    }

    if let Some(rel) = own_rel {
        if !shared_own {
            voices::remove_files(recordings_root, &[rel]);
        }
    }
    if !shared_default {
        voices::remove_files(recordings_root, &[default_rel]);
    }
    store.set_participant_sample_clip(participant_id, None)?;
    store.reset_profile(participant_id)?;
    Ok(false)
}

fn delete_participant_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    recordings_root: &Path,
    participant_id: &str,
) -> IpcResult<()> {
    let info = cycles::find_participant(store, participant_id)?;
    let unshared = cleanup_participant_sample_clip(store, recordings_root, participant_id)?;
    if let Some(p) = info {
        let mut cycles_to_clean = p.projects.clone();
        if let Some(cid) = p.cycle_id.as_deref() {
            if !cycles_to_clean.iter().any(|c| c == cid) {
                cycles_to_clean.push(cid.to_string());
            }
        }
        for cid in cycles_to_clean {
            if let Ok(rows) = store.participants_for_cycle(&cid) {
                if let Some(in_cycle) = rows.into_iter().find(|r| r.id == p.id) {
                    let _ = cycles::delete_cycle_participant(repos, store, &in_cycle);
                }
            }
        }
    }
    if unshared {
        voices::delete_participant_profile(store, participant_id, recordings_root)?;
    } else {
        store.delete_participant(participant_id)?;
    }
    Ok(())
}

#[cfg(test)]
pub fn reset_profile_in(
    store: &Store,
    recordings_root: &Path,
    participant_id: &str,
) -> IpcResult<()> {
    if cleanup_participant_sample_clip(store, recordings_root, participant_id)? {
        voices::reset_profile(store, participant_id, recordings_root)?;
    }
    Ok(())
}

pub fn delete_voice_data_in(store: &Store, recordings_root: &Path) -> IpcResult<()> {
    let files = store.delete_all_voice_data()?;
    voices::remove_files(recordings_root, &files);
    let samples_dir = recordings_root.join(voices::VOICE_SAMPLES_DIR);
    if let Ok(entries) = std::fs::read_dir(&samples_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        let _ = std::fs::remove_dir(&samples_dir);
    }
    Ok(())
}

fn clean_name(name: &str) -> IpcResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(IpcError::new(
            "invalid",
            "enter a name of 1 to 80 characters",
        ));
    }
    Ok(name.to_string())
}

#[tauri::command]
pub fn get_meeting_voices(state: State<'_, AppState>, id: String) -> IpcResult<VoicesData> {
    voices_data(&state, &id)
}

#[allow(clippy::too_many_arguments)]
fn assign_voice_in_at(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    participant_id: Option<&str>,
    threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> IpcResult<bool> {
    if let Some(pid) = participant_id {
        if let Some(cycle) = meeting_cycle(store, meeting_id)? {
            let already_in_cycle = store
                .participants_for_cycle(&cycle)?
                .iter()
                .any(|p| p.id == pid);
            if !already_in_cycle {
                cycles::add_existing_participant_to_cycle(repos, store, &cycle, pid)?;
            }
        }
    }
    Ok(voices::assign_voice_with_limit(
        store,
        meeting_id,
        voice_id,
        participant_id,
        queue::now_ms(),
        threshold,
        max_samples,
        recordings_root,
    )?)
}

#[cfg(test)]
fn assign_voice_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    participant_id: Option<&str>,
) -> IpcResult<bool> {
    assign_voice_in_at(
        repos,
        store,
        meeting_id,
        voice_id,
        participant_id,
        crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
        crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize,
        None,
    )
}

#[tauri::command]
pub fn assign_voice(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    voice_id: String,
    participant_id: Option<String>,
) -> IpcResult<VoicesData> {
    let repos = state.cycle_repos();
    let settings = state.settings().ok();
    let threshold = settings
        .as_ref()
        .map(|s| s.speaker_recognition_threshold)
        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
    let max_samples = settings
        .as_ref()
        .map(|s| s.voice_samples_per_person as usize)
        .unwrap_or(crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize);
    let root = state.recordings_root().ok();
    let (before, ok) = state.with_store_ipc(|s| {
        let before = snapshot_display_names(s, &id);
        let ok = assign_voice_in_at(
            &repos,
            s,
            &id,
            &voice_id,
            participant_id.as_deref(),
            threshold,
            max_samples,
            root.as_deref(),
        )?;
        Ok((before, ok))
    })?;
    if !ok {
        return Err(IpcError::new("not_found", "voice not found"));
    }
    finish_voice_change(&app, &state, &id, &before)?;
    voices_data(&state, &id)
}

/// Name a voice after a new participant (or an existing one with the same name).
#[tauri::command]
pub fn assign_voice_new(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    voice_id: String,
    name: String,
) -> IpcResult<VoicesData> {
    let repos = state.cycle_repos();
    let settings = state.settings().ok();
    let threshold = settings
        .as_ref()
        .map(|s| s.speaker_recognition_threshold)
        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
    let max_samples = settings
        .as_ref()
        .map(|s| s.voice_samples_per_person as usize)
        .unwrap_or(crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize);
    let root = state.recordings_root().ok();
    let (before, ok) = state.with_store_ipc(|s| {
        let before = snapshot_display_names(s, &id);
        let ok = name_voice_after_new_at(
            &repos,
            s,
            &id,
            &voice_id,
            &name,
            threshold,
            max_samples,
            root.as_deref(),
        )?;
        Ok((before, ok))
    })?;
    if !ok {
        return Err(IpcError::new("not_found", "voice not found"));
    }
    finish_voice_change(&app, &state, &id, &before)?;
    voices_data(&state, &id)
}

#[tauri::command]
pub fn merge_voices(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    voice_id: String,
    into: Option<String>,
) -> IpcResult<VoicesData> {
    let settings = state.settings().ok();
    let threshold = settings
        .as_ref()
        .map(|s| s.speaker_recognition_threshold)
        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
    let max_samples = settings
        .as_ref()
        .map(|s| s.voice_samples_per_person as usize)
        .unwrap_or(crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize);
    let root = state.recordings_root().ok();
    let (before, ok) = state.with_store(|s| {
        let before = snapshot_display_names(s, &id);
        let ok = voices::merge_voice_with_limit(
            s,
            &id,
            &voice_id,
            into.as_deref(),
            queue::now_ms(),
            threshold,
            max_samples,
            root.as_deref(),
        )?;
        Ok((before, ok))
    })?;
    if !ok {
        return Err(IpcError::new(
            "invalid",
            "these voices cannot be merged (unknown voice, itself, or a loop)",
        ));
    }
    finish_voice_change(&app, &state, &id, &before)?;
    voices_data(&state, &id)
}

#[cfg(test)]
pub fn confirm_matches_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
) -> IpcResult<usize> {
    confirm_matches_in_at(
        repos,
        store,
        meeting_id,
        crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
    )
}

#[cfg(test)]
pub fn confirm_matches_in_at(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    threshold: f32,
) -> IpcResult<usize> {
    confirm_matches_in_at_limit(
        repos,
        store,
        meeting_id,
        threshold,
        crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize,
        None,
    )
}

pub fn confirm_matches_in_at_limit(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> IpcResult<usize> {
    if let Some(cycle) = meeting_cycle(store, meeting_id)? {
        for v in store.list_meeting_voices(meeting_id)? {
            if v.decision == VoiceDecision::Auto
                && !store::voice_confirmed_at_threshold(&v, threshold)
            {
                if let Some(pid) = v.assigned_participant.as_deref() {
                    let already_in_cycle = store
                        .participants_for_cycle(&cycle)?
                        .iter()
                        .any(|p| p.id == pid);
                    if !already_in_cycle {
                        cycles::add_existing_participant_to_cycle(repos, store, &cycle, pid)?;
                    }
                }
            }
        }
    }
    Ok(voices::confirm_automatic_with_limit(
        store,
        meeting_id,
        queue::now_ms(),
        threshold,
        max_samples,
        recordings_root,
    )?)
}

/// Accept all automatic matches of a meeting.
#[tauri::command]
pub fn confirm_matches(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> IpcResult<VoicesData> {
    let repos = state.cycle_repos();
    let settings = state.settings().ok();
    let threshold = settings
        .as_ref()
        .map(|s| s.speaker_recognition_threshold)
        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
    let max_samples = settings
        .as_ref()
        .map(|s| s.voice_samples_per_person as usize)
        .unwrap_or(crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize);
    let root = state.recordings_root().ok();
    let before = state.with_store_ipc(|s| {
        let before = snapshot_display_names(s, &id);
        confirm_matches_in_at_limit(&repos, s, &id, threshold, max_samples, root.as_deref())?;
        Ok(before)
    })?;
    finish_voice_change(&app, &state, &id, &before)?;
    voices_data(&state, &id)
}

/// A sample clip as WAV bytes. Only clips of this meeting's rows are served.
#[tauri::command]
pub fn voice_clip(
    state: State<'_, AppState>,
    id: String,
    voice_id: String,
    idx: u32,
) -> IpcResult<Response> {
    let clip = state
        .with_store(|s| s.list_clips(&id))?
        .into_iter()
        .find(|c| c.voice_id == voice_id && c.idx == idx)
        .ok_or_else(|| IpcError::new("not_found", "clip not found"))?;
    let bytes = std::fs::read(state.recordings_root()?.join(clip.file))?;
    Ok(Response::new(bytes))
}

/// The participants of a cycle: `cycle_id`, else the cycle of `meeting_id`; without either
/// the legacy local list (participants made before cycles existed).
#[tauri::command]
pub fn list_participants(
    state: State<'_, AppState>,
    cycle_id: Option<String>,
    meeting_id: Option<String>,
) -> IpcResult<Vec<ParticipantDto>> {
    let repos = state.cycle_repos();
    Ok(state
        .with_store_ipc(|s| {
            participants_for(&repos, s, cycle_id.as_deref(), meeting_id.as_deref())
        })?
        .into_iter()
        .map(Into::into)
        .collect())
}

/// Creates a participant in `cycle_id` (written to `cycle.yaml` too) or, without a cycle, in
/// the legacy list.
#[tauri::command]
pub fn create_participant(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    cycle_id: Option<String>,
) -> IpcResult<ParticipantDto> {
    let repos = state.cycle_repos();
    let created =
        state.with_store_ipc(|s| create_participant_in(&repos, s, cycle_id.as_deref(), &name))?;
    if let Err(e) = app.emit(crate::cycle_commands::EVENT_CYCLES, ()) {
        tracing::warn!(error = %e, "could not emit the projects change");
    }
    Ok(created)
}

#[cfg(test)]
fn collect_participant_sync_snapshots(
    store: &Store,
    participant_id: &str,
    root: &Path,
) -> store::Result<Vec<voices::SpeakerSyncSnapshot>> {
    let mut snaps = Vec::new();
    for m in store.list_summaries()? {
        let voices = store.list_meeting_voices(&m.meeting.id)?;
        if voices
            .iter()
            .any(|v| v.assigned_participant.as_deref() == Some(participant_id))
        {
            match voices::collect_speaker_sync_snapshot(store, &m.meeting.id, root) {
                Ok(Some(snap)) => snaps.push(snap),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        meeting = %m.meeting.id,
                        error = %e,
                        "failed to snapshot meeting for participant rename sync"
                    );
                }
            }
        }
    }
    Ok(snaps)
}

fn collect_participant_sync_bundles(
    store: &Store,
    participant_id: &str,
    root: &Path,
) -> store::Result<Vec<MeetingSyncBundle>> {
    let mut bundles = Vec::new();
    for m in store.list_summaries()? {
        let voices = store.list_meeting_voices(&m.meeting.id)?;
        if voices
            .iter()
            .any(|v| v.assigned_participant.as_deref() == Some(participant_id))
        {
            if let Some(bundle) = collect_meeting_sync_bundle(store, &m.meeting.id, root) {
                bundles.push(bundle);
            }
        }
    }
    Ok(bundles)
}

#[tauri::command]
pub fn rename_participant(
    app: AppHandle,
    state: State<'_, AppState>,
    participant_id: String,
    name: String,
) -> IpcResult<()> {
    let repos = state.cycle_repos();
    let root = state.recordings_root()?;
    let (old_name, owner, projects) = state.with_store_ipc(|s| {
        let old = cycles::find_participant(s, &participant_id)?.map(|p| p.name);
        let projects = projects_of(s, &participant_id)?;
        let owner = is_owner_profile(s, &participant_id)?;
        rename_participant_in(&repos, s, &participant_id, &name)?;
        Ok((old, owner, projects))
    })?;
    let new_name = name.trim().to_string();
    let extra = match old_name {
        Some(old) if old != new_name => vec![(old, new_name)],
        _ => Vec::new(),
    };
    let bundles =
        state.with_store(|s| collect_participant_sync_bundles(s, &participant_id, &root))?;
    let mut title_updates: Vec<(String, String)> = Vec::new();
    for bundle in &bundles {
        let sync_mutex = meeting_sync_lock(&bundle.snap.meeting_id);
        let _sync_guard = sync_mutex.lock().unwrap_or_else(|e| e.into_inner());
        match apply_meeting_speaker_sync(bundle, &extra) {
            Ok((_, Some(updated_title))) => {
                title_updates.push((bundle.snap.meeting_id.clone(), updated_title));
            }
            Ok((_, None)) => {}
            Err(e) => {
                tracing::warn!(
                    meeting = %bundle.snap.meeting_id,
                    error = %e,
                    "failed to sync speaker names after participant rename"
                );
            }
        }
    }
    if !title_updates.is_empty() {
        state.with_store(|s| {
            for (meeting_id, title) in &title_updates {
                s.rename_meeting_auto(meeting_id, title)?;
            }
            Ok(())
        })?;
    }
    // The report header names people, so exports and open reports follow a rename.
    let listed = state.with_store_ipc(|s| listed_meetings(s, Some(&participant_id)))?;
    let meetings = affected_meetings(listed, &root, owner, &projects);
    refresh_meetings(&app, &state, &meetings);
    let _ = app.emit(crate::commands::EVENT_MEETINGS, ());
    Ok(())
}

/// Delete a participant together with the voice profile (and remove them from `cycle.yaml`
/// for a cycle participant). Voices named after them become unnamed.
#[tauri::command]
pub fn delete_participant(
    app: AppHandle,
    state: State<'_, AppState>,
    participant_id: String,
) -> IpcResult<()> {
    let repos = state.cycle_repos();
    let root = state.recordings_root()?;
    let (listed, owner, projects) = state.with_store_ipc(|s| {
        // Read first: the voices are unnamed once the participant is gone.
        let listed = listed_meetings(s, Some(&participant_id))?;
        let owner = is_owner_profile(s, &participant_id)?;
        let projects = projects_of(s, &participant_id)?;
        delete_participant_in(&repos, s, &root, &participant_id)?;
        Ok((listed, owner, projects))
    })?;
    let meetings = affected_meetings(listed, &root, owner, &projects);
    refresh_meetings(&app, &state, &meetings);
    Ok(())
}

fn is_owner_profile(store: &Store, participant_id: &str) -> IpcResult<bool> {
    Ok(store
        .get_participant(participant_id)?
        .is_some_and(|p| p.is_owner))
}

/// The projects a participant belongs to: a report there can list them without a voice.
fn projects_of(store: &Store, participant_id: &str) -> IpcResult<Vec<String>> {
    Ok(cycles::find_participant(store, participant_id)?
        .map(|p| p.projects.into_iter().chain(p.cycle_id).collect())
        .unwrap_or_default())
}

/// The meetings with a detected voice, oldest first.
fn meetings_with_voices(store: &Store) -> IpcResult<Vec<String>> {
    let mut meetings = Vec::new();
    for m in listed_meetings(store, None)? {
        if !store.list_meeting_voices(&m.id)?.is_empty() {
            meetings.push(m.id);
        }
    }
    Ok(meetings)
}

/// After the participants of a project were saved: its reports list them again.
pub(crate) fn refresh_project(app: &AppHandle, state: &AppState, cycle_id: &str) -> IpcResult<()> {
    let root = state.recordings_root()?;
    let listed = state.with_store_ipc(|s| listed_meetings(s, None))?;
    let meetings = affected_meetings(listed, &root, false, &[cycle_id.to_string()]);
    refresh_meetings(app, state, &meetings);
    Ok(())
}

/// A meeting whose report header may name a participant.
struct ListedMeeting {
    id: String,
    dir: String,
    /// A voice of the meeting is named after the participant.
    named: bool,
    /// The participant whose name changes, which a task of the meeting may be assigned to.
    participant: Option<String>,
}

/// Every meeting, oldest first: meetings of one day share an export folder and the newest is
/// written last.
fn listed_meetings(store: &Store, participant_id: Option<&str>) -> IpcResult<Vec<ListedMeeting>> {
    let mut summaries = store.list_summaries()?;
    summaries.sort_by_key(|m| m.meeting.started_unix_ms);
    let mut listed = Vec::with_capacity(summaries.len());
    for m in summaries {
        let named = participant_id.is_some()
            && store
                .list_meeting_voices(&m.meeting.id)?
                .iter()
                .any(|v| v.assigned_participant.as_deref() == participant_id);
        listed.push(ListedMeeting {
            id: m.meeting.id,
            dir: m.meeting.dir,
            named,
            participant: participant_id.map(str::to_string),
        });
    }
    Ok(listed)
}

/// The meetings with a voice named after the participant or a task assigned to them (a profile
/// of no project is listed without a voice), those with a report of one of
/// `projects` (its header may list the project's participants) and, for the owner profile, those
/// with a report where the microphone recorded speech (it has no voice). Reads files, so call it
/// without the store lock.
fn affected_meetings(
    listed: Vec<ListedMeeting>,
    root: &Path,
    owner: bool,
    projects: &[String],
) -> Vec<String> {
    listed
        .into_iter()
        .filter(|m| {
            if m.named {
                return true;
            }
            let dir = root.join(&m.dir);
            let Ok(draft) = queue::draft::DraftFiles::new(&dir).load() else {
                return false;
            };
            let assigned = m.participant.as_deref().is_some_and(|id| {
                draft
                    .items
                    .iter()
                    .any(|i| i.effective_assignees().contains(&id))
            });
            assigned
                || projects.contains(&draft.cycle)
                || owner
                    && queue::transcript::TranscriptFiles::new(&dir)
                        .view()
                        .is_ok_and(|view| voices::microphone_spoke(&view))
        })
        .map(|m| m.id)
        .collect()
}

/// After the names in reports changed: writes the local exports again and tells open views.
pub(crate) fn refresh_meetings(app: &AppHandle, state: &AppState, meetings: &[String]) {
    for meeting_id in meetings {
        if let Err(e) = crate::local_export::refresh_export(state, meeting_id) {
            tracing::warn!(
                meeting = %meeting_id,
                error = %e,
                "automatic local markdown export after a change of names failed"
            );
        }
        let _ = app.emit(crate::draft_commands::EVENT_DRAFT, meeting_id);
    }
}

/// Delete every voice profile, stored voice embedding and sample clip.
#[tauri::command]
pub fn delete_voice_data(app: AppHandle, state: State<'_, AppState>) -> IpcResult<()> {
    let root = state.recordings_root()?;
    let meetings = state.with_store_ipc(|s| {
        // Read first: the voices are gone afterwards.
        let meetings = meetings_with_voices(s)?;
        delete_voice_data_in(s, &root)?;
        Ok(meetings)
    })?;
    refresh_meetings(&app, &state, &meetings);
    Ok(())
}

/// One person affected by "Trim now".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTrimPersonDto {
    pub id: String,
    pub name: String,
    pub samples: usize,
    pub clips: usize,
}

/// What "Trim now" removes (preview) or removed (after the run).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceTrimDto {
    pub samples: usize,
    pub clips: usize,
    pub people: Vec<VoiceTrimPersonDto>,
}

impl From<voices::TrimReport> for VoiceTrimDto {
    fn from(r: voices::TrimReport) -> Self {
        Self {
            samples: r.samples,
            clips: r.clips,
            people: r
                .people
                .into_iter()
                .map(|p| VoiceTrimPersonDto {
                    id: p.participant_id,
                    name: p.name,
                    samples: p.samples,
                    clips: p.clips,
                })
                .collect(),
        }
    }
}

fn check_sample_limit(limit: u32) -> IpcResult<usize> {
    if !(crate::settings::MIN_VOICE_SAMPLES_PER_PERSON
        ..=crate::settings::MAX_VOICE_SAMPLES_PER_PERSON)
        .contains(&limit)
    {
        return Err(IpcError::new(
            "invalid",
            "Voice samples per person must be between 3 and 5",
        ));
    }
    Ok(limit as usize)
}

pub fn preview_voice_trim_in(store: &Store, max_samples: u32) -> IpcResult<VoiceTrimDto> {
    let limit = check_sample_limit(max_samples)?;
    Ok(voices::preview_trim(store, limit)?.into())
}

pub fn trim_voice_samples_in(
    store: &Store,
    recordings_root: &Path,
    max_samples: u32,
) -> IpcResult<VoiceTrimDto> {
    let limit = check_sample_limit(max_samples)?;
    Ok(voices::trim_profiles(store, limit, recordings_root)?.into())
}

/// Dry run of "Trim now": which automatic voice samples and clips would be removed, and whose.
#[tauri::command]
pub fn preview_voice_trim(state: State<'_, AppState>, max_samples: u32) -> IpcResult<VoiceTrimDto> {
    state.with_store_ipc(|s| preview_voice_trim_in(s, max_samples))
}

/// Explicit "Trim now": remove the weakest automatic voice samples (and their clips) of every
/// person above `max_samples`. Manually enrolled samples are never removed.
#[tauri::command]
pub fn trim_voice_samples(state: State<'_, AppState>, max_samples: u32) -> IpcResult<VoiceTrimDto> {
    let root = state.recordings_root()?;
    state.with_store_ipc(|s| trim_voice_samples_in(s, &root, max_samples))
}

/// Generate a valid 2-second 16 kHz mono WAV sine tone in memory.
pub fn generate_demo_wav_bytes(hz: f64) -> Vec<u8> {
    let sample_rate = 16_000usize;
    let total_samples = sample_rate * 2;
    let data_len = (total_samples * 2) as u32;
    let mut out = Vec::with_capacity(44 + total_samples * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(sample_rate as u32).to_le_bytes());
    out.extend_from_slice(&((sample_rate * 2) as u32).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    let step = 2.0 * std::f64::consts::PI * hz / (sample_rate as f64);
    for i in 0..total_samples {
        let s = ((step * i as f64).sin() * 8_000.0) as i16;
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn synthetic_embedding(seed_str: &str) -> Vec<f32> {
    let mut hash = 2166136261u32;
    for b in seed_str.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16777619);
    }
    let mut vec = Vec::with_capacity(256);
    let mut norm_sq = 0.0f32;
    let mut state = hash.max(1);
    for _ in 0..256 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let val = ((state as f32) / (u32::MAX as f32)) * 2.0 - 1.0;
        norm_sq += val * val;
        vec.push(val);
    }
    let norm = norm_sq.sqrt().max(1e-6);
    for v in &mut vec {
        *v /= norm;
    }
    vec
}

pub fn list_all_voice_profiles_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    recordings_root: &Path,
) -> IpcResult<Vec<GlobalVoiceProfileDto>> {
    for item in &cycles::list_cycles(repos) {
        let _ = cycles::sync_cycle(repos, store, &item.id);
    }

    let all = store.list_all_participants_with_profiles()?;
    let mut out = Vec::with_capacity(all.len());
    for p in all {
        let updated_unix_ms = store
            .get_participant(&p.id)?
            .map_or(0, |row| row.created_unix_ms);
        let has_sample_clip = p
            .sample_clip_file
            .as_deref()
            .map(str::trim)
            .filter(|rel| !rel.is_empty())
            .is_some_and(|rel| recordings_root.join(rel).is_file());

        out.push(GlobalVoiceProfileDto {
            id: p.id,
            name: p.name,
            cycle_id: p.cycle_id,
            projects: p.projects,
            sample_count: p.sample_count,
            updated_unix_ms,
            has_sample_clip,
            is_owner: p.is_owner,
        });
    }
    Ok(out)
}

pub fn voice_profile_sample_clip_in(
    store: &Store,
    recordings_root: &Path,
    participant_id: &str,
    demo: bool,
) -> IpcResult<Vec<u8>> {
    if let Some(p) = store.get_participant(participant_id)? {
        if let Some(rel) = p
            .sample_clip_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let candidate = recordings_root.join(rel);
            if candidate.is_file() {
                return Ok(std::fs::read(candidate)?);
            }
        }
    }
    if demo {
        return Ok(generate_demo_wav_bytes(440.0));
    }
    Err(IpcError::new(
        "not_found",
        "no sample clip available for this participant",
    ))
}

pub enum EnrollMode<'a> {
    Demo,
    /// The guard proves that the environment was checked before anything was written.
    Worker(
        &'a queue::worker::WorkerConfig,
        &'a queue::environment::EnvGuard,
    ),
}

/// Runs `enroll` with the worker only if its environment can be used as it is, so that a refused
/// enrollment leaves no participant behind.
fn with_worker_mode<T>(
    cfg: &queue::worker::WorkerConfig,
    enroll: impl FnOnce(EnrollMode<'_>) -> IpcResult<T>,
) -> IpcResult<T> {
    let env = queue::worker::require_enrollment_environment(cfg)
        .map_err(|e| IpcError::new("io", e.to_string()))?;
    enroll(EnrollMode::Worker(cfg, &env))
}

pub fn enroll_voice_profile_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    recordings_root: &Path,
    mode: EnrollMode<'_>,
    name: &str,
    cycle_id: Option<&str>,
    audio_path: &str,
) -> IpcResult<GlobalVoiceProfileDto> {
    let name = clean_name(name)?;
    let audio_path_trimmed = audio_path.trim();
    if audio_path_trimmed.is_empty() {
        return Err(IpcError::new("invalid", "audioPath cannot be empty"));
    }
    let cycle_opt = cycle_id.map(str::trim).filter(|s| !s.is_empty());
    let now = queue::now_ms();

    let participant_id = match cycle_opt {
        Some(cid) => {
            let _ = cycles::sync_cycle(repos, store, cid);
            let existing = store
                .participants_for_cycle(cid)?
                .into_iter()
                .find(|p| cycles::same_name(&p.name, &name));
            if let Some(p) = existing {
                p.id
            } else if cycles::locate(repos, cid)?.is_some() {
                cycles::add_cycle_participant(repos, store, cid, &name)?.id
            } else {
                let slug: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() {
                            c.to_ascii_lowercase()
                        } else {
                            '-'
                        }
                    })
                    .collect::<String>()
                    .trim_matches('-')
                    .to_string();
                let slug = if slug.is_empty() {
                    "participant".to_string()
                } else {
                    slug
                };
                let key = store::cycle_participant_key(cid, &slug);
                store.create_participant_in(Some(cid), &key, &name, now)?;
                key
            }
        }
        None => {
            let existing = store
                .list_participants_for(None)?
                .into_iter()
                .find(|p| cycles::same_name(&p.name, &name));
            if let Some(p) = existing {
                p.id
            } else {
                let id = new_id();
                store.create_participant(&id, &name, now)?;
                id
            }
        }
    };

    match mode {
        EnrollMode::Demo => {
            let rel_clip = voices::participant_sample_clip_rel(&participant_id);
            let clip_out_path = recordings_root.join(&rel_clip);
            if let Some(parent) = clip_out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let input = Path::new(audio_path_trimmed);
            if input.is_file() {
                let _ = std::fs::copy(input, &clip_out_path);
            }
            if !clip_out_path.is_file() {
                std::fs::write(&clip_out_path, generate_demo_wav_bytes(440.0))?;
            }
            store.put_sample(
                &participant_id,
                &SampleRow {
                    source_key: "manual_enroll".into(),
                    embedding: synthetic_embedding(&participant_id),
                    speech_ms: 20_000,
                },
                now,
            )?;
            store.set_participant_sample_clip(&participant_id, Some(&rel_clip))?;
        }
        EnrollMode::Worker(cfg, env) => {
            queue::runner::enroll_participant_voice(
                store,
                cfg,
                None,
                &participant_id,
                Path::new(audio_path_trimmed),
                recordings_root,
                env,
                |_| {},
            )
            .map_err(|e| IpcError::new("io", e.to_string()))?;
        }
    }

    let profiles = list_all_voice_profiles_in(repos, store, recordings_root)?;
    profiles
        .into_iter()
        .find(|p| p.id == participant_id)
        .ok_or_else(|| IpcError::new("not_found", "enrolled voice profile not found"))
}

#[tauri::command]
pub fn list_all_voice_profiles(
    state: State<'_, AppState>,
) -> IpcResult<Vec<GlobalVoiceProfileDto>> {
    let repos = state.cycle_repos();
    let root = state.recordings_root()?;
    state.with_store_ipc(|s| list_all_voice_profiles_in(&repos, s, &root))
}

pub fn set_owner_voice_profile_in(store: &Store, participant_id: Option<&str>) -> IpcResult<()> {
    let updated = store.set_owner_participant(participant_id)?;
    if !updated {
        return Err(IpcError::new("not_found", "voice profile not found"));
    }
    Ok(())
}

#[tauri::command]
pub fn set_owner_voice_profile(
    app: AppHandle,
    state: State<'_, AppState>,
    participant_id: Option<String>,
) -> IpcResult<()> {
    let root = state.recordings_root()?;
    let changed = state.with_store_ipc(|s| {
        let before = s.list_participants()?.into_iter().find(|p| p.is_owner);
        set_owner_voice_profile_in(s, participant_id.as_deref())?;
        Ok(before.map(|p| p.id) != participant_id)
    })?;
    if changed {
        let listed = state.with_store_ipc(|s| listed_meetings(s, None))?;
        refresh_meetings(&app, &state, &affected_meetings(listed, &root, true, &[]));
    }
    Ok(())
}

#[tauri::command]
pub fn voice_profile_sample_clip(
    state: State<'_, AppState>,
    participant_id: String,
) -> IpcResult<Vec<u8>> {
    let root = state.recordings_root()?;
    let demo = state.is_demo() || std::env::var_os("BBB_DEMO").is_some();
    state.with_store_ipc(|s| voice_profile_sample_clip_in(s, &root, &participant_id, demo))
}

#[tauri::command]
pub fn enroll_voice_profile(
    state: State<'_, AppState>,
    name: String,
    cycle_id: Option<String>,
    audio_path: String,
) -> IpcResult<GlobalVoiceProfileDto> {
    let repos = state.cycle_repos();
    let root = state.recordings_root()?;
    let cfg = state.processing().worker_config();
    let demo = state.is_demo() || std::env::var_os("BBB_DEMO").is_some();
    let enroll = |mode: EnrollMode<'_>| {
        state.with_store_ipc(|s| {
            enroll_voice_profile_in(
                &repos,
                s,
                &root,
                mode,
                &name,
                cycle_id.as_deref(),
                &audio_path,
            )
        })
    };
    if demo {
        enroll(EnrollMode::Demo)
    } else {
        // Checked before the database is locked and before a participant is created.
        with_worker_mode(&cfg, enroll)
    }
}

pub fn add_profile_to_project_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    recordings_root: &Path,
    participant_id: &str,
    cycle_id: &str,
) -> IpcResult<GlobalVoiceProfileDto> {
    cycles::add_existing_participant_to_cycle(repos, store, cycle_id, participant_id)?;
    list_all_voice_profiles_in(repos, store, recordings_root)?
        .into_iter()
        .find(|p| p.id == participant_id)
        .ok_or_else(|| IpcError::new("not_found", "participant not found"))
}

pub fn remove_profile_from_project_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    recordings_root: &Path,
    participant_id: &str,
    cycle_id: &str,
) -> IpcResult<GlobalVoiceProfileDto> {
    let info = store
        .participants_for_cycle(cycle_id)?
        .into_iter()
        .find(|p| p.id == participant_id)
        .ok_or_else(|| IpcError::new("not_found", "participant not in project"))?;
    cycles::delete_cycle_participant(repos, store, &info)?;
    list_all_voice_profiles_in(repos, store, recordings_root)?
        .into_iter()
        .find(|p| p.id == participant_id)
        .ok_or_else(|| IpcError::new("not_found", "participant not found"))
}

#[cfg(test)]
pub fn merge_participants_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    recordings_root: &Path,
    keep_id: &str,
    drop_id: &str,
) -> IpcResult<GlobalVoiceProfileDto> {
    if keep_id == drop_id {
        return Err(IpcError::new(
            "invalid",
            "cannot merge a participant with itself",
        ));
    }
    let keep_info = cycles::find_participant(store, keep_id)?
        .ok_or_else(|| IpcError::new("not_found", "participant not found"))?;
    let drop_info = cycles::find_participant(store, drop_id)?
        .ok_or_else(|| IpcError::new("not_found", "participant not found"))?;

    for proj in &drop_info.projects {
        if keep_info.projects.iter().any(|p| p == proj) {
            return Err(IpcError::new(
                "invalid",
                format!("cannot merge participants that both belong to project {proj}"),
            ));
        }
    }

    let cycle_updates =
        cycles::prepare_merge_cycle_updates(repos, store, keep_id, &keep_info.name, &drop_info)?;

    let drop_clip = store
        .get_participant(drop_id)?
        .and_then(|p| p.sample_clip_file)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let drop_default_rel = voices::participant_sample_clip_rel(drop_id);

    store
        .merge_participants(keep_id, drop_id)
        .map_err(|e| match e {
            store::StoreError::Invalid(msg) => IpcError::new("invalid", msg),
            other => other.into(),
        })?;

    for (repo, cycle) in cycle_updates {
        repo.save_cycle(&cycle)?;
    }

    let remaining = store.list_all_participants_with_profiles()?;
    let is_referenced = |rel: &str| {
        let norm = rel.replace('\\', "/");
        remaining.iter().any(|p| {
            p.sample_clip_file
                .as_deref()
                .map(str::trim)
                .is_some_and(|other| other.replace('\\', "/") == norm)
        })
    };
    let mut orphaned_clips = Vec::new();
    if let Some(rel) = drop_clip {
        if !is_referenced(&rel) {
            orphaned_clips.push(rel);
        }
    }
    if !orphaned_clips.contains(&drop_default_rel) && !is_referenced(&drop_default_rel) {
        orphaned_clips.push(drop_default_rel);
    }
    if !orphaned_clips.is_empty() {
        voices::remove_files(recordings_root, &orphaned_clips);
    }

    list_all_voice_profiles_in(repos, store, recordings_root)?
        .into_iter()
        .find(|p| p.id == keep_id)
        .ok_or_else(|| IpcError::new("not_found", "participant not found"))
}

#[allow(clippy::too_many_arguments)]
pub fn undo_voice_decision_in_at_limit(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    unlink_cycle_id: Option<&str>,
    threshold: f32,
    max_samples: usize,
    recordings_root: Option<&Path>,
) -> IpcResult<bool> {
    let voices = store.list_meeting_voices(meeting_id)?;
    let Some(voice) = voices.iter().find(|v| v.voice_id == voice_id) else {
        return Ok(false);
    };
    let prev_participant = voice.assigned_participant.clone();
    if let (Some(cid), Some(pid)) = (unlink_cycle_id, prev_participant.as_deref()) {
        if let Some(in_cycle) = store
            .participants_for_cycle(cid)?
            .into_iter()
            .find(|p| p.id == pid)
        {
            cycles::delete_cycle_participant(repos, store, &in_cycle)?;
        }
    }
    Ok(voices::undo_voice_decision_with_limit(
        store,
        meeting_id,
        voice_id,
        None,
        queue::now_ms(),
        threshold,
        max_samples,
        recordings_root,
    )?)
}

#[cfg(test)]
pub fn undo_voice_decision_in_at(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    unlink_cycle_id: Option<&str>,
    threshold: f32,
) -> IpcResult<bool> {
    undo_voice_decision_in_at_limit(
        repos,
        store,
        meeting_id,
        voice_id,
        unlink_cycle_id,
        threshold,
        crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize,
        None,
    )
}

#[cfg(test)]
pub fn undo_voice_decision_in(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    voice_id: &str,
    unlink_cycle_id: Option<&str>,
) -> IpcResult<bool> {
    undo_voice_decision_in_at(
        repos,
        store,
        meeting_id,
        voice_id,
        unlink_cycle_id,
        crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
    )
}

#[tauri::command]
pub fn add_profile_to_project(
    state: State<'_, AppState>,
    participant_id: String,
    cycle_id: String,
) -> IpcResult<GlobalVoiceProfileDto> {
    let repos = state.cycle_repos();
    let root = state.recordings_root()?;
    state
        .with_store_ipc(|s| add_profile_to_project_in(&repos, s, &root, &participant_id, &cycle_id))
}

#[tauri::command]
pub fn remove_profile_from_project(
    state: State<'_, AppState>,
    participant_id: String,
    cycle_id: String,
) -> IpcResult<GlobalVoiceProfileDto> {
    let repos = state.cycle_repos();
    let root = state.recordings_root()?;
    state.with_store_ipc(|s| {
        remove_profile_from_project_in(&repos, s, &root, &participant_id, &cycle_id)
    })
}

#[tauri::command]
pub fn undo_voice_decision(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    voice_id: String,
    unlink_cycle_id: Option<String>,
) -> IpcResult<VoicesData> {
    let repos = state.cycle_repos();
    let settings = state.settings().ok();
    let threshold = settings
        .as_ref()
        .map(|s| s.speaker_recognition_threshold)
        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
    let max_samples = settings
        .as_ref()
        .map(|s| s.voice_samples_per_person as usize)
        .unwrap_or(crate::settings::DEFAULT_VOICE_SAMPLES_PER_PERSON as usize);
    let root = state.recordings_root().ok();
    let (before, ok) = state.with_store_ipc(|s| {
        let before = snapshot_display_names(s, &id);
        let ok = undo_voice_decision_in_at_limit(
            &repos,
            s,
            &id,
            &voice_id,
            unlink_cycle_id.as_deref(),
            threshold,
            max_samples,
            root.as_deref(),
        )?;
        Ok((before, ok))
    })?;
    if !ok {
        return Err(IpcError::new("not_found", "voice not found"));
    }
    finish_voice_change(&app, &state, &id, &before)?;
    voices_data(&state, &id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cycles::tests::Lab;
    use store::VoiceRow;

    fn voice(id: &str) -> VoiceRow {
        VoiceRow {
            voice_id: id.into(),
            track: "discord".into(),
            label: "SPEAKER_00".into(),
            embedding: vec![0.1, 0.2],
            speech_ms: 1000,
            decision: VoiceDecision::Unknown,
            score: None,
            matched_participant: None,
            assigned_participant: None,
            confirmed: false,
            auto_confirmed: false,
            merged_into: None,
        }
    }

    fn with_voice(lab: &Lab, meeting: &str, cycle: Option<&str>) {
        lab.meeting(meeting, cycle);
        lab.store
            .put_meeting_voices(meeting, &[voice("discord:SPEAKER_00")])
            .unwrap();
    }

    #[test]
    fn a_name_from_the_labeling_screen_joins_the_cycle_and_names_the_voice() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        with_voice(&lab, "m1", Some("NOMAD"));
        assert!(name_voice_after_new(
            lab.repos(),
            &lab.store,
            "m1",
            "discord:SPEAKER_00",
            "  Alex Example "
        )
        .unwrap());
        // In cycle.yaml, with a slug id, and in the store.
        let cycle = cycles::get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        assert_eq!(cycle.participants.len(), 1);
        assert_eq!(cycle.participants[0].id, "alex-example");
        assert_eq!(cycle.participants[0].name, "Alex Example");
        let voices = lab.store.list_meeting_voices("m1").unwrap();
        assert_eq!(
            voices[0].assigned_participant.as_deref(),
            Some("NOMAD:alex-example")
        );
        assert!(voices[0].confirmed);
        // The transcript names come from the meeting's cycle participants.
        let names = voices::speaker_names(
            &voices,
            &voices::participants_for_meeting(&lab.store, "m1").unwrap(),
        );
        assert_eq!(names["discord:SPEAKER_00"], "Alex Example");

        // The same name again is the same person, not a second one.
        assert!(name_voice_after_new(
            lab.repos(),
            &lab.store,
            "m1",
            "discord:SPEAKER_00",
            "alex example"
        )
        .unwrap());
        assert_eq!(
            cycles::get_cycle(lab.repos(), "NOMAD")
                .unwrap()
                .cycle
                .participants
                .len(),
            1
        );
        // An unknown voice and a bad name.
        assert!(!name_voice_after_new(lab.repos(), &lab.store, "m1", "nope", "Sam").unwrap());
        assert_eq!(
            name_voice_after_new(lab.repos(), &lab.store, "m1", "discord:SPEAKER_00", "  ")
                .unwrap_err()
                .code,
            "invalid"
        );
    }

    #[test]
    fn a_meeting_without_a_cycle_keeps_using_the_legacy_list() {
        let lab = Lab::new();
        with_voice(&lab, "old", None);
        assert!(
            name_voice_after_new(lab.repos(), &lab.store, "old", "discord:SPEAKER_00", "Ola")
                .unwrap()
        );
        let legacy = lab.store.list_participants_for(None).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].cycle_id, None);
        let voices = lab.store.list_meeting_voices("old").unwrap();
        assert_eq!(
            voices[0].assigned_participant.as_deref(),
            Some(legacy[0].id.as_str())
        );
        // Nothing was written to any cycle.
        assert!(cycles::list_cycles(lab.repos()).is_empty());
    }

    #[test]
    fn the_participant_list_defaults_to_the_meetings_cycle() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("OTHER");
        create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Alex").unwrap();
        create_participant_in(lab.repos(), &lab.store, Some("OTHER"), "Jan").unwrap();
        lab.store.create_participant("p1", "Old", 1).unwrap();
        lab.meeting("m1", Some("NOMAD"));
        lab.meeting("m2", None);

        let names = |cycle: Option<&str>, meeting: Option<&str>| -> Vec<String> {
            participants_for(lab.repos(), &lab.store, cycle, meeting)
                .unwrap()
                .into_iter()
                .map(|p| p.name)
                .collect()
        };
        assert_eq!(names(None, Some("m1")), ["Alex"]);
        assert_eq!(names(Some("OTHER"), Some("m1")), ["Jan"]);
        assert_eq!(names(None, Some("m2")), ["Old"]);
        assert_eq!(names(None, None), ["Old"]);
    }

    #[test]
    fn the_list_picks_up_a_change_made_in_the_file() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let mut dto = cycles::get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants.push(cycles::CycleParticipantDto {
            id: "sam".into(),
            name: "Sam".into(),
            github: None,
            discord: None,
        });
        // Written straight to the repository, as a pull would.
        lab.repo().save_cycle(&dto.into()).unwrap();
        assert!(lab
            .store
            .participants_for_cycle("NOMAD")
            .unwrap()
            .is_empty());
        let list = participants_for(lab.repos(), &lab.store, Some("NOMAD"), None).unwrap();
        assert_eq!(list.len(), 1);
        let dto: ParticipantDto = list[0].clone().into();
        assert_eq!(dto.cycle_participant_id.as_deref(), Some("sam"));
        assert_eq!(dto.cycle_id.as_deref(), Some("NOMAD"));
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["cycleParticipantId"], "sam");
    }

    #[test]
    fn create_rename_and_delete_follow_the_participants_cycle() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let a = create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Alex").unwrap();
        assert_eq!(a.id, "NOMAD:alex");
        assert_eq!(
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "ALEX")
                .unwrap_err()
                .code,
            "duplicate"
        );
        rename_participant_in(lab.repos(), &lab.store, &a.id, "Alexander").unwrap();
        assert_eq!(
            cycles::get_cycle(lab.repos(), "NOMAD")
                .unwrap()
                .cycle
                .participants[0]
                .name,
            "Alexander"
        );
        assert_eq!(
            rename_participant_in(lab.repos(), &lab.store, "NOMAD:ghost", "X")
                .unwrap_err()
                .code,
            "not_found"
        );
        delete_participant_in(lab.repos(), &lab.store, lab.dir.path(), &a.id).unwrap();
        assert!(cycles::get_cycle(lab.repos(), "NOMAD")
            .unwrap()
            .cycle
            .participants
            .is_empty());
        assert!(lab
            .store
            .participants_for_cycle("NOMAD")
            .unwrap()
            .is_empty());

        // The legacy list works as before.
        let old = create_participant_in(lab.repos(), &lab.store, None, "Ola").unwrap();
        assert_eq!(old.cycle_id, None);
        assert_eq!(
            create_participant_in(lab.repos(), &lab.store, None, "Ola")
                .unwrap_err()
                .code,
            "duplicate"
        );
        rename_participant_in(lab.repos(), &lab.store, &old.id, "Ola K").unwrap();
        delete_participant_in(lab.repos(), &lab.store, lab.dir.path(), &old.id).unwrap();
        assert!(lab.store.list_participants_for(None).unwrap().is_empty());
    }

    #[test]
    fn list_all_and_enroll_voice_profile_work_across_projects() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("ATLAS");
        let rec_root = test_tmp::TestDir::new("voice-enroll");
        let sample_wav = rec_root.path().join("sample.wav");
        crate::project_commands::write_demo_wav(&sample_wav, 330.0, 2).unwrap();

        let enrolled = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Kasia",
            Some("NOMAD"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        assert_eq!(enrolled.name, "Kasia");
        assert_eq!(enrolled.cycle_id.as_deref(), Some("NOMAD"));
        assert_eq!(enrolled.sample_count, 1);
        assert!(enrolled.has_sample_clip);
        assert_eq!(enrolled.projects, vec!["NOMAD".to_string()]);

        // Link the same person to ATLAS cycle too so `projects` spans both without creating a duplicate.
        add_profile_to_project_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            &enrolled.id,
            "ATLAS",
        )
        .unwrap();

        let all = list_all_voice_profiles_in(lab.repos(), &lab.store, rec_root.path()).unwrap();
        let kasia_matches: Vec<_> = all.iter().filter(|p| p.name == "Kasia").collect();
        assert_eq!(kasia_matches.len(), 1);
        assert_eq!(
            kasia_matches[0].projects,
            vec!["ATLAS".to_string(), "NOMAD".to_string()]
        );

        let clip_bytes =
            voice_profile_sample_clip_in(&lab.store, rec_root.path(), &enrolled.id, false).unwrap();
        assert!(clip_bytes.starts_with(b"RIFF"));
        assert!(clip_bytes.len() > 44);
    }

    #[test]
    fn reset_and_delete_remove_wav_and_return_not_found_when_not_demo() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = test_tmp::TestDir::new("voice-reset-del");
        let sample_wav = rec_root.path().join("sample.wav");
        crate::project_commands::write_demo_wav(&sample_wav, 330.0, 2).unwrap();

        let p1 = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Ewa",
            Some("NOMAD"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        let p1_clip = voices::participant_sample_clip_path(rec_root.path(), &p1.id);
        assert!(p1_clip.is_file());

        // Reset removes the WAV on disk and clears sample_clip_file.
        reset_profile_in(&lab.store, rec_root.path(), &p1.id).unwrap();
        assert!(!p1_clip.exists());

        let all = list_all_voice_profiles_in(lab.repos(), &lab.store, rec_root.path()).unwrap();
        let p1_after = all.iter().find(|p| p.id == p1.id).unwrap();
        assert!(!p1_after.has_sample_clip);
        assert_eq!(p1_after.sample_count, 0);

        let err =
            voice_profile_sample_clip_in(&lab.store, rec_root.path(), &p1.id, false).unwrap_err();
        assert_eq!(err.code, "not_found");

        // Demo mode falls back to synthetic 440 Hz tone.
        let demo_bytes =
            voice_profile_sample_clip_in(&lab.store, rec_root.path(), &p1.id, true).unwrap();
        assert!(demo_bytes.starts_with(b"RIFF"));

        // Even if an orphaned WAV sits at the legacy path, reset profile reports false & not_found.
        std::fs::create_dir_all(p1_clip.parent().unwrap()).unwrap();
        std::fs::write(&p1_clip, b"RIFForphan").unwrap();
        let all_orphan =
            list_all_voice_profiles_in(lab.repos(), &lab.store, rec_root.path()).unwrap();
        assert!(
            !all_orphan
                .iter()
                .find(|p| p.id == p1.id)
                .unwrap()
                .has_sample_clip
        );
        assert_eq!(
            voice_profile_sample_clip_in(&lab.store, rec_root.path(), &p1.id, false)
                .unwrap_err()
                .code,
            "not_found"
        );

        // Delete participant also removes its WAV file on disk.
        let p2 = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Jan",
            Some("NOMAD"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        let p2_clip = voices::participant_sample_clip_path(rec_root.path(), &p2.id);
        assert!(p2_clip.is_file());
        delete_participant_in(lab.repos(), &lab.store, rec_root.path(), &p2.id).unwrap();
        assert!(!p2_clip.exists());
        assert_eq!(
            voice_profile_sample_clip_in(&lab.store, rec_root.path(), &p2.id, false)
                .unwrap_err()
                .code,
            "not_found"
        );
    }

    #[test]
    fn reset_keeps_shared_clip_until_last_owner_is_reset_and_delete_all_sweeps_dir() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = test_tmp::TestDir::new("voice-shared-sweep");
        let sample_wav = rec_root.path().join("sample.wav");
        crate::project_commands::write_demo_wav(&sample_wav, 330.0, 2).unwrap();

        let global_p = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Marek",
            None,
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        let shared_rel = voices::participant_sample_clip_rel(&global_p.id);
        let shared_path = rec_root.path().join(&shared_rel);
        assert!(shared_path.is_file());

        let cycle_p =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Marek").unwrap();
        lab.store
            .set_participant_sample_clip(&cycle_p.id, Some(&shared_rel))
            .unwrap();

        // Resetting the cycle participant must NOT delete the global participant's WAV file.
        reset_profile_in(&lab.store, rec_root.path(), &cycle_p.id).unwrap();
        assert!(shared_path.is_file());
        assert_eq!(
            voice_profile_sample_clip_in(&lab.store, rec_root.path(), &cycle_p.id, false)
                .unwrap_err()
                .code,
            "not_found"
        );
        assert!(
            voice_profile_sample_clip_in(&lab.store, rec_root.path(), &global_p.id, false).is_ok()
        );

        // Resetting the remaining owner deletes the WAV file.
        reset_profile_in(&lab.store, rec_root.path(), &global_p.id).unwrap();
        assert!(!shared_path.exists());

        // delete_voice_data_in sweeps all orphaned files in .voice-samples even with NULL DB columns.
        let samples_dir = rec_root.path().join(voices::VOICE_SAMPLES_DIR);
        std::fs::create_dir_all(&samples_dir).unwrap();
        let orphan = samples_dir.join("stale-orphan.wav");
        std::fs::write(&orphan, b"RIFFstale").unwrap();
        delete_voice_data_in(&lab.store, rec_root.path()).unwrap();
        assert!(!orphan.exists());
    }

    #[test]
    fn merge_and_project_link_commands_keep_samples_on_unlink() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("ATLAS");
        let rec_root = test_tmp::TestDir::new("voice-merge-unlink");
        let sample_wav = rec_root.path().join("sample.wav");
        crate::project_commands::write_demo_wav(&sample_wav, 330.0, 2).unwrap();

        let p1 = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Jan",
            Some("NOMAD"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        let p2 = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Jan",
            Some("ATLAS"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        assert_ne!(p1.id, p2.id);

        let merged =
            merge_participants_in(lab.repos(), &lab.store, rec_root.path(), &p1.id, &p2.id)
                .unwrap();
        assert_eq!(
            merged.projects,
            vec!["ATLAS".to_string(), "NOMAD".to_string()]
        );

        let after_unlink = remove_profile_from_project_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            &p1.id,
            "ATLAS",
        )
        .unwrap();
        assert_eq!(after_unlink.projects, vec!["NOMAD".to_string()]);
        // Both manual enrollments survive the merge (they were once collapsed into one).
        assert_eq!(after_unlink.sample_count, 2);
    }

    #[test]
    fn undo_voice_decision_unlinks_cycle_yaml_and_prevents_sync_duplicate() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("ATLAS");
        let nomad_kasia =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Kasia").unwrap();
        lab.store
            .put_sample(
                &nomad_kasia.id,
                &SampleRow {
                    source_key: "m0/sys:0".into(),
                    embedding: vec![1.0, 0.0],
                    speech_ms: 15_000,
                },
                1,
            )
            .unwrap();

        // Meeting in ATLAS (brand-new project with 0 participants).
        lab.meeting("m-atlas", Some("ATLAS"));
        let mut v = voice("discord:SPEAKER_00");
        v.speech_ms = 12_000;
        v.decision = VoiceDecision::Suggested;
        v.score = Some(0.82);
        v.matched_participant = Some(nomad_kasia.id.clone());
        lab.store.put_meeting_voices("m-atlas", &[v]).unwrap();

        // VoicesData carries cycle_id even when ATLAS has 0 participants yet.
        let before = voices_data_in(lab.repos(), &lab.store, "m-atlas").unwrap();
        assert_eq!(before.cycle_id.as_deref(), Some("ATLAS"));
        assert!(before.participants.is_empty());
        assert_eq!(
            before.voices[0].suggested_from_projects,
            vec!["NOMAD".to_string()]
        );

        // Accepting links Kasia into ATLAS (both cycle.yaml and project_people).
        assert!(assign_voice_in(
            lab.repos(),
            &lab.store,
            "m-atlas",
            "discord:SPEAKER_00",
            Some(&nomad_kasia.id)
        )
        .unwrap());
        assert_eq!(
            cycles::get_cycle(lab.repos(), "ATLAS")
                .unwrap()
                .cycle
                .participants
                .len(),
            1
        );
        assert_eq!(lab.store.samples_of(&nomad_kasia.id).unwrap().len(), 2);

        // Undoing removes Kasia from BOTH ATLAS/cycle.yaml and project_people, and removes sample.
        assert!(undo_voice_decision_in(
            lab.repos(),
            &lab.store,
            "m-atlas",
            "discord:SPEAKER_00",
            Some("ATLAS")
        )
        .unwrap());
        assert!(cycles::get_cycle(lab.repos(), "ATLAS")
            .unwrap()
            .cycle
            .participants
            .is_empty());

        // Subsequent voices_data_in runs sync_cycle: ATLAS must stay empty (no recreated duplicate).
        let after = voices_data_in(lab.repos(), &lab.store, "m-atlas").unwrap();
        assert!(after.participants.is_empty());
        assert!(!after.voices[0].confirmed);
        assert_eq!(after.voices[0].assigned_participant_id, None);
        assert_eq!(lab.store.samples_of(&nomad_kasia.id).unwrap().len(), 1);
    }

    #[test]
    fn merge_updates_drop_cycle_yaml_and_deletes_orphaned_clip() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("ATLAS");
        let rec_root = test_tmp::TestDir::new("voice-merge-yaml-clip");
        let sample_wav = rec_root.path().join("sample.wav");
        crate::project_commands::write_demo_wav(&sample_wav, 330.0, 2).unwrap();

        let keep = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Alex Smith",
            Some("NOMAD"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        let drop_p = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Alex",
            Some("ATLAS"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        let keep_clip = voices::participant_sample_clip_path(rec_root.path(), &keep.id);
        let drop_clip = voices::participant_sample_clip_path(rec_root.path(), &drop_p.id);
        assert!(keep_clip.is_file());
        assert!(drop_clip.is_file());

        // Merge ATLAS "Alex" into NOMAD "Alex Smith":
        // - ATLAS/cycle.yaml is updated to "Alex Smith" so sync_cycle does not revert keep's name.
        // - Orphaned drop clip is deleted from disk while keep clip stays.
        let merged = merge_participants_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            &keep.id,
            &drop_p.id,
        )
        .unwrap();
        assert_eq!(merged.name, "Alex Smith");
        assert_eq!(
            merged.projects,
            vec!["ATLAS".to_string(), "NOMAD".to_string()]
        );
        assert!(keep_clip.is_file());
        assert!(!drop_clip.exists());
        assert_eq!(
            cycles::get_cycle(lab.repos(), "ATLAS")
                .unwrap()
                .cycle
                .participants[0]
                .name,
            "Alex Smith"
        );

        // Explicit sync_cycle keeps the merged name intact.
        cycles::sync_cycle(lab.repos(), &lab.store, "ATLAS").unwrap();
        assert_eq!(
            lab.store.get_participant(&keep.id).unwrap().unwrap().name,
            "Alex Smith"
        );

        // When keep has no clip and drop has one, drop's clip is transferred and NOT deleted.
        let bare = create_participant_in(lab.repos(), &lab.store, None, "Ewa").unwrap();
        let with_clip = enroll_voice_profile_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            EnrollMode::Demo,
            "Ewa Two",
            Some("ATLAS"),
            &sample_wav.to_string_lossy(),
        )
        .unwrap();
        let transferred_clip = voices::participant_sample_clip_path(rec_root.path(), &with_clip.id);
        assert!(transferred_clip.is_file());
        let merged_bare = merge_participants_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            &bare.id,
            &with_clip.id,
        )
        .unwrap();
        assert!(merged_bare.has_sample_clip);
        assert!(transferred_clip.is_file());
    }

    #[test]
    fn rename_multi_project_pinned_global_and_duplicate_checks() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("ATLAS");
        let rec_root = test_tmp::TestDir::new("voice-rename-multi");

        // Global profile pinned to 1 project can be renamed without "invalid".
        let g = create_participant_in(lab.repos(), &lab.store, None, "Ola").unwrap();
        add_profile_to_project_in(lab.repos(), &lab.store, rec_root.path(), &g.id, "NOMAD")
            .unwrap();
        rename_participant_in(lab.repos(), &lab.store, &g.id, "Ola Nowak").unwrap();
        assert_eq!(
            cycles::get_cycle(lab.repos(), "NOMAD")
                .unwrap()
                .cycle
                .participants[0]
                .name,
            "Ola Nowak"
        );

        // Pin to a second project ATLAS, then rename: BOTH cycle.yaml files update and survive sync.
        add_profile_to_project_in(lab.repos(), &lab.store, rec_root.path(), &g.id, "ATLAS")
            .unwrap();
        rename_participant_in(lab.repos(), &lab.store, &g.id, "Aleksandra Nowak").unwrap();
        assert_eq!(
            cycles::get_cycle(lab.repos(), "NOMAD")
                .unwrap()
                .cycle
                .participants[0]
                .name,
            "Aleksandra Nowak"
        );
        assert_eq!(
            cycles::get_cycle(lab.repos(), "ATLAS")
                .unwrap()
                .cycle
                .participants[0]
                .name,
            "Aleksandra Nowak"
        );
        let listed = list_all_voice_profiles_in(lab.repos(), &lab.store, rec_root.path()).unwrap();
        assert_eq!(
            listed.iter().find(|p| p.id == g.id).unwrap().name,
            "Aleksandra Nowak"
        );

        // Duplicate name in one of the projects rejects the rename and leaves all files unchanged.
        create_participant_in(lab.repos(), &lab.store, Some("ATLAS"), "Jan").unwrap();
        assert_eq!(
            rename_participant_in(lab.repos(), &lab.store, &g.id, "jan")
                .unwrap_err()
                .code,
            "duplicate"
        );
        assert_eq!(
            cycles::get_cycle(lab.repos(), "NOMAD")
                .unwrap()
                .cycle
                .participants[0]
                .name,
            "Aleksandra Nowak"
        );

        // Duplicate name check works for unlinked global profiles too.
        let g1 = create_participant_in(lab.repos(), &lab.store, None, "Marek").unwrap();
        let g2 = create_participant_in(lab.repos(), &lab.store, None, "Piotr").unwrap();
        assert_eq!(
            rename_participant_in(lab.repos(), &lab.store, &g2.id, "marek")
                .unwrap_err()
                .code,
            "duplicate"
        );
        assert_eq!(
            lab.store.get_participant(&g1.id).unwrap().unwrap().name,
            "Marek"
        );
    }

    #[test]
    fn add_existing_participant_to_cycle_duplicate_name_returns_domain_error() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("ATLAS");
        let rec_root = test_tmp::TestDir::new("voice-dup-add");

        create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Ola").unwrap();
        let atlas_ola =
            create_participant_in(lab.repos(), &lab.store, Some("ATLAS"), "Ola").unwrap();
        let err = add_profile_to_project_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            &atlas_ola.id,
            "NOMAD",
        )
        .unwrap_err();
        assert_eq!(err.code, "duplicate");
    }

    #[test]
    fn tier2_auto_match_shows_name_links_on_confirm_and_tier1_suggestion_has_no_from_projects() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("ATLAS");
        let nomad_jan =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Jan").unwrap();
        let global_ewa =
            create_participant_in(lab.repos(), &lab.store, None, "Ewa Global").unwrap();
        let atlas_kasia =
            create_participant_in(lab.repos(), &lab.store, Some("ATLAS"), "Kasia").unwrap();

        lab.meeting("m1", Some("NOMAD"));
        let mut auto_global = voice("discord:SPEAKER_00");
        auto_global.decision = VoiceDecision::Auto;
        auto_global.score = Some(0.95);
        auto_global.matched_participant = Some(global_ewa.id.clone());
        auto_global.assigned_participant = Some(global_ewa.id.clone());

        let mut tier1_suggest = voice("discord:SPEAKER_01");
        tier1_suggest.decision = VoiceDecision::Suggested;
        tier1_suggest.score = Some(0.62);
        tier1_suggest.matched_participant = Some(nomad_jan.id.clone());

        let mut tier3_suggest = voice("discord:SPEAKER_02");
        tier3_suggest.decision = VoiceDecision::Suggested;
        tier3_suggest.score = Some(0.75);
        tier3_suggest.matched_participant = Some(atlas_kasia.id.clone());

        lab.store
            .put_meeting_voices("m1", &[auto_global, tier1_suggest, tier3_suggest])
            .unwrap();

        let data = voices_data_in(lab.repos(), &lab.store, "m1").unwrap();
        let v0 = data
            .voices
            .iter()
            .find(|v| v.voice_id == "discord:SPEAKER_00")
            .unwrap();
        assert_eq!(v0.assigned_participant_name.as_deref(), Some("Ewa Global"));
        let v1 = data
            .voices
            .iter()
            .find(|v| v.voice_id == "discord:SPEAKER_01")
            .unwrap();
        assert!(v1.suggested_from_projects.is_empty());
        let v2 = data
            .voices
            .iter()
            .find(|v| v.voice_id == "discord:SPEAKER_02")
            .unwrap();
        assert_eq!(v2.suggested_from_projects, vec!["ATLAS".to_string()]);

        // Confirm all automatic matches links the Tier 2 global profile into NOMAD.
        assert_eq!(
            confirm_matches_in(lab.repos(), &lab.store, "m1").unwrap(),
            1
        );
        let after = voices_data_in(lab.repos(), &lab.store, "m1").unwrap();
        assert!(after.participants.iter().any(|p| p.id == global_ewa.id));
        assert!(cycles::get_cycle(lab.repos(), "NOMAD")
            .unwrap()
            .cycle
            .participants
            .iter()
            .any(|p| p.name == "Ewa Global"));
    }

    #[test]
    fn remove_profile_from_project_handles_legacy_null_cycle_participant_id() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = test_tmp::TestDir::new("voice-legacy-unlink");

        // Legacy row: participant id does not carry "NOMAD:" prefix -> cycle_participant_id is NULL.
        lab.store
            .create_participant_in(Some("NOMAD"), "legacy-p1", "Legacy Person", 1)
            .unwrap();
        let in_nomad = lab.store.participants_for_cycle("NOMAD").unwrap();
        assert_eq!(in_nomad.len(), 1);
        assert_eq!(in_nomad[0].cycle_participant_id, None);

        let after = remove_profile_from_project_in(
            lab.repos(),
            &lab.store,
            rec_root.path(),
            "legacy-p1",
            "NOMAD",
        )
        .unwrap();
        assert!(after.projects.is_empty());
        assert!(lab
            .store
            .participants_for_cycle("NOMAD")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn rename_participant_and_voice_reassign_sync_meeting_draft_names() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = test_tmp::TestDir::new("voice-rename-sync");
        let m_dir = rec_root.path().join("m1");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();

        lab.store
            .create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Meeting 2026-11-13 14:00".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let p_ola = create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Ola").unwrap();
        let p_jan = create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Jan").unwrap();
        lab.store
            .put_meeting_voices("m1", &[voice("discord:SPEAKER_00")])
            .unwrap();

        std::fs::write(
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
        std::fs::write(
            m_dir.join("work").join("draft.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "cycle": "NOMAD",
                "date": "2026-11-13",
                "language": "en",
                "mode": "fixed",
                "template": null,
                "meeting_type": null,
                "sections": [],
                "summary": "Speaker 1 presented the roadmap.",
                "short_title": "Speaker 1 roadmap",
                "items": [],
                "warnings": []
            })
            .to_string(),
        )
        .unwrap();

        // 1) Assign Speaker 1 -> Ola and sync.
        let before1 = snapshot_display_names(&lab.store, "m1");
        assign_voice_in(
            lab.repos(),
            &lab.store,
            "m1",
            "discord:SPEAKER_00",
            Some(&p_ola.id),
        )
        .unwrap();
        let snap1 = voices::collect_speaker_sync_snapshot(&lab.store, "m1", rec_root.path())
            .unwrap()
            .unwrap();
        let before1_names = voices::voice_display_names(
            &before1.voices,
            &before1.participants,
            Some(&snap1.meeting_dir),
        );
        let after1 = voices::voice_display_names(
            &snap1.voices,
            &snap1.participants,
            Some(&snap1.meeting_dir),
        );
        let extra1 = voices::diff_voice_display_names(&before1_names, &after1);
        voices::apply_speaker_sync_files(&snap1, &extra1).unwrap();
        let d1 = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d1.short_title.as_deref(), Some("Ola roadmap"));
        assert_eq!(d1.summary, "Ola presented the roadmap.");

        // 2) Reassign voice from Ola -> Jan: diff carries ("Ola", "Jan"), updating title & summary.
        let before2 = snapshot_display_names(&lab.store, "m1");
        assign_voice_in(
            lab.repos(),
            &lab.store,
            "m1",
            "discord:SPEAKER_00",
            Some(&p_jan.id),
        )
        .unwrap();
        let snap2 = voices::collect_speaker_sync_snapshot(&lab.store, "m1", rec_root.path())
            .unwrap()
            .unwrap();
        let before2_names = voices::voice_display_names(
            &before2.voices,
            &before2.participants,
            Some(&snap2.meeting_dir),
        );
        let after2 = voices::voice_display_names(
            &snap2.voices,
            &snap2.participants,
            Some(&snap2.meeting_dir),
        );
        let extra2 = voices::diff_voice_display_names(&before2_names, &after2);
        assert_eq!(extra2, vec![("Ola".to_string(), "Jan".to_string())]);
        voices::apply_speaker_sync_files(&snap2, &extra2).unwrap();
        let d2 = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d2.short_title.as_deref(), Some("Jan roadmap"));
        assert_eq!(d2.summary, "Jan presented the roadmap.");

        // 3) Rename participant Jan -> Janusz and run the rename sync path outside store lock.
        rename_participant_in(lab.repos(), &lab.store, &p_jan.id, "Janusz").unwrap();
        let snaps =
            collect_participant_sync_snapshots(&lab.store, &p_jan.id, rec_root.path()).unwrap();
        assert_eq!(snaps.len(), 1);
        voices::apply_speaker_sync_files(&snaps[0], &[("Jan".into(), "Janusz".into())]).unwrap();
        let d3 = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d3.short_title.as_deref(), Some("Janusz roadmap"));
        assert_eq!(d3.summary, "Janusz presented the roadmap.");

        // 4) Unassign (skip / undo): reverts "Janusz" back to transcript label "Speaker 1"
        // (never raw diarization label "SPEAKER_00").
        let before4 = snapshot_display_names(&lab.store, "m1");
        assign_voice_in(lab.repos(), &lab.store, "m1", "discord:SPEAKER_00", None).unwrap();
        let snap4 = voices::collect_speaker_sync_snapshot(&lab.store, "m1", rec_root.path())
            .unwrap()
            .unwrap();
        let before4_names = voices::voice_display_names(
            &before4.voices,
            &before4.participants,
            Some(&snap4.meeting_dir),
        );
        let after4 = voices::voice_display_names(
            &snap4.voices,
            &snap4.participants,
            Some(&snap4.meeting_dir),
        );
        let extra4 = voices::diff_voice_display_names(&before4_names, &after4);
        assert_eq!(
            extra4,
            vec![("Janusz".to_string(), "Speaker 1".to_string())]
        );
        voices::apply_speaker_sync_files(&snap4, &extra4).unwrap();
        let d4 = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d4.short_title.as_deref(), Some("Speaker 1 roadmap"));
        assert_eq!(d4.summary, "Speaker 1 presented the roadmap.");
    }

    #[test]
    fn raising_threshold_from_075_to_090_marks_auto_confirmed_voice_unconfirmed_until_confirmed() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.meeting("m1", Some("NOMAD"));
        let p = create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Alex").unwrap();
        let mut v = voice("mic:SPEAKER_00");
        v.decision = VoiceDecision::Auto;
        v.score = Some(0.80);
        v.matched_participant = Some(p.id.clone());
        v.assigned_participant = Some(p.id.clone());
        v.confirmed = true;
        v.auto_confirmed = true;
        lab.store.put_meeting_voices("m1", &[v]).unwrap();

        let at_75 = voices_data_in_at(lab.repos(), &lab.store, "m1", 0.75, None).unwrap();
        assert!(at_75.all_confirmed);
        assert!(at_75.voices[0].confirmed);

        // Raising threshold to 0.90 makes the 0.80 auto-confirmed match unconfirmed.
        let at_90 = voices_data_in_at(lab.repos(), &lab.store, "m1", 0.90, None).unwrap();
        assert!(!at_90.all_confirmed);
        assert!(!at_90.voices[0].confirmed);

        // Manual confirmation via confirm_matches_in_at makes it confirmed even at 0.90.
        let n = confirm_matches_in_at(lab.repos(), &lab.store, "m1", 0.90).unwrap();
        assert_eq!(n, 1);
        let after = voices_data_in_at(lab.repos(), &lab.store, "m1", 0.90, None).unwrap();
        assert!(after.all_confirmed);
        assert!(after.voices[0].confirmed);
    }

    #[test]
    fn affected_meetings_are_those_with_the_named_voice_or_the_owners_speech() {
        let store = Store::open_in_memory().unwrap();
        let root = test_tmp::TestDir::new("affected-meetings");
        // (id, start, the microphone segment is excluded)
        for (id, started, excluded) in [
            ("m-mic", 2, false),
            ("m-named", 1, true),
            ("m-excluded", 3, true),
        ] {
            store
                .create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: started,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            let work = root.path().join(id).join("work");
            std::fs::create_dir_all(&work).unwrap();
            let mut draft: serde_json::Value = serde_json::from_str(include_str!(
                "../../../worker/tests/fixtures/meeting.valid.json"
            ))
            .unwrap();
            draft["meeting_id"] = id.into();
            std::fs::write(work.join("draft.json"), draft.to_string()).unwrap();
            std::fs::write(
                work.join("transcript.json"),
                serde_json::json!({
                    "version": 1,
                    "meeting_id": id,
                    "language": "en",
                    "speakers": [{ "id": "user", "label": "You", "kind": "user" }],
                    "segments": [{ "id": 0, "track": "mic", "speaker": "user", "start_ms": 0, "end_ms": 900, "text": "Hi", "words": [] }]
                })
                .to_string(),
            )
            .unwrap();
            if excluded {
                std::fs::write(
                    work.join("edits.json"),
                    r#"{"segments":{"0":{"excluded":true}}}"#,
                )
                .unwrap();
            }
        }
        store.create_participant("p-ola", "Ola", 1).unwrap();
        let mut named = voice("sys:SPEAKER_00");
        named.assigned_participant = Some("p-ola".into());
        store.put_meeting_voices("m-named", &[named]).unwrap();

        let listed = || listed_meetings(&store, Some("p-ola")).unwrap();
        assert_eq!(
            affected_meetings(listed(), root.path(), false, &[]),
            ["m-named"]
        );
        // The owner also speaks through the microphone, which has no voice. Oldest first.
        assert_eq!(
            affected_meetings(listed(), root.path(), true, &[]),
            ["m-named", "m-mic"]
        );
        let everyone = listed_meetings(&store, None).unwrap();
        assert_eq!(
            affected_meetings(everyone, root.path(), true, &[]),
            ["m-mic"]
        );
        // A report of the participant's project may list them with no voice at all.
        let everyone = listed_meetings(&store, None).unwrap();
        assert_eq!(
            affected_meetings(everyone, root.path(), false, &["TEAM".to_string()]),
            ["m-named", "m-mic", "m-excluded"]
        );
        assert_eq!(meetings_with_voices(&store).unwrap(), ["m-named"]);
    }

    #[test]
    fn a_profile_of_no_project_refreshes_the_meetings_with_its_task() {
        let store = Store::open_in_memory().unwrap();
        let root = test_tmp::TestDir::new("affected-assignee");
        store
            .create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "m1".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let work = root.path().join("m1").join("work");
        std::fs::create_dir_all(&work).unwrap();
        let mut draft: serde_json::Value = serde_json::from_str(include_str!(
            "../../../worker/tests/fixtures/meeting.valid.json"
        ))
        .unwrap();
        draft["meeting_id"] = "m1".into();
        draft["items"][0]["assignee"] = "p-guest".into();
        std::fs::write(work.join("draft.json"), draft.to_string()).unwrap();
        store.create_participant("p-guest", "Elena", 1).unwrap();
        store.create_participant("p-other", "Ola", 2).unwrap();

        let affected = |id: &str| {
            let projects = projects_of(&store, id).unwrap();
            assert!(projects.is_empty());
            let listed = listed_meetings(&store, Some(id)).unwrap();
            affected_meetings(listed, root.path(), false, &projects)
        };
        assert_eq!(affected("p-guest"), ["m1"]);
        assert!(affected("p-other").is_empty());
    }

    /// `after_change` needs a running application, so its source says which export it runs:
    /// the refresh, which writes no stub and keeps a newer report.
    #[test]
    fn a_voice_change_refreshes_the_export() {
        let source = include_str!("speaker_commands.rs");
        let body = source.split("\nfn after_change(").nth(1).unwrap();
        let body = body.split("\nfn new_id(").next().unwrap();
        assert!(body.contains("local_export::refresh_export("));
        assert!(!body.contains("auto_export_if_enabled"));
    }

    #[test]
    fn set_owner_voice_profile_marks_at_most_one_profile() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let p1 = create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Radek").unwrap();
        let p2 = create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Patryk").unwrap();

        set_owner_voice_profile_in(&lab.store, Some(&p1.id)).unwrap();
        let list = list_all_voice_profiles_in(lab.repos(), &lab.store, lab.dir.path()).unwrap();
        assert!(list.iter().find(|p| p.id == p1.id).unwrap().is_owner);
        assert!(!list.iter().find(|p| p.id == p2.id).unwrap().is_owner);

        set_owner_voice_profile_in(&lab.store, Some(&p2.id)).unwrap();
        let list = list_all_voice_profiles_in(lab.repos(), &lab.store, lab.dir.path()).unwrap();
        assert!(!list.iter().find(|p| p.id == p1.id).unwrap().is_owner);
        assert!(list.iter().find(|p| p.id == p2.id).unwrap().is_owner);

        set_owner_voice_profile_in(&lab.store, None).unwrap();
        let list = list_all_voice_profiles_in(lab.repos(), &lab.store, lab.dir.path()).unwrap();
        assert!(list.iter().all(|p| !p.is_owner));

        let err = set_owner_voice_profile_in(&lab.store, Some("does-not-exist")).unwrap_err();
        assert_eq!(err.code, "not_found");
    }

    #[test]
    fn create_participant_splits_compound_names_into_separate_participants() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let first =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Aleks i Paulina")
                .unwrap();
        assert_eq!(first.name, "Aleks");
        let names: Vec<String> = lab
            .store
            .participants_for_cycle("NOMAD")
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, vec!["Aleks", "Paulina"]);

        // Calling again when both already exist returns duplicate.
        let err = create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Aleks i Paulina")
            .unwrap_err();
        assert_eq!(err.code, "duplicate");
    }

    #[test]
    fn confirmed_voice_map_skips_suggestions_and_participants_outside_the_cycle() {
        let slugs = HashMap::from([("p-aleks".to_string(), "aleks".to_string())]);
        let mut confirmed = voice("t:A");
        confirmed.assigned_participant = Some("p-aleks".into());
        confirmed.confirmed = true;
        let mut suggested = voice("t:B");
        suggested.decision = VoiceDecision::Suggested;
        suggested.assigned_participant = Some("p-aleks".into());
        let mut outside = voice("t:C");
        outside.assigned_participant = Some("p-not-in-cycle".into());
        outside.confirmed = true;
        let map = confirmed_voice_map(&[confirmed, suggested, outside], &slugs);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("t:A").map(String::as_str), Some("aleks"));
    }

    #[test]
    fn only_generic_speaker_labels_are_replaced_across_the_text() {
        assert!(is_generic_speaker_label("Speaker 2"));
        assert!(is_generic_speaker_label("Mówca 12"));
        assert!(!is_generic_speaker_label("Aleks"));
        assert!(!is_generic_speaker_label("Speaker X"));
    }

    #[test]
    fn naming_unprofiled_speaker_updates_title_draft_and_resolves_tasks() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = tempfile::tempdir().unwrap();
        let m_dir = rec_root.path().join("m1");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();

        let p_radek =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Radek").unwrap();
        lab.store
            .create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Meeting 2026-11-13 14:25".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        lab.store
            .set_report_settings(
                "m1",
                &store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let mut v1 = voice("discord:SPEAKER_00");
        v1.label = "SPEAKER_00".into();
        v1.decision = VoiceDecision::Auto;
        v1.assigned_participant = Some(p_radek.id.clone());
        v1.confirmed = true;

        let mut v4 = voice("discord:SPEAKER_03");
        v4.label = "SPEAKER_03".into();
        v4.decision = VoiceDecision::Unknown;
        lab.store.put_meeting_voices("m1", &[v1, v4]).unwrap();

        std::fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "language": "pl",
                "speakers": [
                    { "id": "discord:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "discord" },
                    { "id": "discord:SPEAKER_03", "label": "Speaker 4", "kind": "voice", "track": "discord" }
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
            "language": "pl",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Radek i Mówca 4 omówili harmonogram wdrożenia.",
            "short_title": "Radek i Speaker 4 harmonogram",
            "items": [{
                "id": "i001",
                "type": "task",
                "text": "Przygotować harmonogram",
                "assignee": null,
                "due": null,
                "certainty": { "assignee": "unknown", "due": "unknown" },
                "section": null,
                "relates_to": null,
                "source": {
                    "track": "discord",
                    "speaker": "discord:SPEAKER_03",
                    "t_start_ms": 1000,
                    "t_end_ms": 4000,
                    "quote": "Ja przygotuję harmonogram.",
                    "verified": true,
                    "match": 0.99
                },
                "edited": false
            }],
            "warnings": [{
                "code": "assignee_unknown",
                "message": "First-person task with unrecognized speaker - confirm who owns: Przygotować harmonogram",
                "t_start_ms": 1000,
                "t_end_ms": 4000
            }]
        })
        .to_string();
        std::fs::write(m_dir.join("work").join("draft.json"), &draft_json).unwrap();
        std::fs::write(
            m_dir.join("work").join(queue::draft::BASE_HASH_FILE),
            queue::draft::sha256_hex(draft_json.as_bytes()),
        )
        .unwrap();

        // Name Speaker 4 as a new person "Aleks" (no prior voice profile).
        let before = snapshot_display_names(&lab.store, "m1");
        assert!(
            name_voice_after_new(lab.repos(), &lab.store, "m1", "discord:SPEAKER_03", "Aleks")
                .unwrap()
        );
        let bundle = collect_meeting_sync_bundle(&lab.store, "m1", rec_root.path()).unwrap();
        let before_names = voices::voice_display_names(
            &before.voices,
            &before.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let after_names = voices::voice_display_names(
            &bundle.snap.voices,
            &bundle.snap.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let extra = voices::diff_voice_display_names(&before_names, &after_names);
        let (changed, new_title) = apply_meeting_speaker_sync(&bundle, &extra).unwrap();
        assert!(changed);
        assert_eq!(new_title.as_deref(), Some("Radek i Aleks harmonogram"));

        let draft_files = queue::draft::DraftFiles::new(&m_dir);
        let updated = draft_files.load().unwrap();
        assert_eq!(
            updated.summary,
            "Radek i Aleks omówili harmonogram wdrożenia."
        );
        assert_eq!(
            updated.short_title.as_deref(),
            Some("Radek i Aleks harmonogram")
        );
        assert_eq!(updated.items[0].assignee.as_deref(), Some("aleks"));
        assert_eq!(
            updated.items[0].certainty.assignee,
            cycle_store::CertaintyLevel::Stated
        );
        assert!(updated.warnings.is_empty());
        // Unedited draft remains unedited (base hash updated).
        assert!(!draft_files.has_user_edits().unwrap());
    }

    #[test]
    fn published_draft_gets_speaker_names_persisted_after_sending_has_finished() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = tempfile::tempdir().unwrap();
        let m_dir = rec_root.path().join("m1");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();

        lab.meeting("m1", Some("NOMAD"));
        let mut v = voice("discord:SPEAKER_00");
        v.label = "SPEAKER_00".into();
        lab.store.put_meeting_voices("m1", &[v]).unwrap();

        // Mark meeting as approved/locked via a completed publish op.
        let (op, _) = lab
            .store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: "m1".into(),
                    target: store::OutboxTarget::Github,
                    kind: store::OutboxKind::CommitMeeting,
                    op_key: "m1:git".into(),
                    payload: "{}".into(),
                    after_op_key: None,
                },
                1,
            )
            .unwrap();
        lab.store.claim_next_op(2, &[]).unwrap();
        lab.store
            .complete_op(op.id, r#"{"pushed":true}"#, 3)
            .unwrap();
        assert!(publishers::flow::is_locked(&lab.store, "m1").unwrap());

        std::fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "language": "en",
                "speakers": [
                    { "id": "discord:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "discord" }
                ],
                "segments": []
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            m_dir.join("work").join("draft.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "cycle": "NOMAD",
                "date": "2026-11-13",
                "language": "en",
                "mode": "fixed",
                "template": null,
                "meeting_type": null,
                "sections": [],
                "summary": "Speaker 1 presented the plan.",
                "short_title": "Speaker 1 plan",
                "items": [],
                "warnings": []
            })
            .to_string(),
        )
        .unwrap();

        let before = snapshot_display_names(&lab.store, "m1");
        assert!(
            name_voice_after_new(lab.repos(), &lab.store, "m1", "discord:SPEAKER_00", "Aleks")
                .unwrap()
        );
        let bundle = collect_meeting_sync_bundle(&lab.store, "m1", rec_root.path()).unwrap();
        assert!(!bundle.locked, "nothing is sending: the names persist");
        let before_names = voices::voice_display_names(
            &before.voices,
            &before.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let after_names = voices::voice_display_names(
            &bundle.snap.voices,
            &bundle.snap.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let extra = voices::diff_voice_display_names(&before_names, &after_names);
        let (changed, new_title) = apply_meeting_speaker_sync(&bundle, &extra).unwrap();
        assert!(changed);
        let _ = new_title;

        let updated = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(updated.summary, "Aleks presented the plan.");
    }

    #[test]
    fn voice_trim_commands_reject_limits_outside_3_to_5() {
        let store = Store::open_in_memory().unwrap();
        let root = std::env::temp_dir();
        for bad in [0u32, 2, 6, 20] {
            assert!(preview_voice_trim_in(&store, bad).is_err());
            assert!(trim_voice_samples_in(&store, &root, bad).is_err());
        }
        assert_eq!(
            preview_voice_trim_in(&store, 5).unwrap(),
            VoiceTrimDto::default()
        );
    }

    #[test]
    fn naming_unknown_speakers_without_profile_or_cycle_removes_all_speaker_labels_everywhere() {
        let store = Store::open_in_memory().unwrap();
        let rec_root = tempfile::tempdir().unwrap();
        let m_dir = rec_root.path().join("m_new");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();

        store
            .create_meeting(&store::Meeting {
                id: "m_new".into(),
                title: "Speaker_01 and Speaker_04 sync".into(),
                started_unix_ms: 1_763_043_900_000,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m_new".into(),
            })
            .unwrap();
        let mut v1 = voice("system:SPEAKER_01");
        v1.label = "SPEAKER_01".into();
        let mut v4 = voice("system:SPEAKER_04");
        v4.label = "SPEAKER_04".into();
        store.put_meeting_voices("m_new", &[v1, v4]).unwrap();

        std::fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m_new",
                "language": "en",
                "speakers": [
                    { "id": "system:SPEAKER_01", "label": "Speaker 1", "kind": "voice", "track": "system" },
                    { "id": "system:SPEAKER_04", "label": "Speaker 2", "kind": "voice", "track": "system" }
                ],
                "segments": [
                    { "id": 1, "start_ms": 0, "end_ms": 3000, "track": "system", "speaker": "system:SPEAKER_01", "text": "I will send the deck.", "words": [] },
                    { "id": 2, "start_ms": 3000, "end_ms": 6000, "track": "system", "speaker": "system:SPEAKER_04", "text": "Agreed.", "words": [] }
                ]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            m_dir.join("work").join("draft.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m_new",
                "cycle": "general",
                "date": "2026-11-13",
                "language": "en",
                "mode": "fixed",
                "template": null,
                "meeting_type": null,
                "sections": [],
                "summary": "Speaker_01 and Speaker_04 reviewed the launch plan.",
                "short_title": "Speaker_01 and Speaker_04 launch plan",
                "items": [
                    {
                        "id": "i1",
                        "type": "decision",
                        "text": "Speaker_04 approved the rollout schedule.",
                        "assignee": null,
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
                        "text": "Speaker_01 to send the deck",
                        "assignee": null,
                        "assignee_name": "Speaker_01",
                        "due": null,
                        "certainty": { "assignee": "unknown", "due": "unknown" },
                        "section": null,
                        "relates_to": null,
                        "source": {
                            "track": "system",
                            "speaker": "system:SPEAKER_01",
                            "t_start_ms": 0,
                            "t_end_ms": 3000,
                            "quote": "I will send the deck.",
                            "verified": true,
                            "match": 1.0
                        },
                        "edited": false
                    },
                    {
                        "id": "i3",
                        "type": "task",
                        "text": "Follow up with Speaker_04",
                        "assignee": null,
                        "due": null,
                        "certainty": { "assignee": "unknown", "due": "unknown" },
                        "section": null,
                        "relates_to": null,
                        "source": {
                            "track": "system",
                            "speaker": "system:SPEAKER_04",
                            "t_start_ms": 3000,
                            "t_end_ms": 6000,
                            "quote": "I will follow up.",
                            "verified": true,
                            "match": 1.0
                        },
                        "edited": false
                    }
                ],
                "warnings": []
            })
            .to_string(),
        )
        .unwrap();

        let repos: Vec<CycleRepoSetting> = Vec::new();
        let before = snapshot_display_names(&store, "m_new");
        assert!(
            name_voice_after_new(&repos, &store, "m_new", "system:SPEAKER_01", "Marek Nowak")
                .unwrap()
        );
        assert!(name_voice_after_new(
            &repos,
            &store,
            "m_new",
            "system:SPEAKER_04",
            "Ewa Zielinska"
        )
        .unwrap());

        let bundle = collect_meeting_sync_bundle(&store, "m_new", rec_root.path()).unwrap();
        let before_names = voices::voice_display_names(
            &before.voices,
            &before.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let after_names = voices::voice_display_names(
            &bundle.snap.voices,
            &bundle.snap.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let extra = voices::diff_voice_display_names(&before_names, &after_names);
        let (changed, new_title) = apply_meeting_speaker_sync(&bundle, &extra).unwrap();
        assert!(changed);
        let new_title = new_title.expect("auto-generated title should update");
        assert_eq!(new_title, "Marek Nowak and Ewa Zielinska sync");
        store.rename_meeting_auto("m_new", &new_title).unwrap();

        let draft = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(
            draft.short_title.as_deref(),
            Some("Marek Nowak and Ewa Zielinska launch plan")
        );
        assert_eq!(
            draft.summary,
            "Marek Nowak and Ewa Zielinska reviewed the launch plan."
        );
        assert_eq!(
            draft.items[0].text,
            "Ewa Zielinska approved the rollout schedule."
        );
        assert_eq!(draft.items[1].text, "Marek Nowak to send the deck");
        assert!(draft.items[1].assignee.is_some());
        assert_eq!(draft.items[1].assignee_name, None);
        assert_eq!(draft.items[2].text, "Follow up with Ewa Zielinska");
        assert!(draft.items[2].assignee.is_some());

        // Rendered draft view, chat/clipboard variant, and local export report all use real names.
        let view = crate::draft_commands::load_view_with_store(&repos, &store, &m_dir).unwrap();
        let chat = crate::draft_commands::render_variant_with_store(&repos, &store, &m_dir, "chat")
            .unwrap();
        let (_, _, exported_md) =
            crate::local_export::render_report_markdown(&repos, &store, "m_new", &m_dir).unwrap();

        for (label, text) in [
            ("draft report", view.report_markdown.as_str()),
            ("chat/clipboard", chat.as_str()),
            ("exported report", exported_md.as_str()),
        ] {
            assert!(
                !text.contains("Speaker_") && !text.contains("SPEAKER_"),
                "{label} still contains Speaker_ placeholder:\n{text}"
            );
            assert!(
                text.contains("Marek Nowak") && text.contains("Ewa Zielinska"),
                "{label} missing real names:\n{text}"
            );
        }
    }

    #[test]
    fn voices_data_backfills_empty_clip_text_from_transcript() {
        let store = Store::open_in_memory().unwrap();
        let rec_root = tempfile::tempdir().unwrap();
        let m_dir = rec_root.path().join("m_clip");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();

        store
            .create_meeting(&store::Meeting {
                id: "m_clip".into(),
                title: "Clip test".into(),
                started_unix_ms: 1_763_043_900_000,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m_clip".into(),
            })
            .unwrap();
        let mut v = voice("system:SPEAKER_00");
        v.track = "system".into();
        v.label = "SPEAKER_00".into();
        store.put_meeting_voices("m_clip", &[v]).unwrap();
        store
            .replace_clips(
                "m_clip",
                "system:SPEAKER_00",
                &[store::ClipRow {
                    voice_id: "system:SPEAKER_00".into(),
                    idx: 0,
                    file: "m_clip/clips/system_SPEAKER_00-0.wav".into(),
                    start_ms: 5_000,
                    end_ms: 8_000,
                    text: String::new(),
                }],
                100,
            )
            .unwrap();

        std::fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m_clip",
                "language": "en",
                "speakers": [
                    { "id": "system:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "system" }
                ],
                "segments": [
                    { "id": 1, "start_ms": 1_000, "end_ms": 4_000, "track": "system", "speaker": "system:SPEAKER_00", "text": "Nearest spoken snippet.", "words": [] }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let data = voices_data_in_at(&[], &store, "m_clip", 0.75, Some(rec_root.path())).unwrap();
        assert_eq!(data.voices.len(), 1);
        assert_eq!(data.voices[0].clips.len(), 1);
        assert_eq!(data.voices[0].clips[0].text, "Nearest spoken snippet.");
    }

    #[test]
    fn parse_generic_speaker_label_handles_unicode_without_panicking() {
        assert_eq!(
            parse_generic_speaker_label("Speaker 1"),
            Some((None, ' ', "1"))
        );
        assert_eq!(
            parse_generic_speaker_label("SPEAKER_01"),
            Some((None, '_', "01"))
        );
        assert_eq!(
            parse_generic_speaker_label("Mówca 2"),
            Some((None, ' ', "2"))
        );
        assert_eq!(
            parse_generic_speaker_label("MÓWCA 12"),
            Some((None, ' ', "12"))
        );
        assert_eq!(
            parse_generic_speaker_label("Mowca-03"),
            Some((None, '-', "03"))
        );
        // Case-changing multi-byte Unicode (Turkish İ, German ẞ, Kelvin K) must never panic.
        assert_eq!(parse_generic_speaker_label("Mówca İİİİİ"), None);
        assert_eq!(parse_generic_speaker_label("Speaker ẞ1"), None);
        assert_eq!(parse_generic_speaker_label("İ_1"), None);
        assert_eq!(parse_generic_speaker_label("K 1"), None);
        assert_eq!(parse_generic_speaker_label("İİİİİ 1"), None);
        assert_eq!(parse_generic_speaker_label("Speaker "), None);
        assert_eq!(parse_generic_speaker_label("Alice 1"), None);
    }

    #[test]
    fn push_localized_speaker_replacements_covers_polish_and_skips_lowercase_english_space() {
        let mut reps = Vec::new();
        push_localized_speaker_replacements(&mut reps, "Speaker 1", "Ola");
        let keys: Vec<&str> = reps.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"Speaker 1"));
        assert!(keys.contains(&"SPEAKER 1"));
        assert!(keys.contains(&"Mówca 1"));
        assert!(keys.contains(&"MÓWCA 1"));
        assert!(keys.contains(&"Mowca 1"));
        assert!(keys.contains(&"MOWCA 1"));
        assert!(
            !keys.contains(&"speaker 1"),
            "lowercase 'speaker 1' is too risky in English prose"
        );

        let mut under = Vec::new();
        push_localized_speaker_replacements(&mut under, "SPEAKER_01", "Ola");
        let ukeys: Vec<&str> = under.iter().map(|(k, _)| k.as_str()).collect();
        assert!(ukeys.contains(&"MÓWCA_01"));
        assert!(ukeys.contains(&"Mówca-01"));
        assert!(ukeys.contains(&"MÓWCA 01"));
        assert!(ukeys.contains(&"Speaker 01"));
    }

    #[test]
    fn speaker_sync_avoids_prefix_collision_preserves_edited_and_is_idempotent() {
        let store = Store::open_in_memory().unwrap();
        let rec_root = tempfile::tempdir().unwrap();
        let m_dir = rec_root.path().join("m_edge");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();

        store
            .create_meeting(&store::Meeting {
                id: "m_edge".into(),
                title: "Custom Hand Title".into(),
                started_unix_ms: 1_763_043_900_000,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m_edge".into(),
            })
            .unwrap();
        let mut v1 = voice("system:SPEAKER_00");
        v1.track = "system".into();
        v1.label = "SPEAKER_00".into();
        store.put_meeting_voices("m_edge", &[v1]).unwrap();

        std::fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m_edge",
                "language": "en",
                "speakers": [
                    { "id": "system:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "system" }
                ],
                "segments": [
                    { "id": 1, "start_ms": 0, "end_ms": 5000, "track": "system", "speaker": "system:SPEAKER_00", "text": "Hello", "words": [] }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let draft_json = serde_json::json!({
            "version": 1,
            "meeting_id": "m_edge",
            "meeting_type": null,
            "template": null,
            "cycle": "general",
            "date": "2026-11-16",
            "language": "en",
            "mode": "fixed",
            "short_title": "Custom Hand Title",
            "short_title_edited": true,
            "summary": "Speaker 1 and Speaker 10 checked loudspeaker 1.",
            "sections": [],
            "items": [
                {
                    "id": "i001",
                    "type": "task",
                    "text": "Speaker 1 helps Speaker 10",
                    "assignee": null,
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": null,
                    "relates_to": null,
                    "source": null,
                    "edited": false
                },
                {
                    "id": "i002",
                    "type": "task",
                    "text": "Speaker 1 manually edited task",
                    "assignee": null,
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": null,
                    "relates_to": null,
                    "source": null,
                    "edited": true
                }
            ],
            "status_proposals": [],
            "warnings": []
        });
        std::fs::write(
            m_dir.join("work").join("draft.json"),
            serde_json::to_string_pretty(&draft_json).unwrap(),
        )
        .unwrap();

        let before = snapshot_display_names(&store, "m_edge");
        assert!(name_voice_after_new_at(
            &[],
            &store,
            "m_edge",
            "system:SPEAKER_00",
            "Ola",
            0.75,
            5,
            Some(rec_root.path()),
        )
        .unwrap());

        let bundle = collect_meeting_sync_bundle(&store, "m_edge", rec_root.path()).unwrap();
        let before_names = voices::voice_display_names(
            &before.voices,
            &before.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let after_names = voices::voice_display_names(
            &bundle.snap.voices,
            &bundle.snap.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let extra = voices::diff_voice_display_names(&before_names, &after_names);
        let (changed1, title1) = apply_meeting_speaker_sync(&bundle, &extra).unwrap();
        assert!(changed1);
        assert_eq!(title1, None, "hand-edited meeting title must not change");

        let d1 = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(d1.summary, "Ola and Speaker 10 checked loudspeaker 1.");
        assert_eq!(d1.items[0].text, "Ola helps Speaker 10");
        assert_eq!(d1.items[1].text, "Speaker 1 manually edited task");
        assert_eq!(d1.short_title.as_deref(), Some("Custom Hand Title"));

        // Idempotency: running sync a second time produces no further changes.
        let (changed2, title2) = apply_meeting_speaker_sync(&bundle, &extra).unwrap();
        assert!(!changed2);
        assert_eq!(title2, None);
    }

    #[test]
    fn speaker_replacements_keep_zero_padding_and_separate_localized_variants() {
        // 1-based localized "Speaker 1" must NOT emit 0-based "Speaker_1"/"SPEAKER_1"
        // which would collide with diarization SPEAKER_01.
        let mut localized = Vec::new();
        push_localized_speaker_replacements(&mut localized, "Speaker 1", "Ola");
        let keys: Vec<&str> = localized.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"Speaker 1"));
        assert!(keys.contains(&"Mówca 1"));
        assert!(keys.contains(&"Participant 1"));
        assert!(!keys.contains(&"Speaker_1"));
        assert!(!keys.contains(&"SPEAKER_1"));

        // 0-based diarization IDs for indices 0, 1, 11 keep zero-padding.
        for (raw, expected_padded) in [
            ("SPEAKER_0", "Speaker_00"),
            ("SPEAKER_00", "Speaker_00"),
            ("SPEAKER_01", "Speaker_01"),
            ("SPEAKER_11", "Speaker_11"),
        ] {
            let mut reps = Vec::new();
            push_localized_speaker_replacements(&mut reps, raw, "Alex");
            let rkeys: Vec<&str> = reps.iter().map(|(k, _)| k.as_str()).collect();
            assert!(
                rkeys.contains(&expected_padded),
                "expected {expected_padded} for {raw}, got {rkeys:?}"
            );
        }

        // Track-prefixed diarization IDs do not collapse into bare Speaker_00 when colliding.
        let mut colliding = Vec::new();
        push_localized_speaker_replacements_with_collision(
            &mut colliding,
            "mic:SPEAKER_00",
            "Alice",
            true,
        );
        let ckeys: Vec<&str> = colliding.iter().map(|(k, _)| k.as_str()).collect();
        assert!(ckeys.contains(&"mic:SPEAKER_00"));
        assert!(ckeys.contains(&"mic:Speaker_00"));
        assert!(!ckeys.contains(&"Speaker_00"));
        assert!(!ckeys.contains(&"SPEAKER_00"));
    }

    #[test]
    fn merged_tracks_and_unpadded_variants_propagate_names_to_transcript_draft_tasks_and_export() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = tempfile::tempdir().unwrap();
        let m_dir = rec_root.path().join("m_w7");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();

        lab.store
            .create_meeting(&store::Meeting {
                id: "m_w7".into(),
                title: "Speaker_01 and Speaker 4 sync".into(),
                started_unix_ms: 1_763_043_900_000,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m_w7".into(),
            })
            .unwrap();
        // Deliberately omit meeting_report_settings so collect_meeting_sync_bundle falls back to
        // draft.cycle ("NOMAD").
        let mut v1_a = voice("trackA:SPEAKER_01");
        v1_a.track = "trackA".into();
        v1_a.label = "SPEAKER_01".into();
        let mut v1_b = voice("trackB:SPEAKER_01");
        v1_b.track = "trackB".into();
        v1_b.label = "SPEAKER_01".into();
        v1_b.merged_into = Some("trackA:SPEAKER_01".into());
        let mut v2 = voice("trackA:SPEAKER_02");
        v2.track = "trackA".into();
        v2.label = "SPEAKER_02".into();
        let mut v3 = voice("trackA:SPEAKER_03");
        v3.track = "trackA".into();
        v3.label = "SPEAKER_03".into();
        lab.store
            .put_meeting_voices("m_w7", &[v1_a, v1_b, v2, v3])
            .unwrap();

        std::fs::write(
            m_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m_w7",
                "language": "en",
                "speakers": [
                    { "id": "trackA:SPEAKER_01", "label": "Speaker 1", "kind": "voice", "track": "trackA" },
                    { "id": "trackA:SPEAKER_02", "label": "Speaker 2", "kind": "voice", "track": "trackA" },
                    { "id": "trackA:SPEAKER_03", "label": "Speaker 4", "kind": "voice", "track": "trackA" }
                ],
                "segments": [
                    { "id": 1, "start_ms": 0, "end_ms": 3000, "track": "trackA", "speaker": "trackA:SPEAKER_01", "text": "I will deploy.", "words": [] },
                    { "id": 2, "start_ms": 3000, "end_ms": 6000, "track": "trackA", "speaker": "trackA:SPEAKER_03", "text": "I will update the docs.", "words": [] },
                    { "id": 3, "start_ms": 6000, "end_ms": 9000, "track": "trackA", "speaker": "trackA:SPEAKER_02", "text": "I will test.", "words": [] }
                ]
            })
            .to_string(),
        )
        .unwrap();

        std::fs::write(
            m_dir.join("work").join("draft.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m_w7",
                "cycle": "NOMAD",
                "date": "2026-11-13",
                "language": "en",
                "mode": "fixed",
                "template": null,
                "meeting_type": null,
                "sections": [],
                "summary": "Speaker_01 (also Speaker_1) and Speaker 4 reviewed the plan with Speaker_02.",
                "short_title": "Speaker_01 and Speaker 4 review",
                "items": [
                    {
                        "id": "i1",
                        "type": "task",
                        "text": "Speaker_01 will deploy the release",
                        "assignee": null,
                        "assignee_name": "Speaker_01",
                        "due": null,
                        "certainty": { "assignee": "unknown", "due": "unknown" },
                        "section": null,
                        "relates_to": null,
                        "source": {
                            "track": "trackA",
                            "speaker": "trackA:SPEAKER_01",
                            "t_start_ms": 0,
                            "t_end_ms": 3000,
                            "quote": "I will deploy.",
                            "verified": true,
                            "match": 1.0
                        },
                        "edited": false
                    },
                    {
                        "id": "i2",
                        "type": "task",
                        "text": "Speaker 4 updates the documentation",
                        "assignee": null,
                        "assignee_name": "Speaker 4",
                        "due": null,
                        "certainty": { "assignee": "unknown", "due": "unknown" },
                        "section": null,
                        "relates_to": null,
                        "source": {
                            "track": "trackA",
                            "speaker": "trackA:SPEAKER_03",
                            "t_start_ms": 3000,
                            "t_end_ms": 6000,
                            "quote": "I will update the docs.",
                            "verified": true,
                            "match": 1.0
                        },
                        "edited": false
                    },
                    {
                        "id": "i3",
                        "type": "task",
                        "text": "Speaker_02 runs smoke tests",
                        "assignee": null,
                        "assignee_name": "Speaker_02",
                        "due": null,
                        "certainty": { "assignee": "unknown", "due": "unknown" },
                        "section": null,
                        "relates_to": null,
                        "source": {
                            "track": "trackA",
                            "speaker": "trackA:SPEAKER_02",
                            "t_start_ms": 6000,
                            "t_end_ms": 9000,
                            "quote": "I will test.",
                            "verified": true,
                            "match": 1.0
                        },
                        "edited": false
                    }
                ],
                "warnings": []
            })
            .to_string(),
        )
        .unwrap();

        let p_alice =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Alice Example").unwrap();
        let p_bob =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Bob Example").unwrap();
        let before = snapshot_display_names(&lab.store, "m_w7");
        assert!(assign_voice_in(
            lab.repos(),
            &lab.store,
            "m_w7",
            "trackA:SPEAKER_01",
            Some(&p_alice.id)
        )
        .unwrap());
        assert!(assign_voice_in(
            lab.repos(),
            &lab.store,
            "m_w7",
            "trackA:SPEAKER_03",
            Some(&p_bob.id)
        )
        .unwrap());

        let bundle = collect_meeting_sync_bundle(&lab.store, "m_w7", rec_root.path()).unwrap();
        let before_names = voices::voice_display_names(
            &before.voices,
            &before.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let after_names = voices::voice_display_names(
            &bundle.snap.voices,
            &bundle.snap.participants,
            Some(&bundle.snap.meeting_dir),
        );
        let extra = voices::diff_voice_display_names(&before_names, &after_names);
        let (changed, new_title) = apply_meeting_speaker_sync(&bundle, &extra).unwrap();
        assert!(changed);
        assert_eq!(
            new_title.as_deref(),
            Some("Alice Example and Bob Example sync")
        );

        let draft = queue::draft::DraftFiles::new(&m_dir).load().unwrap();
        assert_eq!(
            draft.summary,
            "Alice Example (also Alice Example) and Bob Example reviewed the plan with Speaker_02."
        );
        assert_eq!(
            draft.short_title.as_deref(),
            Some("Alice Example and Bob Example review")
        );
        // Named placeholders resolved to cycle participant slugs.
        assert_eq!(draft.items[0].assignee.as_deref(), Some("alice-example"));
        assert_eq!(draft.items[0].assignee_name, None);
        assert_eq!(draft.items[0].text, "Alice Example will deploy the release");
        assert_eq!(draft.items[1].assignee.as_deref(), Some("bob-example"));
        assert_eq!(draft.items[1].assignee_name, None);
        assert_eq!(draft.items[1].text, "Bob Example updates the documentation");
        // Unnamed speaker keeps its Speaker_02 placeholder label.
        assert_eq!(draft.items[2].assignee, None);
        assert_eq!(draft.items[2].assignee_name.as_deref(), Some("Speaker_02"));

        // Transcript display, draft view, and exported transcript/report all use real names.
        let mut t_view = queue::transcript::TranscriptFiles::new(&m_dir)
            .view()
            .unwrap();
        let t_voices = lab.store.list_meeting_voices("m_w7").unwrap();
        let t_people = lab.store.list_participants().unwrap();
        let t_names = voices::speaker_names(&t_voices, &t_people);
        voices::apply_names(&mut t_view, &t_voices, &t_names);
        assert_eq!(t_view.speakers[0].label, "Alice Example");
        assert_eq!(t_view.speakers[2].label, "Bob Example");

        let d_view =
            crate::draft_commands::load_view_with_store(lab.repos(), &lab.store, &m_dir).unwrap();
        assert_eq!(
            d_view.draft.items[0].source.as_ref().unwrap().speaker,
            "Alice Example"
        );
        assert_eq!(
            d_view.draft.items[1].source.as_ref().unwrap().speaker,
            "Bob Example"
        );
        assert!(d_view.report_markdown.contains("Alice Example"));
        assert!(d_view.report_markdown.contains("Bob Example"));
        assert!(!d_view.report_markdown.contains("Speaker_01"));
        assert!(!d_view.report_markdown.contains("Speaker 4"));
        assert!(d_view.report_markdown.contains("Speaker_02"));

        let transcript_export =
            crate::local_export::render_transcript_download_markdown(&lab.store, "m_w7", &m_dir)
                .unwrap();
        assert!(transcript_export.contains("Alice Example: I will deploy."));
        assert!(transcript_export.contains("Bob Example: I will update the docs."));
    }

    #[test]
    fn locked_draft_shows_speaker_names_in_view_and_report_without_rewriting_the_file() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let rec_root = tempfile::tempdir().unwrap();
        let m_dir = rec_root.path().join("m_lock");
        std::fs::create_dir_all(m_dir.join("work")).unwrap();
        lab.store
            .create_meeting(&store::Meeting {
                id: "m_lock".into(),
                title: "Weekly".into(),
                started_unix_ms: 1_763_043_900_000,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m_lock".into(),
            })
            .unwrap();
        let mut v1 = voice("trackA:SPEAKER_01");
        v1.track = "trackA".into();
        v1.label = "SPEAKER_01".into();
        lab.store.put_meeting_voices("m_lock", &[v1]).unwrap();
        let draft_json = serde_json::json!({
            "version": 1,
            "meeting_id": "m_lock",
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "en",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Speaker_01 reviewed the plan.",
            "short_title": "Weekly review",
            "items": [{
                "id": "i1",
                "type": "task",
                "text": "Speaker_01 will deploy the release",
                "assignee": null,
                "assignee_name": "Speaker_01",
                "due": null,
                "certainty": { "assignee": "unknown", "due": "unknown" },
                "section": null,
                "relates_to": null,
                "source": null,
                "edited": false
            }],
            "warnings": []
        })
        .to_string();
        std::fs::write(m_dir.join("work").join("draft.json"), &draft_json).unwrap();

        // The meeting is published first, the speaker is named afterwards.
        lab.store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: "m_lock".into(),
                    target: store::OutboxTarget::Discord,
                    kind: store::OutboxKind::PostDiscord,
                    op_key: "discord".into(),
                    payload: "{}".into(),
                    after_op_key: None,
                },
                1,
            )
            .unwrap();
        lab.store.claim_next_op(10, &[]).unwrap().unwrap();
        let p_alice =
            create_participant_in(lab.repos(), &lab.store, Some("NOMAD"), "Alice Example").unwrap();
        assert!(assign_voice_in(
            lab.repos(),
            &lab.store,
            "m_lock",
            "trackA:SPEAKER_01",
            Some(&p_alice.id)
        )
        .unwrap());

        let bundle = collect_meeting_sync_bundle(&lab.store, "m_lock", rec_root.path()).unwrap();
        assert!(bundle.locked);
        assert!(!apply_meeting_speaker_sync(&bundle, &[]).unwrap().0);
        assert_eq!(
            std::fs::read_to_string(m_dir.join("work").join("draft.json")).unwrap(),
            draft_json,
            "the published draft is not rewritten"
        );

        let view =
            crate::draft_commands::load_view_with_store(lab.repos(), &lab.store, &m_dir).unwrap();
        assert_eq!(view.draft.summary, "Alice Example reviewed the plan.");
        assert!(view.report_markdown.contains("Alice Example"));
        assert!(!view.report_markdown.contains("Speaker_01"));
        let (_, _, report) =
            crate::local_export::render_report_markdown(lab.repos(), &lab.store, "m_lock", &m_dir)
                .unwrap();
        assert!(report.contains("Alice Example"));
        assert!(!report.contains("Speaker_01"));
    }

    #[test]
    fn a_refused_enrollment_does_not_reach_the_database() {
        let cfg = queue::worker::WorkerConfig {
            uv: "uv-that-does-not-exist".into(),
            worker_dir: "worker".into(),
            env_dir: "no-environment-here".into(),
            uv_cache_dir: None,
            uv_python_dir: None,
            managed_python: false,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: None,
            step_timeout: std::time::Duration::from_secs(1),
            llm_api_key: None,
        };
        let refused: IpcResult<()> = with_worker_mode(&cfg, |_| panic!("must not enroll"));
        assert!(refused.unwrap_err().message.contains("Update environment"));
    }
}
