//! The draft report of a meeting: the view the draft editor shows and the operations on it.
//!
//! Every operation changes `work/draft.json` and answers with the whole new view, so the UI
//! never merges anything. The functions work on a meeting folder, the registered repositories
//! and a `&Store`; the commands at the end are thin wrappers that also emit `draft-changed`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use cycle_store::{
    Certainty, Cycle, Decision, Draft, Item, ItemType, Language, Participant, ProposedStatus,
    RenderOptions, ReportMode, Section, Source, StatusProposal, Template, Variant, Warning,
    WarningCode,
};
use queue::draft::{self as ops, DraftError, DraftFiles, ItemPatch, NewItem};
use queue::transcript::{TranscriptFiles, TranscriptView};
use serde::{Deserialize, Deserializer, Serialize};
use store::{ParticipantInfo, Store};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::cycles::{self, Located, ReportChoice};
use crate::ipc::{IpcError, IpcResult};
use crate::processing_commands::meeting_dir;
use crate::settings::CycleRepoSetting;
use crate::state::AppState;

pub const EVENT_DRAFT: &str = "draft-changed";

// ----- payloads ----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionDto {
    /// Empty for a new section: the application makes an id from the title.
    #[serde(default)]
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
}

impl From<&Section> for SectionDto {
    fn from(s: &Section) -> Self {
        Self {
            id: s.id.clone(),
            title: s.title.clone(),
            description: s.description.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceDto {
    pub track: String,
    pub speaker: String,
    pub t_start_ms: u64,
    pub t_end_ms: u64,
    pub quote: String,
    pub verified: bool,
    #[serde(rename = "match")]
    pub match_score: f64,
}

impl From<&Source> for SourceDto {
    fn from(s: &Source) -> Self {
        Self {
            track: s.track.clone(),
            speaker: s.speaker.clone(),
            t_start_ms: s.t_start_ms,
            t_end_ms: s.t_end_ms,
            quote: s.quote.clone(),
            verified: s.verified,
            match_score: s.match_score,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDto {
    pub id: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    pub text: String,
    pub details: Option<String>,
    pub assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    #[serde(default)]
    pub assign_everyone: bool,
    pub assignee_name: Option<String>,
    pub due: Option<String>,
    pub certainty: Certainty,
    pub section: Option<String>,
    pub relates_to: Option<String>,
    pub source: Option<SourceDto>,
    pub edited: bool,
}

impl From<&Item> for ItemDto {
    fn from(i: &Item) -> Self {
        Self {
            id: i.id.clone(),
            item_type: i.item_type,
            text: i.text.clone(),
            details: i.details.clone(),
            assignee: i.assignee.clone(),
            assignees: i
                .effective_assignees()
                .into_iter()
                .map(String::from)
                .collect(),
            assign_everyone: i.assign_everyone,
            assignee_name: i.assignee_name.clone(),
            due: i.due.clone(),
            certainty: i.certainty,
            section: i.section.clone(),
            relates_to: i.relates_to.clone(),
            source: i.source.as_ref().map(Into::into),
            edited: i.edited,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WarningDto {
    pub code: WarningCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t_start_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub t_end_ms: Option<i64>,
}

impl From<&Warning> for WarningDto {
    fn from(w: &Warning) -> Self {
        Self {
            code: w.code,
            message: w.message.clone(),
            t_start_ms: w.t_start_ms,
            t_end_ms: w.t_end_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusProposalDto {
    pub id: String,
    pub target: String,
    pub status: ProposedStatus,
    pub reason: String,
    pub comment: Option<String>,
    pub source: Option<SourceDto>,
    pub decision: Decision,
    pub edited: bool,
    pub confidence: Option<u8>,
    pub auto_approved: bool,
}

impl From<&StatusProposal> for StatusProposalDto {
    fn from(p: &StatusProposal) -> Self {
        Self {
            id: p.id.clone(),
            target: p.target.clone(),
            status: p.status,
            reason: p.reason.clone(),
            comment: p.comment.clone(),
            source: p.source.as_ref().map(Into::into),
            decision: p.decision,
            edited: p.edited,
            confidence: p.confidence,
            auto_approved: p.auto_approved,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftDto {
    pub meeting_id: String,
    pub cycle: String,
    pub date: String,
    pub language: Language,
    pub mode: ReportMode,
    pub template: Option<String>,
    pub meeting_type: Option<String>,
    pub sections: Vec<SectionDto>,
    pub summary: String,
    pub items: Vec<ItemDto>,
    /// Absent while the draft has no status proposals.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub status_proposals: Vec<StatusProposalDto>,
    pub warnings: Vec<WarningDto>,
}

impl From<&Draft> for DraftDto {
    fn from(d: &Draft) -> Self {
        Self {
            meeting_id: d.meeting_id.clone(),
            cycle: d.cycle.clone(),
            date: d.date.clone(),
            language: d.language,
            mode: d.mode,
            template: d.template.clone(),
            meeting_type: d.meeting_type.clone(),
            sections: d.sections.iter().map(Into::into).collect(),
            summary: d.summary.clone(),
            items: d.items.iter().map(Into::into).collect(),
            status_proposals: d.status_proposals.iter().map(Into::into).collect(),
            warnings: d.warnings.iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftParticipant {
    pub id: String,
    pub name: String,
}

/// Everything the draft editor shows.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftView {
    pub draft: DraftDto,
    /// The report rendered with the meeting's template, in the language of the draft.
    pub report_markdown: String,
    /// A re-run of `reduce` left a newer draft next to the edited one.
    pub has_new_draft: bool,
    /// The participants of the cycle, to pick assignees from.
    pub participants: Vec<DraftParticipant>,
    /// The people detected in the meeting, as `{participants}` of the report header lists them.
    /// Empty when nobody was detected and the header keeps the project's participants.
    pub header_people: Vec<String>,
    /// The microphone recorded speech but no voice profile is marked as the owner's, so the
    /// person recording is missing from the header.
    pub recorder_unnamed: bool,
    pub transcript_present: bool,
    /// Set when the template could not be used and the built-in layout was rendered instead.
    pub report_warning: Option<String>,
    /// `report_markdown` is the text the user edited by hand: it no longer follows edits of
    /// the items, the sections or the report mode until it is reset to the generated report.
    pub report_edited: bool,
    /// The neutral summary was edited by hand; `render_report` returns the edited text.
    pub neutral_edited: bool,
    /// The draft is read-only right now because an outbox operation of the meeting is running.
    pub locked: bool,
    /// The meeting has been published (or is currently being published).
    pub published: bool,
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(d)?))
}

/// Changes of one item. A field that is absent stays as it is; `null` clears `details`,
/// `assignee` or `due`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemPatchDto {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub details: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub assignee: Option<Option<String>>,
    #[serde(default)]
    pub assignees: Option<Vec<String>>,
    #[serde(default)]
    pub assign_everyone: Option<bool>,
    #[serde(default, deserialize_with = "double_option")]
    pub due: Option<Option<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewItemDto {
    #[serde(rename = "type")]
    pub item_type: ItemType,
    pub text: String,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub assignees: Vec<String>,
    #[serde(default)]
    pub assign_everyone: bool,
    #[serde(default)]
    pub due: Option<String>,
    #[serde(default)]
    pub section: Option<String>,
}

// ----- errors ------------------------------------------------------------------------------

/// `busy` while the `extract` or `reduce` stage of the meeting is running: `reduce` reads the
/// draft and writes it, and an edit in between would be lost or would overwrite it.
pub fn ensure_draft_idle(store: &Store, meeting_id: &str) -> IpcResult<()> {
    let Some(job) = store.get_job(meeting_id)? else {
        return Ok(());
    };
    let running = job.stages.iter().any(|s| {
        s.status == store::StageStatus::Running && (s.stage == "extract" || s.stage == "reduce")
    });
    if running {
        return Err(IpcError::new(
            "busy",
            "the report is being extracted; wait for it to finish before editing the draft",
        ));
    }
    Ok(())
}

/// `published` while operations of the meeting are in the outbox: the draft is what was
/// frozen for publishing and stays as it is until they are cancelled.
pub fn ensure_draft_unlocked(store: &Store, meeting_id: &str) -> IpcResult<()> {
    match publishers::flow::lock_reason(store, meeting_id)? {
        Some(why) => Err(IpcError::new("published", why)),
        None => Ok(()),
    }
}

/// `busy` while `extract` or `reduce` is running, or `publishing_now` while an outbox operation
/// of the meeting is currently running (sending). Published meetings stay editable once sending
/// has finished.
pub fn ensure_draft_editable(store: &Store, meeting_id: &str) -> IpcResult<()> {
    ensure_draft_idle(store, meeting_id)?;
    match publishers::flow::sending_reason(store, meeting_id)? {
        Some(why) => Err(IpcError::new("publishing_now", why)),
        None => Ok(()),
    }
}

/// [`ensure_draft_idle`] and [`ensure_draft_unlocked`] for the command layer: commands that stay
/// read-only once a meeting has been published (accept/discard new draft).
fn idle(state: &AppState, meeting_id: &str) -> IpcResult<()> {
    state.with_store_ipc(|s| {
        ensure_draft_idle(s, meeting_id)?;
        ensure_draft_unlocked(s, meeting_id)
    })
}

/// Extracts `(optional_track, numeric_value, zero_padded_digits)` from a raw diarization id
/// like `mic-2:SPEAKER_00` or `SPEAKER_01`.
fn parse_raw_diarization_id(raw: &str) -> Option<(Option<&str>, u32, String)> {
    let trimmed = raw.trim();
    let (track, suffix) = match trimmed.rsplit_once(':') {
        Some((t, s)) if !t.is_empty() => (Some(t), s.trim()),
        _ => (None, trimmed),
    };
    let rest = suffix
        .strip_prefix("SPEAKER_")
        .or_else(|| suffix.strip_prefix("speaker_"))
        .or_else(|| suffix.strip_prefix("Speaker_"))
        .or_else(|| suffix.strip_prefix("SPEAKER-"))
        .or_else(|| suffix.strip_prefix("speaker-"))
        .or_else(|| suffix.strip_prefix("Speaker-"))?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = rest.parse::<u32>().ok()?;
    Some((track, num, format!("{num:02}")))
}

/// Normalizes a raw diarization id (`mic-2:SPEAKER_00` or `SPEAKER_00`) into `Speaker_00`
/// (or `mic-2:Speaker_00` when `preserve_track` is true and a track is present).
fn format_raw_speaker_label(
    raw: &str,
    fallback_track: &str,
    preserve_track: bool,
) -> Option<String> {
    let (track, _, padded) = parse_raw_diarization_id(raw)?;
    if preserve_track {
        let effective_track =
            track.or_else(|| (!fallback_track.is_empty()).then_some(fallback_track));
        if let Some(t) = effective_track {
            return Some(format!("{t}:Speaker_{padded}"));
        }
    }
    Some(format!("Speaker_{padded}"))
}

fn colliding_voice_numbers(voices: &[store::VoiceRow]) -> std::collections::HashSet<u32> {
    let mut counts: HashMap<u32, usize> = HashMap::new();
    for v in voices {
        if let Some((_, num, _)) =
            parse_raw_diarization_id(&v.voice_id).or_else(|| parse_raw_diarization_id(&v.label))
        {
            *counts.entry(num).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .filter_map(|(n, c)| (c > 1).then_some(n))
        .collect()
}

fn lookup_by_speaker_or_track<'a>(
    map: &'a HashMap<String, String>,
    raw_speaker: &str,
    track: &str,
) -> Option<&'a String> {
    if let Some(val) = map.get(raw_speaker) {
        return Some(val);
    }
    if !raw_speaker.contains(':') && !track.is_empty() {
        let qualified = format!("{track}:{raw_speaker}");
        if let Some(val) = map.get(&qualified) {
            return Some(val);
        }
    }
    None
}

fn resolve_source_speaker(
    raw_speaker: &str,
    track: &str,
    voice_display: &HashMap<String, String>,
    transcript_labels: Option<&HashMap<String, String>>,
    colliding_nums: &std::collections::HashSet<u32>,
) -> String {
    let is_colliding = |candidate: &str| {
        parse_raw_diarization_id(candidate).is_some_and(|(_, num, _)| colliding_nums.contains(&num))
    };

    if let Some(name) = lookup_by_speaker_or_track(voice_display, raw_speaker, track) {
        // Keep resolved participant names and track-distinguished labels intact; only normalize
        // raw diarization IDs (e.g. SPEAKER_00 -> Speaker_00).
        if let Some(formatted) =
            format_raw_speaker_label(name, track, is_colliding(name) || is_colliding(raw_speaker))
        {
            return formatted;
        }
        return name.clone();
    }
    if !raw_speaker.contains(':') && !is_colliding(raw_speaker) {
        if let Some((_, target_num, _)) = parse_raw_diarization_id(raw_speaker) {
            let mut matched: Option<&str> = None;
            let mut ambiguous = false;
            for (voice_id, name) in voice_display {
                // With a known track only voices of that track can be the speaker.
                let same_track = |v_track: Option<&str>| {
                    track.is_empty() || v_track.is_none_or(|t| t.eq_ignore_ascii_case(track))
                };
                if parse_raw_diarization_id(voice_id)
                    .is_some_and(|(vt, num, _)| num == target_num && same_track(vt))
                {
                    match matched {
                        None => matched = Some(name.as_str()),
                        Some(existing) if existing == name.as_str() => {}
                        Some(_) => {
                            ambiguous = true;
                            break;
                        }
                    }
                }
            }
            if !ambiguous {
                if let Some(name) = matched {
                    if let Some(formatted) = format_raw_speaker_label(
                        name,
                        track,
                        is_colliding(name) || is_colliding(raw_speaker),
                    ) {
                        return formatted;
                    }
                    return name.to_string();
                }
            }
        }
    }
    if let Some(labels) = transcript_labels {
        if let Some(label) = lookup_by_speaker_or_track(labels, raw_speaker, track) {
            if let Some(formatted) = format_raw_speaker_label(
                label,
                track,
                is_colliding(label) || is_colliding(raw_speaker),
            ) {
                return formatted;
            }
            return label.clone();
        }
    }
    format_raw_speaker_label(raw_speaker, track, is_colliding(raw_speaker))
        .unwrap_or_else(|| raw_speaker.to_string())
}

fn transcript_speaker_labels(meeting_dir: Option<&Path>) -> HashMap<String, String> {
    meeting_dir
        .and_then(|dir| queue::transcript::TranscriptFiles::new(dir).load_raw().ok())
        .map(|raw| raw.speakers.into_iter().map(|s| (s.id, s.label)).collect())
        .unwrap_or_default()
}

fn apply_source_speakers_from_voices(
    view: &mut DraftView,
    voices: &[store::VoiceRow],
    store_people: &[ParticipantInfo],
    meeting_dir: Option<&Path>,
) {
    let voice_display = queue::voices::voice_display_names(voices, store_people, meeting_dir);
    let mut colliding_nums = colliding_voice_numbers(voices);
    // Also detect collisions directly across draft sources when voices table is empty.
    let mut source_tracks_by_num: HashMap<u32, std::collections::HashSet<String>> = HashMap::new();
    for src in view
        .draft
        .items
        .iter()
        .filter_map(|i| i.source.as_ref())
        .chain(
            view.draft
                .status_proposals
                .iter()
                .filter_map(|p| p.source.as_ref()),
        )
    {
        if let Some((track, num, _)) = parse_raw_diarization_id(&src.speaker) {
            let eff_track = track.unwrap_or(&src.track);
            if !eff_track.is_empty() {
                source_tracks_by_num
                    .entry(num)
                    .or_default()
                    .insert(eff_track.to_string());
            }
        }
    }
    for (num, tracks) in source_tracks_by_num {
        if tracks.len() > 1 {
            colliding_nums.insert(num);
        }
    }

    // Load raw transcript speaker labels lazily only if some source speaker is missing from voices.
    let needs_transcript_fallback = view
        .draft
        .items
        .iter()
        .filter_map(|i| i.source.as_ref())
        .chain(
            view.draft
                .status_proposals
                .iter()
                .filter_map(|p| p.source.as_ref()),
        )
        .any(|src| lookup_by_speaker_or_track(&voice_display, &src.speaker, &src.track).is_none());
    let transcript_labels =
        needs_transcript_fallback.then(|| transcript_speaker_labels(meeting_dir));

    for item in &mut view.draft.items {
        if let Some(src) = item.source.as_mut() {
            src.speaker = resolve_source_speaker(
                &src.speaker,
                &src.track,
                &voice_display,
                transcript_labels.as_ref(),
                &colliding_nums,
            );
        }
    }
    for proposal in &mut view.draft.status_proposals {
        if let Some(src) = proposal.source.as_mut() {
            src.speaker = resolve_source_speaker(
                &src.speaker,
                &src.track,
                &voice_display,
                transcript_labels.as_ref(),
                &colliding_nums,
            );
        }
    }
}

/// The view with its `locked` (sending) and `published` flags, `skip_tasks` filtering, and
/// resolved source speaker names.
fn with_lock(state: &AppState, meeting_id: &str, mut view: DraftView) -> IpcResult<DraftView> {
    let dir = meeting_dir(state, meeting_id).ok();
    let root = state.recordings_root().ok();
    let (locked, published, skip_tasks, people, bundle) = state.with_store(|s| {
        let ops = s.list_ops(Some(meeting_id))?;
        let locked = publishers::flow::ops_are_sending(&ops);
        let published = publishers::flow::ops_lock_draft(&ops);
        let skip_tasks = s.meeting_skip_tasks(meeting_id)?;
        let people = ReportPeople::load(s, meeting_id)?;
        let bundle = root
            .as_deref()
            .and_then(|r| crate::speaker_commands::collect_meeting_sync_bundle(s, meeting_id, r));
        Ok::<_, store::StoreError>((locked, published, skip_tasks, people, bundle))
    })?;
    // Names are applied in memory here; while nothing is sending they are also persisted to
    // `work/draft.json` by the speaker sync, and what was sent stays in `work/publish/<n>`. During
    // sending the file is left alone and the view still shows the current names.
    if let (Some(bundle), Some(d)) = (bundle.as_ref(), dir.as_deref()) {
        let files = DraftFiles::new(d);
        if let Ok(mut draft) = files.load() {
            if crate::speaker_commands::refresh_draft_from_bundle(bundle, &mut draft) {
                if skip_tasks {
                    queue::draft::filter_tasks_from_draft(&mut draft);
                }
                view = view_of_with_participants(&state.cycle_repos(), &people, d, &draft, &files)?;
            }
        }
    }
    if skip_tasks
        && view
            .draft
            .items
            .iter()
            .any(|i| i.item_type == ItemType::Task)
    {
        if let Some(d) = dir.as_deref() {
            let files = DraftFiles::new(d);
            if let Ok(mut draft) = files.load() {
                queue::draft::filter_tasks_from_draft(&mut draft);
                view = view_of_with_participants(&state.cycle_repos(), &people, d, &draft, &files)?;
            }
        } else {
            view.draft.items.retain(|i| i.item_type != ItemType::Task);
            view.draft
                .warnings
                .retain(|w| w.code != cycle_store::WarningCode::AssigneeUnknown);
        }
    }
    view.locked = locked;
    view.published = published;
    apply_source_speakers_from_voices(&mut view, &people.voices, &people.profiles, dir.as_deref());
    Ok(view)
}

/// Draft errors with stable codes: `no_draft` until the reduce stage has written one.
pub fn draft_error(e: DraftError) -> IpcError {
    match e {
        DraftError::NotReady => IpcError::new("no_draft", e.to_string()),
        DraftError::NoNewDraft => IpcError::new("no_new_draft", e.to_string()),
        DraftError::NoItem(_) | DraftError::NoSection(_) | DraftError::NoProposal(_) => {
            IpcError::new("not_found", e.to_string())
        }
        DraftError::Invalid(_) => IpcError::new("invalid", e.to_string()),
        DraftError::Io(_) => IpcError::new("io", e.to_string()),
        DraftError::Schema(_) => IpcError::new("draft_invalid", e.to_string()),
    }
}

// ----- the view ----------------------------------------------------------------------------

/// The template that lays out the report: by-type mode follows the cycle's mapping, the
/// other modes the draft's template or the cycle default.
pub fn template_name(cycle: &Cycle, draft: &Draft) -> String {
    let default = &cycle.report.default_template;
    match draft.mode {
        ReportMode::ByType => draft
            .meeting_type
            .as_ref()
            .and_then(|t| cycle.report.by_type.get(t))
            .unwrap_or(default)
            .clone(),
        _ => draft.template.clone().unwrap_or_else(|| default.clone()),
    }
}

/// The local data the report names people from, read in one store call.
#[derive(Debug, Clone, Default)]
pub struct ReportPeople {
    /// Every voice profile.
    pub profiles: Vec<ParticipantInfo>,
    /// The voices detected in the meeting.
    pub voices: Vec<store::VoiceRow>,
}

impl ReportPeople {
    pub fn load(store: &Store, meeting_id: &str) -> Result<Self, store::StoreError> {
        Ok(Self {
            profiles: store.list_participants()?,
            voices: store.list_meeting_voices(meeting_id)?,
        })
    }
}

/// The names for `{participants}`, or `None` to keep the project's participants.
fn header_people(
    transcript: Option<&TranscriptView>,
    people: &ReportPeople,
) -> Option<Vec<String>> {
    let names = queue::voices::meeting_people(transcript, &people.voices, &people.profiles);
    (!names.is_empty()).then_some(names)
}

/// The profile is tied to a project, and not to `cycle`.
pub(crate) fn of_another_project(person: &ParticipantInfo, cycle: &str) -> bool {
    let here =
        person.cycle_id.as_deref() == Some(cycle) || person.projects.iter().any(|p| p == cycle);
    !here && (person.cycle_id.is_some() || !person.projects.is_empty())
}

/// The person's slug in `cycle`. The store's list carries the slug of the profile's own cycle
/// only, so a person shared with `cycle` must not be looked up by it.
fn slug_in<'a>(person: &'a ParticipantInfo, cycle: &str) -> Option<&'a str> {
    person
        .cycle_participant_id
        .as_deref()
        .filter(|_| person.cycle_id.as_deref() == Some(cycle))
}

/// The draft without the assignees who belong to another project only: the report would print
/// the id of somebody it does not know as it is.
fn without_outsiders(draft: &Draft, known: &[Participant], profiles: &[ParticipantInfo]) -> Draft {
    let outsiders: HashSet<&str> = profiles
        .iter()
        .filter(|p| of_another_project(p, &draft.cycle))
        .map(|p| p.id.as_str())
        .filter(|id| !known.iter().any(|k| k.id == *id))
        .collect();
    let mut out = draft.clone();
    for item in &mut out.items {
        item.assignees.retain(|a| !outsiders.contains(a.trim()));
        if item
            .assignee
            .as_deref()
            .is_some_and(|a| outsiders.contains(a.trim()))
        {
            item.assignee = None;
        }
    }
    out
}

/// What `{participants}` lists: the detected people, else the project's participants.
fn report_header(
    base: &[Participant],
    people: &ReportPeople,
    detected: Option<Vec<String>>,
    draft: &Draft,
) -> Vec<String> {
    detected.unwrap_or_else(|| {
        render_participants(base, &people.profiles, draft)
            .into_iter()
            .map(|p| p.name)
            .collect()
    })
}

fn read_transcript(meeting_dir: &Path) -> Option<TranscriptView> {
    TranscriptFiles::new(meeting_dir).view().ok()
}

pub(crate) fn participants_of(located: Option<&Located>) -> Vec<Participant> {
    located
        .and_then(|l| l.entry.cycle.as_ref())
        .map(|c| c.participants.clone())
        .unwrap_or_default()
}

/// The store ids and cycle ids the items of the draft are assigned to.
fn referenced_people(draft: &Draft) -> HashSet<&str> {
    draft
        .items
        .iter()
        .flat_map(|i| i.assignee.iter().chain(&i.assignees))
        .map(String::as_str)
        .collect()
}

/// A project without participants of its own takes them from the voice profiles of the project.
fn in_draft_cycle(base: &[Participant], person: &ParticipantInfo, draft: &Draft) -> bool {
    base.is_empty()
        && (person.cycle_id.as_deref() == Some(draft.cycle.as_str())
            || person.projects.iter().any(|proj| proj == &draft.cycle))
}

/// The people the report knows: the project participants plus the voice profiles the draft
/// needs. Profiles of other people and of other projects stay out: the report is published.
pub(crate) fn render_participants(
    base: &[Participant],
    store_people: &[ParticipantInfo],
    draft: &Draft,
) -> Vec<Participant> {
    let mut out = base.to_vec();
    let referenced = referenced_people(draft);
    for p in store_people {
        if of_another_project(p, &draft.cycle) {
            continue;
        }
        let slug = slug_in(p, &draft.cycle);
        let needed = referenced.contains(p.id.as_str())
            || slug.is_some_and(|cid| referenced.contains(cid))
            || in_draft_cycle(base, p, draft);
        if !needed {
            continue;
        }
        let linked_cycle = slug.and_then(|cid| base.iter().find(|existing| existing.id == cid));
        if let Some(cid) = slug {
            if !out.iter().any(|existing| existing.id == cid) {
                out.push(Participant {
                    id: cid.to_string(),
                    name: p.name.clone(),
                    github: None,
                    discord: None,
                });
            }
        }
        if !out.iter().any(|existing| existing.id == p.id) {
            let (name, github, discord) = match linked_cycle {
                Some(cycle_p) => (
                    cycle_p.name.clone(),
                    cycle_p.github.clone(),
                    cycle_p.discord.clone(),
                ),
                None => (p.name.clone(), None, None),
            };
            out.push(Participant {
                id: p.id.clone(),
                name,
                github,
                discord,
            });
        }
    }
    out
}

fn view_participants(
    base: &[Participant],
    store_people: &[ParticipantInfo],
    draft: &Draft,
) -> Vec<DraftParticipant> {
    let mut out: Vec<DraftParticipant> = base
        .iter()
        .map(|p| DraftParticipant {
            id: p.id.clone(),
            name: p.name.clone(),
        })
        .collect();
    let mut seen: HashSet<String> = out.iter().map(|p| p.id.clone()).collect();

    let referenced = referenced_people(draft);

    for p in store_people {
        if of_another_project(p, &draft.cycle) {
            continue;
        }
        let slug = slug_in(p, &draft.cycle);
        let linked_cycle = slug.and_then(|cid| base.iter().find(|existing| existing.id == cid));
        let display_name = linked_cycle
            .map(|c| c.name.as_str())
            .unwrap_or(p.name.as_str());

        if let Some(cid) = slug {
            if referenced.contains(cid) && seen.insert(cid.to_string()) {
                out.push(DraftParticipant {
                    id: cid.to_string(),
                    name: display_name.to_string(),
                });
            }
            // Only expose the raw store id in the UI list if an item still references it directly
            // (e.g. assigned before the profile was linked to the cycle).
            if referenced.contains(p.id.as_str()) && seen.insert(p.id.clone()) {
                out.push(DraftParticipant {
                    id: p.id.clone(),
                    name: display_name.to_string(),
                });
            }
            continue;
        }

        if (referenced.contains(p.id.as_str()) || in_draft_cycle(base, p, draft))
            && seen.insert(p.id.clone())
        {
            out.push(DraftParticipant {
                id: p.id.clone(),
                name: p.name.clone(),
            });
        }
    }

    out
}

/// Renders the draft with its template. A template that is missing or cannot render falls
/// back to the built-in layout; the second value then says why. `transcript` is the meeting's
/// transcript, which says who the header lists.
pub(crate) fn render(
    located: Option<&Located>,
    people: &ReportPeople,
    transcript: Option<&TranscriptView>,
    draft: &Draft,
    variant: Variant,
) -> IpcResult<(String, Option<String>)> {
    let base = participants_of(located);
    let participants = render_participants(&base, &people.profiles, draft);
    let header = report_header(&base, people, header_people(transcript, people), draft);
    render_with_participants(
        located,
        &participants,
        &people.profiles,
        header,
        draft,
        variant,
    )
}

fn render_with_participants(
    located: Option<&Located>,
    participants: &[Participant],
    profiles: &[ParticipantInfo],
    header_people: Vec<String>,
    draft: &Draft,
    variant: Variant,
) -> IpcResult<(String, Option<String>)> {
    let draft = &without_outsiders(draft, participants, profiles);
    let project_style = located
        .and_then(|l| l.entry.cycle.as_ref())
        .filter(|c| c.report.follow_style && draft.mode == ReportMode::Auto)
        .and_then(|c| c.report.style.clone());
    let opts = RenderOptions {
        title: ops::default_title(draft, draft.language),
        variant,
        project_style,
        header_people: Some(header_people),
        ..RenderOptions::default()
    };
    let wanted = located.and_then(|l| {
        let cycle = l.entry.cycle.as_ref()?;
        let name = template_name(cycle, draft);
        Some((name.clone(), l.repo.read_template(&cycle.id, &name)))
    });
    let mut warning = None;
    if let Some((name, result)) = wanted {
        match result {
            Ok(t) => {
                match ops::render_report_with(draft, participants, &t.body, draft.language, &opts) {
                    Ok(text) => return Ok((text, None)),
                    Err(e) => warning = Some(format!("template {name} cannot be used: {e}")),
                }
            }
            Err(e) => warning = Some(format!("template {name} cannot be read: {e}")),
        }
    }
    let body = Template::builtin_default().body;
    let text = ops::render_report_with(draft, participants, &body, draft.language, &opts)
        .map_err(draft_error)?;
    Ok((text, warning))
}

const REPORT_OVERRIDE_FILE: &str = "report.edited.md";
/// The report as generated when the user first edited it by hand: the base to tell the user's own
/// lines from the generated ones (see `cycle_store::REPORT_GENERATED_FILE`).
const REPORT_GENERATED_FILE: &str = cycle_store::REPORT_GENERATED_FILE;

fn report_override_path(meeting_dir: &Path) -> std::path::PathBuf {
    meeting_dir.join("work").join(REPORT_OVERRIDE_FILE)
}

/// Loads the user-edited rendered report Markdown override, if present.
pub fn load_report_override(meeting_dir: &Path) -> IpcResult<Option<String>> {
    match std::fs::read_to_string(report_override_path(meeting_dir)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(IpcError::new("io", e.to_string())),
    }
}

/// Atomically writes the user-edited rendered report Markdown override.
pub fn save_report_override(meeting_dir: &Path, markdown: &str) -> IpcResult<()> {
    write_atomic(&report_override_path(meeting_dir), markdown)
}

fn neutral_override_path(meeting_dir: &Path) -> std::path::PathBuf {
    meeting_dir
        .join("work")
        .join(queue::draft::NEUTRAL_EDITED_FILE)
}

/// Loads the user-edited neutral summary Markdown override, if present.
pub fn load_neutral_override(meeting_dir: &Path) -> IpcResult<Option<String>> {
    match std::fs::read_to_string(neutral_override_path(meeting_dir)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(IpcError::new("io", e.to_string())),
    }
}

/// Removes the user-edited neutral summary override if present.
pub fn clear_neutral_override(meeting_dir: &Path) -> IpcResult<()> {
    match std::fs::remove_file(neutral_override_path(meeting_dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(IpcError::new("io", e.to_string())),
    }
}

/// Saves a user-edited neutral summary and returns the updated draft view. It is returned and
/// exported as written; the report and publishing are not affected.
pub fn save_neutral_summary_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    markdown: &str,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_error)?;
    write_atomic(&neutral_override_path(meeting_dir), markdown)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

/// Drops the hand-edited neutral summary: it is generated from the draft again.
pub fn reset_neutral_summary_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_error)?;
    clear_neutral_override(meeting_dir)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

/// Writes `text` to `path` through a temporary file in the same folder and a rename.
fn write_atomic(path: &Path, text: &str) -> IpcResult<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path
        .parent()
        .ok_or_else(|| IpcError::new("io", "invalid report path"))?;
    std::fs::create_dir_all(parent)?;
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("report");
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, text.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(IpcError::new("io", e.to_string()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(IpcError::new("io", e.to_string()));
    }
    Ok(())
}

/// Removes the user-edited rendered report Markdown override if present, with the generated
/// base saved beside it.
pub fn clear_report_override(meeting_dir: &Path) -> IpcResult<()> {
    let generated = meeting_dir.join("work").join(REPORT_GENERATED_FILE);
    for path in [report_override_path(meeting_dir), generated] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(IpcError::new("io", e.to_string())),
        }
    }
    Ok(())
}

fn view_of_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    draft: &Draft,
    files: &DraftFiles,
) -> IpcResult<DraftView> {
    let located = cycles::locate(repos, &draft.cycle)?;
    let base = participants_of(located.as_ref());
    let render_people = render_participants(&base, &people.profiles, draft);
    let participants = view_participants(&base, &people.profiles, draft);
    let transcript = read_transcript(meeting_dir);
    let header = header_people(transcript.as_ref(), people);
    let recorder_unnamed = queue::voices::recorder_unnamed(transcript.as_ref(), &people.profiles);
    let custom = load_report_override(meeting_dir)?;
    let report_edited = custom.is_some();
    let (report_markdown, report_warning) = if let Some(custom) = custom {
        (custom, None)
    } else {
        render_with_participants(
            located.as_ref(),
            &render_people,
            &people.profiles,
            report_header(&base, people, header.clone(), draft),
            draft,
            Variant::Markdown,
        )?
    };
    Ok(DraftView {
        draft: draft.into(),
        report_markdown,
        report_edited,
        neutral_edited: load_neutral_override(meeting_dir)?.is_some(),
        has_new_draft: files.has_new_draft(),
        participants,
        header_people: header.unwrap_or_default(),
        recorder_unnamed,
        transcript_present: meeting_dir.join("work").join("transcript.json").is_file(),
        report_warning,
        locked: false,
        published: false,
    })
}

/// The draft of a meeting with its rendered report. `no_draft` until the `reduce` stage
/// has written one.
#[cfg(test)]
pub fn load_view(repos: &[CycleRepoSetting], meeting_dir: &Path) -> IpcResult<DraftView> {
    load_view_with_participants(repos, &ReportPeople::default(), meeting_dir)
}

/// Loads the draft view using a pre-fetched slice of store participants (so callers do not need
/// to hold the `Store` lock across file I/O and template rendering).
pub fn load_view_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_error)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

/// The recordings root a meeting directory lives under (the directory minus the meeting's
/// relative `dir`).
pub(crate) fn store_meeting_root(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
) -> Option<PathBuf> {
    let details = store.get_meeting(meeting_id).ok().flatten()?;
    let depth = Path::new(&details.meeting.dir).components().count();
    meeting_dir.ancestors().nth(depth).map(Path::to_path_buf)
}

/// Same as [`load_view_with_participants`], fetching store participants from `store` and
/// applying non-destructive `skip_tasks` filtering when enabled on the meeting.
pub fn load_view_with_store(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_dir: &Path,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let mut draft = files.load().map_err(draft_error)?;
    let meeting_id = draft.meeting_id.clone();
    let people = ReportPeople::load(store, &meeting_id)?;
    // Speaker names are applied in memory only: a locked (published) draft stays untouched on
    // disk, yet the view and the exported report show the current names.
    if let Some(root) = store_meeting_root(store, &meeting_id, meeting_dir) {
        if let Some(bundle) =
            crate::speaker_commands::collect_meeting_sync_bundle(store, &meeting_id, &root)
        {
            crate::speaker_commands::refresh_draft_from_bundle(&bundle, &mut draft);
        }
    }
    if store.meeting_skip_tasks(&meeting_id)? {
        queue::draft::filter_tasks_from_draft(&mut draft);
    }
    let mut view = view_of_with_participants(repos, &people, meeting_dir, &draft, &files)?;
    let ops = store.list_ops(Some(&meeting_id))?;
    view.locked = publishers::flow::ops_are_sending(&ops);
    view.published = publishers::flow::ops_lock_draft(&ops);
    apply_source_speakers_from_voices(
        &mut view,
        &people.voices,
        &people.profiles,
        Some(meeting_dir),
    );
    Ok(view)
}

/// Applies `change` to the draft, saves it and returns the new view. Nothing is written
/// when `change` fails.
fn edit_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    change: impl FnOnce(&mut Draft) -> Result<(), DraftError>,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    files.edit(change).map_err(draft_error)?;
    let draft = files.load().map_err(draft_error)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

// ----- operations --------------------------------------------------------------------------

pub fn update_item_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    item_id: &str,
    patch: ItemPatchDto,
) -> IpcResult<DraftView> {
    let patch = ItemPatch {
        text: patch.text,
        details: patch.details,
        assignee: patch.assignee,
        assignees: patch.assignees,
        assign_everyone: patch.assign_everyone,
        due: patch.due,
    };
    edit_with_participants(repos, people, meeting_dir, |d| {
        ops::update_item(d, item_id, &patch)
    })
}

#[cfg(test)]
pub fn update_item(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    item_id: &str,
    patch: ItemPatchDto,
) -> IpcResult<DraftView> {
    update_item_with_participants(repos, &ReportPeople::default(), meeting_dir, item_id, patch)
}

/// An assignee must be a participant of the cycle (or none).
fn check_assignee(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    assignee: Option<&str>,
) -> IpcResult<()> {
    let Some(id) = assignee else {
        return Ok(());
    };
    let draft = DraftFiles::new(meeting_dir).load().map_err(draft_error)?;
    let located = cycles::locate(repos, &draft.cycle)?;
    // Without the cycle (its repository is gone) nothing can be checked.
    if let Some(cycle) = located.as_ref().and_then(|l| l.entry.cycle.as_ref()) {
        if !cycle.participants.iter().any(|p| p.id == id) {
            return Err(IpcError::new(
                "invalid",
                format!("{id} is not a participant of the project"),
            ));
        }
    }
    Ok(())
}

/// [`update_item_with_participants`] that also refuses an assignee who is not in the cycle.
pub fn update_item_checked_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    item_id: &str,
    patch: ItemPatchDto,
) -> IpcResult<DraftView> {
    if let Some(Some(who)) = &patch.assignee {
        check_assignee(repos, meeting_dir, Some(who))?;
    }
    if let Some(list) = &patch.assignees {
        for who in list {
            check_assignee(repos, meeting_dir, Some(who))?;
        }
    }
    update_item_with_participants(repos, people, meeting_dir, item_id, patch)
}

#[cfg(test)]
pub fn update_item_checked(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    item_id: &str,
    patch: ItemPatchDto,
) -> IpcResult<DraftView> {
    update_item_checked_with_participants(
        repos,
        &ReportPeople::default(),
        meeting_dir,
        item_id,
        patch,
    )
}

pub fn move_item_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    item_id: &str,
    section_id: Option<&str>,
    before_item_id: Option<&str>,
) -> IpcResult<DraftView> {
    edit_with_participants(repos, people, meeting_dir, |d| {
        ops::move_item(d, item_id, section_id, before_item_id)
    })
}

#[cfg(test)]
pub fn move_item(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    item_id: &str,
    section_id: Option<&str>,
    before_item_id: Option<&str>,
) -> IpcResult<DraftView> {
    move_item_with_participants(
        repos,
        &ReportPeople::default(),
        meeting_dir,
        item_id,
        section_id,
        before_item_id,
    )
}

pub fn delete_item_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    item_id: &str,
) -> IpcResult<DraftView> {
    edit_with_participants(repos, people, meeting_dir, |d| {
        ops::delete_item(d, item_id).map(|_| ())
    })
}

#[cfg(test)]
pub fn delete_item(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    item_id: &str,
) -> IpcResult<DraftView> {
    delete_item_with_participants(repos, &ReportPeople::default(), meeting_dir, item_id)
}

/// The part of `work/publish/<n>/meeting.json` that matters for id reservation. Strict on
/// purpose: a snapshot that does not look like this cannot be trusted to list its ids.
#[derive(Deserialize)]
struct SnapshotIds {
    items: Vec<SnapshotItemId>,
}

#[derive(Deserialize)]
struct SnapshotItemId {
    id: String,
}

fn reservation_error(what: &str, path: &Path, e: impl std::fmt::Display) -> IpcError {
    IpcError::new(
        "io",
        format!(
            "could not read {what} ({}) to keep published item ids unique: {e}",
            path.display()
        ),
    )
}

/// Item ids frozen in any publish snapshot of the meeting (`work/publish/*/meeting.json`).
/// Reusing a deleted published id would overwrite its issue, Notion page or completion tick.
/// Fails closed: only a missing snapshot folder (or a snapshot folder without `meeting.json`)
/// means "nothing frozen"; any other read or parse error is returned.
pub(crate) fn snapshot_item_ids(meeting_dir: &Path) -> IpcResult<HashSet<String>> {
    let mut ids = HashSet::new();
    let base = meeting_dir.join(publishers::flow::SNAPSHOT_DIR);
    let entries = match std::fs::read_dir(&base) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ids),
        Err(e) => return Err(reservation_error("the publish snapshots", &base, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| reservation_error("the publish snapshots", &base, e))?;
        let is_dir = entry
            .file_type()
            .map_err(|e| reservation_error("a publish snapshot", &entry.path(), e))?
            .is_dir();
        if !is_dir {
            continue;
        }
        let path = entry.path().join("meeting.json");
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(reservation_error("a publish snapshot", &path, e)),
        };
        let parsed: SnapshotIds = serde_json::from_str(&raw)
            .map_err(|e| reservation_error("a publish snapshot", &path, e))?;
        ids.extend(
            parsed
                .items
                .into_iter()
                .map(|i| i.id)
                .filter(|i| !i.is_empty()),
        );
    }
    Ok(ids)
}

/// The item id an outbox operation key refers to: `issue:<id>`, `issue-update:<n>:<id>`,
/// `notion:<id>` and `notion:<id>:r<n>`.
fn item_id_of_op_key(op_key: &str) -> Option<&str> {
    let mut parts = op_key.split(':');
    let id = match parts.next()? {
        "issue" | "notion" => parts.next()?,
        "issue-update" => {
            parts.next()?;
            parts.next()?
        }
        _ => return None,
    };
    (!id.is_empty()).then_some(id)
}

/// Item ids the store knows for the meeting from what was sent: outbox operation keys (all
/// states, so cancelled and failed ones count too) and Notion references. These outlive the
/// snapshot folders, and a Notion re-export sends the current draft without freezing a snapshot.
pub(crate) fn store_item_ids(store: &Store, meeting_id: &str) -> IpcResult<HashSet<String>> {
    let mut ids = HashSet::new();
    for op in store.list_ops(Some(meeting_id))? {
        if let Some(id) = item_id_of_op_key(&op.op_key) {
            ids.insert(id.to_string());
        }
    }
    for r in store.list_external_refs(meeting_id)? {
        if let Some(id) = r.ref_key.strip_prefix("task:") {
            ids.insert(id.to_string());
        }
    }
    Ok(ids)
}

/// Every item id that must not be handed out again for the meeting: frozen in a snapshot or
/// known to the store from what was sent.
pub(crate) fn reserved_item_ids(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
) -> IpcResult<HashSet<String>> {
    let mut ids = snapshot_item_ids(meeting_dir)?;
    ids.extend(store_item_ids(store, meeting_id)?);
    Ok(ids)
}

/// Runs an edit of the draft with the store locked by the caller: the check that nothing is
/// extracting or sending and the edit itself are one step. Publishing freezes the draft and
/// the outbox worker claims operations under the same store lock, so an edit never overlaps
/// with them, and two edits of a meeting never overlap with each other.
pub(crate) fn guarded<T>(
    store: &Store,
    meeting_id: &str,
    edit: impl FnOnce(&Store, &ReportPeople) -> IpcResult<T>,
) -> IpcResult<T> {
    ensure_draft_editable(store, meeting_id)?;
    let people = ReportPeople::load(store, meeting_id)?;
    edit(store, &people)
}

/// Adds an item by hand (see [`guarded`]); the id is never one that was published.
pub fn add_item_in_store(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    item: NewItemDto,
) -> IpcResult<DraftView> {
    guarded(store, meeting_id, |s, people| {
        let reserved = reserved_item_ids(s, meeting_id, meeting_dir)?;
        add_item_with_participants(repos, people, meeting_dir, item, &reserved)
    })
}

pub fn add_item_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    item: NewItemDto,
    reserved: &HashSet<String>,
) -> IpcResult<DraftView> {
    check_assignee(repos, meeting_dir, item.assignee.as_deref())?;
    for who in &item.assignees {
        check_assignee(repos, meeting_dir, Some(who))?;
    }
    edit_with_participants(repos, people, meeting_dir, |d| {
        ops::add_item_reserving(
            d,
            NewItem {
                item_type: item.item_type,
                text: item.text,
                assignee: item.assignee,
                assignees: item.assignees,
                assign_everyone: item.assign_everyone,
                due: item.due,
                section: item.section,
            },
            reserved,
        )
        .map(|_| ())
    })
}

#[cfg(test)]
pub fn add_item(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    item: NewItemDto,
) -> IpcResult<DraftView> {
    let reserved = snapshot_item_ids(meeting_dir)?;
    add_item_with_participants(
        repos,
        &ReportPeople::default(),
        meeting_dir,
        item,
        &reserved,
    )
}

/// Decides a status change. `comment` is the text posted with it: `None` leaves it as it is
/// and an empty text clears it.
pub fn set_decision_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    proposal_id: &str,
    decision: Decision,
    comment: Option<String>,
) -> IpcResult<DraftView> {
    edit_with_participants(repos, people, meeting_dir, |d| {
        ops::set_status_decision(d, proposal_id, decision, comment.map(Some))
    })
}

#[cfg(test)]
pub fn set_decision(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    proposal_id: &str,
    decision: Decision,
    comment: Option<String>,
) -> IpcResult<DraftView> {
    set_decision_with_participants(
        repos,
        &ReportPeople::default(),
        meeting_dir,
        proposal_id,
        decision,
        comment,
    )
}

/// Adds a status change by hand. A topic must exist in the cycle; an issue is written `#12`.
pub fn add_proposal_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    target: &str,
    status: ProposedStatus,
    comment: Option<String>,
) -> IpcResult<DraftView> {
    let target = target.trim();
    if !target.starts_with('#') && !target.contains('/') {
        let draft = DraftFiles::new(meeting_dir).load().map_err(draft_error)?;
        if let Some(located) = cycles::locate(repos, &draft.cycle)? {
            let topics = located.repo.load_topics(&draft.cycle)?;
            if !topics.iter().any(|t| t.id == target) {
                return Err(IpcError::new(
                    "invalid",
                    format!("{target} is not a topic of the project (issues are written #12)"),
                ));
            }
        }
    }
    edit_with_participants(repos, people, meeting_dir, |d| {
        ops::add_status_proposal(d, target, status, comment).map(|_| ())
    })
}

#[cfg(test)]
pub fn add_proposal(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    target: &str,
    status: ProposedStatus,
    comment: Option<String>,
) -> IpcResult<DraftView> {
    add_proposal_with_participants(
        repos,
        &ReportPeople::default(),
        meeting_dir,
        target,
        status,
        comment,
    )
}

/// Replaces the sections (rename, add, remove, reorder). A section without an id gets one
/// made from its title. Manually added sections also become part of the project style in
/// `cycle.yaml` so they persist to later meetings of the project.
pub fn set_sections_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    sections: Vec<SectionDto>,
) -> IpcResult<DraftView> {
    let mut style_update: Option<(String, Vec<Section>, Vec<Section>)> = None;
    let files = DraftFiles::new(meeting_dir);
    files
        .edit(|d| {
            let before = d.sections.clone();
            let mut scratch = d.clone();
            scratch.sections = sections
                .iter()
                .filter(|s| !s.id.is_empty())
                .map(to_section)
                .collect();
            let mut out = Vec::with_capacity(sections.len());
            for s in &sections {
                let mut section = to_section(s);
                if section.id.is_empty() {
                    section.id = ops::section_id_for(&scratch, &section.title);
                    scratch.sections.push(section.clone());
                }
                out.push(section);
            }
            ops::set_sections(d, out.clone()).map(|_| ())?;
            if d.mode == ReportMode::Auto {
                style_update = Some((d.cycle.clone(), before, out));
            }
            Ok(())
        })
        .map_err(draft_error)?;
    // The style is written before the view is built, so the preview shows the new section.
    if let Some((cycle_id, before, after)) = style_update {
        if let Err(e) = cycles::record_manual_sections(repos, &cycle_id, &before, &after) {
            tracing::warn!(cycle = %cycle_id, error = %e.message, "could not update project style from manual sections");
        }
    }
    let draft = files.load().map_err(draft_error)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

#[cfg(test)]
pub fn set_sections(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    sections: Vec<SectionDto>,
) -> IpcResult<DraftView> {
    set_sections_with_participants(repos, &ReportPeople::default(), meeting_dir, sections)
}

fn to_section(s: &SectionDto) -> Section {
    Section {
        id: s.id.trim().to_string(),
        title: s.title.trim().to_string(),
        description: s.description.clone(),
    }
}

/// Changes the report mode, template or meeting type of a meeting and renders again. No
/// item is touched and nothing is re-assigned. Template and by-type modes are validated
/// against the cycle (`report_mode_required`, as at the gate).
pub fn change_report_mode(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    mode: &str,
    template: Option<String>,
    meeting_type: Option<String>,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_error)?;
    let checked = cycles::validate_report(
        repos,
        &ReportChoice {
            cycle_id: draft.cycle.clone(),
            mode: mode.to_string(),
            template,
            meeting_type,
            output_language: None,
            detail_level: None,
        },
    )?;
    let mut stored = store
        .get_report_settings(meeting_id)?
        .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
    stored.report_mode = checked.report_mode.clone();
    stored.report_template = checked.report_template.clone();
    stored.meeting_type = checked.meeting_type.clone();
    // The template the layout comes from, as `reduce` records it in the draft.
    let located = cycles::locate(repos, &draft.cycle)?;
    let layout = match (&checked.meeting_type, &located) {
        (Some(kind), Some(l)) => l
            .entry
            .cycle
            .as_ref()
            .and_then(|c| c.report.by_type.get(kind).cloned()),
        _ => checked.report_template.clone(),
    };
    let new_mode = match mode {
        "template" => ReportMode::Template,
        "auto" => ReportMode::Auto,
        "by-type" => ReportMode::ByType,
        _ => ReportMode::Fixed,
    };
    let people = ReportPeople::load(store, meeting_id)?;
    let result = edit_with_participants(repos, &people, meeting_dir, |d| {
        ops::set_mode_and_template(d, new_mode, layout, checked.meeting_type.clone());
        Ok(())
    })?;
    store.set_report_settings(meeting_id, &stored)?;
    Ok(result)
}

/// Replaces the edited draft by the newer one a re-run of `reduce` left.
pub fn accept_new_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.accept_new_draft().map_err(draft_error)?;
    // The new draft replaces the hand-edited report and neutral summary. A file that cannot be removed (locked by
    // another program) is said in the view, not hidden: it would still override the new draft.
    let cleared = clear_report_override(meeting_dir);
    let cleared_neutral = clear_neutral_override(meeting_dir);
    let mut view = view_of_with_participants(repos, people, meeting_dir, &draft, &files)?;
    let report = cleared.err().map(|e| {
        format!(
            "The edited report could not be reset ({}): it still replaces the new draft. Use Reset to generated report.",
            e.message
        )
    });
    let neutral = cleared_neutral.err().map(|e| {
        format!(
            "The edited neutral summary could not be reset ({}): it still replaces the new one. Use Reset to generated summary.",
            e.message
        )
    });
    // Each of them, and what the template already said.
    let warnings: Vec<String> = [view.report_warning.take(), report, neutral]
        .into_iter()
        .flatten()
        .collect();
    view.report_warning = (!warnings.is_empty()).then(|| warnings.join(" "));
    Ok(view)
}

#[cfg(test)]
pub fn accept_new(repos: &[CycleRepoSetting], meeting_dir: &Path) -> IpcResult<DraftView> {
    accept_new_with_participants(repos, &ReportPeople::default(), meeting_dir)
}

fn is_meeting_published_in_repo(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    meeting_id: &str,
) -> IpcResult<bool> {
    let Some(located) = cycles::locate(repos, cycle_id)? else {
        return Ok(false);
    };
    let configured = located.entry.cycle.as_ref().map(Cycle::meetings_path);
    for base in configured
        .into_iter()
        .chain([cycle_store::DEFAULT_MEETINGS_PATH])
    {
        if let Ok(dir) = located.repo.meetings_dir_at(base, cycle_id) {
            if cycle_store::meeting_ids_in(&dir).contains(meeting_id) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Moves the ticks the user made on the items of the replaced draft (`draft:<meeting id>/<item>`)
/// to the new ids of the same tasks of `new` (the ticks of tasks that are gone are deleted),
/// unless the meeting is already published in the repository, where those ticks are still needed
/// as aliases of `<folder>/<item>`.
pub(crate) fn remap_unpublished_draft_ticks(
    repos: &[CycleRepoSetting],
    old: Option<&cycle_store::Draft>,
    new: &cycle_store::Draft,
    remap: impl FnOnce(&str, &str, &[(String, String)]) -> IpcResult<usize>,
) {
    let (cycle_id, meeting_id) = (&new.cycle, &new.meeting_id);
    match is_meeting_published_in_repo(repos, cycle_id, meeting_id) {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            tracing::warn!(
                cycle = %cycle_id,
                meeting = %meeting_id,
                error = %e.message,
                "could not check whether the meeting is published; keeping draft ticks"
            );
            return;
        }
    }
    let prefix = format!("draft:{meeting_id}/");
    let map: Vec<(String, String)> = old
        .map(|old| {
            queue::draft::match_redrafted_tasks(old, new)
                .into_iter()
                .map(|(o, n)| (format!("{prefix}{o}"), format!("{prefix}{n}")))
                .collect()
        })
        .unwrap_or_default();
    if let Err(e) = remap(cycle_id, &prefix, &map) {
        tracing::warn!(
            error = %e.message,
            "could not move the ticks of the replaced draft"
        );
    }
}

fn forget_deleted_item_tick(
    cycle_id: &str,
    meeting_id: &str,
    item_id: &str,
    delete: impl FnOnce(&str, &str) -> IpcResult<usize>,
) {
    let key = cycle_store::draft_key(meeting_id, item_id);
    if let Err(e) = delete(cycle_id, &key) {
        tracing::warn!(
            cycle = %cycle_id,
            key = %key,
            error = %e.message,
            "could not forget the tick of the deleted draft item"
        );
    }
}

/// Keeps the edited draft and throws the newer one away.
pub fn discard_new_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    files.discard_new_draft().map_err(draft_error)?;
    let draft = files.load().map_err(draft_error)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

#[cfg(test)]
pub fn discard_new(repos: &[CycleRepoSetting], meeting_dir: &Path) -> IpcResult<DraftView> {
    discard_new_with_participants(repos, &ReportPeople::default(), meeting_dir)
}

/// The report as Markdown for a target: `markdown` (GitHub, with task checkboxes) or `chat`
/// (Discord and Notion, plain bullets).
#[cfg(test)]
pub fn render_variant(
    repos: &[CycleRepoSetting],
    meeting_dir: &Path,
    variant: &str,
) -> IpcResult<String> {
    render_variant_with_participants(repos, &ReportPeople::default(), meeting_dir, variant, false)
}

/// Same as [`render_variant_with_participants`], fetching store participants from `store`.
#[cfg(test)]
pub fn render_variant_with_store(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_dir: &Path,
    variant: &str,
) -> IpcResult<String> {
    let (people, skip_tasks) = match DraftFiles::new(meeting_dir).load() {
        Ok(d) => (
            ReportPeople::load(store, &d.meeting_id)?,
            store.meeting_skip_tasks(&d.meeting_id)?,
        ),
        Err(_) => (ReportPeople::default(), false),
    };
    render_variant_with_participants(repos, &people, meeting_dir, variant, skip_tasks)
}

/// Renders the report variant using pre-fetched store participants (so callers do not hold
/// the `Store` lock across file I/O and template rendering).
pub fn render_variant_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    variant: &str,
    skip_tasks: bool,
) -> IpcResult<String> {
    let variant = match variant {
        "markdown" => Variant::Markdown,
        "chat" => Variant::Chat,
        _ => {
            return Err(IpcError::new(
                "invalid",
                "the variant is markdown, chat or neutral",
            ))
        }
    };
    if variant == Variant::Markdown {
        // A hand-edited report is returned as written (it does not follow "Don't create tasks").
        if let Some(custom) = load_report_override(meeting_dir)? {
            return Ok(custom);
        }
    }
    let mut draft = DraftFiles::new(meeting_dir).load().map_err(draft_error)?;
    if skip_tasks {
        // "Don't create tasks": the rendered report has no task section either.
        queue::draft::filter_tasks_from_draft(&mut draft);
    }
    let located = cycles::locate(repos, &draft.cycle)?;
    let base = participants_of(located.as_ref());
    let participants = render_participants(&base, &people.profiles, &draft);
    let detected = header_people(read_transcript(meeting_dir).as_ref(), people);
    let header = report_header(&base, people, detected, &draft);
    let (text, _) = render_with_participants(
        located.as_ref(),
        &participants,
        &people.profiles,
        header,
        &draft,
        variant,
    )?;
    Ok(text)
}

/// Saves a user-edited rendered report Markdown override and returns the updated draft view.
pub fn save_report_markdown_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    markdown: &str,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_error)?;
    // The first hand edit saves the report as generated now: the next meeting reads the lines
    // the user changed as a diff against it. A failure here only loses that diff.
    let generated = meeting_dir.join("work").join(REPORT_GENERATED_FILE);
    if !generated.exists() {
        match cycles::locate(repos, &draft.cycle) {
            Ok(located) => {
                let base = participants_of(located.as_ref());
                let participants = render_participants(&base, &people.profiles, &draft);
                let detected = header_people(read_transcript(meeting_dir).as_ref(), people);
                let header = report_header(&base, people, detected, &draft);
                match render_with_participants(
                    located.as_ref(),
                    &participants,
                    &people.profiles,
                    header,
                    &draft,
                    Variant::Markdown,
                ) {
                    Ok((text, _)) => {
                        if let Err(e) = write_atomic(&generated, &text) {
                            tracing::warn!(error = %e.message, "could not save the generated report base");
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e.message, "could not render the report base")
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e.message, "could not find the project for the report base")
            }
        }
    }
    save_report_override(meeting_dir, markdown)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

/// Drops the hand-edited report and returns the view with the report generated from the draft.
pub fn reset_report_markdown_with_participants(
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
) -> IpcResult<DraftView> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_error)?;
    clear_report_override(meeting_dir)?;
    view_of_with_participants(repos, people, meeting_dir, &draft, &files)
}

// ----- commands ----------------------------------------------------------------------------

fn changed(app: &AppHandle, meeting_id: &str) {
    if let Err(e) = app.emit(EVENT_DRAFT, meeting_id) {
        tracing::warn!(error = %e, "could not emit the draft change");
    }
}

fn after(app: &AppHandle, meeting_id: &str, view: IpcResult<DraftView>) -> IpcResult<DraftView> {
    let state = app.state::<AppState>();
    let view = view.and_then(|v| with_lock(&state, meeting_id, v));
    if view.is_ok() {
        if let Err(e) = crate::local_export::auto_export_if_enabled(&state, meeting_id) {
            tracing::warn!(
                meeting = %meeting_id,
                error = %e,
                "automatic local markdown export failed"
            );
        }
        changed(app, meeting_id);
    }
    view
}

#[tauri::command]
pub fn get_draft(state: State<'_, AppState>, meeting_id: String) -> IpcResult<DraftView> {
    let repos = state.cycle_repos();
    let dir = meeting_dir(&state, &meeting_id)?;
    let people = state.with_store(|s| ReportPeople::load(s, &meeting_id))?;
    let view = load_view_with_participants(&repos, &people, &dir)?;
    with_lock(&state, &meeting_id, view)
}

#[tauri::command]
pub fn update_draft_item(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    item_id: String,
    patch: ItemPatchDto,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |_, people| {
            update_item_checked_with_participants(&repos, people, &dir, &item_id, patch)
        })
    });
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn move_draft_item(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    item_id: String,
    section_id: Option<String>,
    before_item_id: Option<String>,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |_, people| {
            move_item_with_participants(
                &repos,
                people,
                &dir,
                &item_id,
                section_id.as_deref(),
                before_item_id.as_deref(),
            )
        })
    });
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn delete_draft_item(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    item_id: String,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |_, people| {
            delete_item_with_participants(&repos, people, &dir, &item_id)
        })
    });
    if let Ok(v) = &view {
        forget_deleted_item_tick(&v.draft.cycle, &v.draft.meeting_id, &item_id, |c, k| {
            state.with_store(|s| s.delete_task_completion(c, k))
        });
    }
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn add_draft_item(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    item: NewItemDto,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| add_item_in_store(&repos, s, &meeting_id, &dir, item));
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn set_draft_sections(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    sections: Vec<SectionDto>,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |_, people| {
            set_sections_with_participants(&repos, people, &dir, sections)
        })
    });
    if view.is_ok() {
        let _ = app.emit(crate::cycle_commands::EVENT_CYCLES, ());
    }
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn set_report_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    mode: String,
    template: Option<String>,
    meeting_type: Option<String>,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |s, _| {
            change_report_mode(&repos, s, &meeting_id, &dir, &mode, template, meeting_type)
        })
    });
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn accept_new_draft(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    idle(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let people = state.with_store(|s| ReportPeople::load(s, &meeting_id))?;
    // The draft that is about to be replaced: the new one numbers its items from `i001` again,
    // so the ticks of the old items have to follow their tasks to the new ids. A draft that
    // exists but cannot be read leaves the ticks alone.
    let old_draft = DraftFiles::new(&dir).load_if_present();
    let view = accept_new_with_participants(&repos, &people, &dir);
    if view.is_ok() {
        match (old_draft, DraftFiles::new(&dir).load()) {
            (Ok(old), Ok(new_draft)) => {
                remap_unpublished_draft_ticks(&repos, old.as_ref(), &new_draft, |c, p, m| {
                    state.with_store(|s| s.remap_task_completions(c, p, m))
                });
            }
            (old, new) => tracing::warn!(
                meeting = %meeting_id,
                old_error = ?old.err().map(|e| e.to_string()),
                new_error = ?new.err().map(|e| e.to_string()),
                "a draft could not be read; the ticks were not moved"
            ),
        }
        let _ = app.emit(crate::cycle_commands::EVENT_CYCLES, ());
    }
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn discard_new_draft(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    idle(&state, &meeting_id)?;
    let people = state.with_store(|s| ReportPeople::load(s, &meeting_id))?;
    let view = discard_new_with_participants(&state.cycle_repos(), &people, &dir);
    after(&app, &meeting_id, view)
}

/// Approves or rejects a status change of an open issue or topic, with the text to post
/// (`None` keeps it, an empty text clears it). Nothing is written back before approval and
/// publishing; a confident change arrives pre-approved, and a click here makes the decision
/// the user's. After publishing, the new decision goes out with "Update published...".
#[tauri::command]
pub fn set_status_decision(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    proposal_id: String,
    decision: Decision,
    comment: Option<String>,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let people = state.with_store(|s| ReportPeople::load(s, &meeting_id))?;
    let repos = state.cycle_repos();
    let now = cycle_store::time::now_unix_ms() as i64;
    let view = state.with_store_ipc(|s| {
        set_decision_in_store(
            s,
            &repos,
            &people,
            &dir,
            &meeting_id,
            &proposal_id,
            decision,
            comment,
            now,
        )
    });
    after(&app, &meeting_id, view)
}

/// [`set_status_decision`] with the store locked by the caller. What waits in the outbox
/// loses the earlier decision. While the meeting is not in the repository a finished task is
/// ticked at once; afterwards that happens when the update is queued. A withdrawal removes
/// the tick at once in both cases.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_decision_in_store(
    store: &Store,
    repos: &[CycleRepoSetting],
    people: &ReportPeople,
    meeting_dir: &Path,
    meeting_id: &str,
    proposal_id: &str,
    decision: Decision,
    comment: Option<String>,
    now: i64,
) -> IpcResult<DraftView> {
    // What waits in the outbox is taken back before the draft is saved: should anything fail
    // in between, a change is left unsent, never sent against the decision.
    ensure_draft_editable(store, meeting_id)?;
    let draft = DraftFiles::new(meeting_dir).load().map_err(draft_error)?;
    if let Some(p) = draft.status_proposals.iter().find(|p| p.id == proposal_id) {
        let approved = (decision == Decision::Approved).then_some(p.status == ProposedStatus::Open);
        publishers::flow::cancel_outdated_status_ops(
            store, meeting_id, &p.id, &p.target, approved, now,
        )?;
    }
    let view = guarded(store, meeting_id, |_, _| {
        set_decision_with_participants(repos, people, meeting_dir, proposal_id, decision, comment)
    })?;
    let Some(p) = view
        .draft
        .status_proposals
        .iter()
        .find(|p| p.id == proposal_id)
    else {
        return Ok(view);
    };
    let approved = (p.decision == Decision::Approved).then_some(p.status == ProposedStatus::Open);
    let in_repository = publishers::flow::in_repository(store, meeting_id)?;
    if approved == Some(false) {
        // In the repository already: recorded when a change is queued. Only one that was
        // sent before and stands is recorded at once.
        if in_repository
            && !publishers::flow::status_change_queued(
                &store.list_ops(Some(meeting_id))?,
                &p.id,
                &p.target,
                false,
            )
        {
            return Ok(view);
        }
        if let Err(e) = store.set_task_done(
            &view.draft.cycle,
            &p.target,
            true,
            Some(&view.draft.date),
            now,
        ) {
            tracing::warn!(error = %e, "could not record the completed task");
        }
    } else if !(in_repository && approved.is_some()) {
        // A withdrawal never leaves the record this meeting made behind.
        let was_closed_here = store
            .list_task_completions(&view.draft.cycle)
            .ok()
            .is_some_and(|list| {
                list.iter().any(|c| {
                    c.task_key == p.target
                        && c.closed_by_meeting.as_deref() == Some(view.draft.date.as_str())
                })
            });
        if was_closed_here {
            let undone = if in_repository {
                store
                    .delete_task_completion(&view.draft.cycle, &p.target)
                    .map(drop)
            } else {
                store.set_task_done(&view.draft.cycle, &p.target, false, None, now)
            };
            if let Err(e) = undone {
                tracing::warn!(error = %e, "could not reopen the task");
            }
        }
    }
    Ok(view)
}

/// Adds a status change by hand; it waits for approval like the others.
#[tauri::command]
pub fn add_status_proposal(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
    target: String,
    status: ProposedStatus,
    comment: Option<String>,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let people = state.with_store(|s| ReportPeople::load(s, &meeting_id))?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |_, _| {
            add_proposal_with_participants(&repos, &people, &dir, &target, status, comment)
        })
    });
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn render_report(
    state: State<'_, AppState>,
    meeting_id: String,
    variant: String,
) -> IpcResult<String> {
    let dir = meeting_dir(&state, &meeting_id)?;
    if variant == "neutral" {
        let snap = state
            .with_store_ipc(|s| crate::local_export::collect_export_snapshot(s, &meeting_id))?;
        return crate::local_export::render_neutral_summary_markdown_from_snapshot(&snap, &dir);
    }
    let repos = state.cycle_repos();
    let people = state.with_store(|s| ReportPeople::load(s, &meeting_id))?;
    let skip_tasks = state.with_store(|s| s.meeting_skip_tasks(&meeting_id))?;
    render_variant_with_participants(&repos, &people, &dir, &variant, skip_tasks)
}

#[tauri::command]
pub fn save_report_markdown(
    state: State<'_, AppState>,
    meeting_id: String,
    markdown: String,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state
        .with_store_ipc(|s| {
            guarded(s, &meeting_id, |_, people| {
                save_report_markdown_with_participants(&repos, people, &dir, &markdown)
            })
        })
        .and_then(|v| with_lock(&state, &meeting_id, v));
    // The answer carries the view and nothing else shows the report text, so the other views
    // are not told (no `draft-changed` for every autosave); the local export still follows.
    if view.is_ok() {
        if let Err(e) = crate::local_export::auto_export_if_enabled(&state, &meeting_id) {
            tracing::warn!(meeting = %meeting_id, error = %e, "automatic local markdown export failed");
        }
    }
    view
}

/// Drops the hand-edited report: the report is generated from the draft again.
#[tauri::command]
pub fn reset_report_markdown(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |_, people| {
            reset_report_markdown_with_participants(&repos, people, &dir)
        })
    });
    after(&app, &meeting_id, view)
}

#[tauri::command]
pub fn save_neutral_summary(
    state: State<'_, AppState>,
    meeting_id: String,
    markdown: String,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    // Like `save_report_markdown`: no `draft-changed` for every autosave. The neutral summary
    // is not part of the automatic local export.
    state
        .with_store_ipc(|s| {
            guarded(s, &meeting_id, |_, people| {
                save_neutral_summary_with_participants(&repos, people, &dir, &markdown)
            })
        })
        .and_then(|v| with_lock(&state, &meeting_id, v))
}

/// Drops the hand-edited neutral summary.
#[tauri::command]
pub fn reset_neutral_summary(
    app: AppHandle,
    state: State<'_, AppState>,
    meeting_id: String,
) -> IpcResult<DraftView> {
    let dir = meeting_dir(&state, &meeting_id)?;
    let repos = state.cycle_repos();
    let view = state.with_store_ipc(|s| {
        guarded(s, &meeting_id, |_, people| {
            reset_neutral_summary_with_participants(&repos, people, &dir)
        })
    });
    after(&app, &meeting_id, view)
}

// ----- tests -------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cycles::tests::Lab;
    use crate::cycles::{
        get_cycle, save_cycle, save_template, CycleParticipantDto, TemplateDto, TemplateSectionDto,
    };
    use cycle_store::CertaintyLevel;
    use std::fs;

    const FIXTURE: &str = include_str!("../../../worker/tests/fixtures/meeting.valid.json");

    #[test]
    fn descriptions_and_confidence_cross_ipc() {
        let mut d = Draft::from_json_str(FIXTURE).unwrap();
        let item = serde_json::to_value(ItemDto::from(&d.items[0])).unwrap();
        assert!(item["details"].is_null());
        d.items[0].details = Some("Two pieces.".into());
        let item = serde_json::to_value(ItemDto::from(&d.items[0])).unwrap();
        assert_eq!(item["details"], "Two pieces.");

        let mut proposal = StatusProposal {
            id: "s1".into(),
            target: "#12".into(),
            status: ProposedStatus::Done,
            reason: "done".into(),
            comment: None,
            source: None,
            decision: Decision::Proposed,
            edited: false,
            confidence: None,
            auto_approved: false,
        };
        let dto = serde_json::to_value(StatusProposalDto::from(&proposal)).unwrap();
        assert!(dto["confidence"].is_null());
        assert_eq!(dto["autoApproved"], false);
        proposal.confidence = Some(94);
        proposal.auto_approved = true;
        let dto = serde_json::to_value(StatusProposalDto::from(&proposal)).unwrap();
        assert_eq!(dto["confidence"], 94);
        assert_eq!(dto["autoApproved"], true);

        let patch: ItemPatchDto = serde_json::from_str(r#"{"details":null}"#).unwrap();
        assert_eq!(patch.details, Some(None));
        let patch: ItemPatchDto = serde_json::from_str("{}").unwrap();
        assert_eq!(patch.details, None);
    }

    /// A lab whose cycle is TEAM (as in the fixture) with participant `alex` and a template.
    fn lab_with_draft() -> (Lab, std::path::PathBuf) {
        let lab = Lab::new();
        cycles::create_cycle(lab.repos(), &lab.settings.cycle_repos[0], "TEAM", "Team").unwrap();
        let mut dto = get_cycle(lab.repos(), "TEAM").unwrap().cycle;
        dto.participants = vec![
            CycleParticipantDto {
                id: "alex".into(),
                name: "Alex Example".into(),
                github: None,
                discord: None,
            },
            CycleParticipantDto {
                id: "sam".into(),
                name: "Sam Sample".into(),
                github: None,
                discord: None,
            },
        ];
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        save_template(
            lab.repos(),
            "TEAM",
            &TemplateDto {
                name: "weekly".into(),
                sections: vec![TemplateSectionDto {
                    id: "hardware".into(),
                    title: "Hardware".into(),
                    description: String::new(),
                }],
                body: "# {title}\n\n{section:hardware}\n".into(),
            },
        )
        .unwrap();
        lab.meeting("20261116-100000", Some("TEAM"));
        let dir = lab.dir.path().join("recordings").join("20261116-100000");
        fs::create_dir_all(dir.join("work")).unwrap();
        fs::write(dir.join("work").join("draft.json"), FIXTURE).unwrap();
        (lab, dir)
    }

    fn id_order(v: &DraftView) -> Vec<&str> {
        v.draft.items.iter().map(|i| i.id.as_str()).collect()
    }

    #[test]
    fn there_is_no_draft_before_reduce_has_run() {
        let lab = Lab::new();
        let dir = lab.dir.path().join("m");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_view(lab.repos(), &dir).unwrap_err().code, "no_draft");
        assert_eq!(
            update_item(lab.repos(), &dir, "i001", ItemPatchDto::default())
                .unwrap_err()
                .code,
            "no_draft"
        );
        assert_eq!(
            render_variant(lab.repos(), &dir, "markdown")
                .unwrap_err()
                .code,
            "no_draft"
        );
        assert_eq!(
            accept_new(lab.repos(), &dir).unwrap_err().code,
            "no_new_draft"
        );
    }

    #[test]
    fn the_view_has_the_draft_the_report_the_participants_and_the_flags() {
        let (lab, dir) = lab_with_draft();
        let v = load_view(lab.repos(), &dir).unwrap();
        assert_eq!(v.draft.cycle, "TEAM");
        assert_eq!(v.draft.items.len(), 2);
        assert_eq!(v.draft.sections[0].id, "hardware");
        assert!(!v.draft.items[0].source.as_ref().unwrap().quote.is_empty());
        assert_eq!(v.participants.len(), 2);
        assert_eq!(
            v.participants[0],
            DraftParticipant {
                id: "alex".into(),
                name: "Alex Example".into()
            }
        );
        assert!(!v.has_new_draft);
        assert!(!v.transcript_present);
        assert_eq!(v.report_warning, None);
        // Rendered with the cycle's template layout: the task shows the assignee's name.
        assert!(v
            .report_markdown
            .contains("Prepare the monitor mount design"));
        assert!(v.report_markdown.contains("Alex Example"));
        assert!(v.report_markdown.contains("Summary"));

        fs::write(dir.join("work").join("transcript.json"), "{}").unwrap();
        fs::write(dir.join("work").join("draft.new.json"), FIXTURE).unwrap();
        let v = load_view(lab.repos(), &dir).unwrap();
        assert!(v.has_new_draft && v.transcript_present);

        let json = serde_json::to_value(&v).unwrap();
        assert_eq!(json["draft"]["meetingId"], "20261116-100000");
        assert_eq!(json["draft"]["items"][0]["relatesTo"], "#12");
        assert_eq!(json["draft"]["items"][0]["source"]["tStartMs"], 754000);
        assert_eq!(json["draft"]["items"][0]["source"]["match"], 1.0);
        assert_eq!(json["draft"]["items"][0]["certainty"]["due"], "inferred");
        assert_eq!(json["draft"]["items"][0]["type"], "task");
        assert_eq!(json["draft"]["warnings"][0]["code"], "quote_unverified");
        assert_eq!(json["hasNewDraft"], true);
    }

    #[test]
    fn the_report_is_localized_by_the_language_of_the_draft() {
        let (lab, dir) = lab_with_draft();
        let path = dir.join("work").join("draft.json");
        let mut value: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        value["language"] = "pl".into();
        value["mode"] = "fixed".into();
        value["sections"] = serde_json::json!([]);
        value["items"][0]["section"] = serde_json::Value::Null;
        fs::write(&path, value.to_string()).unwrap();
        let v = load_view(lab.repos(), &dir).unwrap();
        // The built-in default template in Polish uses the Polish headings.
        assert!(
            v.report_markdown.contains("Zadania"),
            "{}",
            v.report_markdown
        );
        assert!(
            v.report_markdown.contains("Spotkanie"),
            "{}",
            v.report_markdown
        );
    }

    #[test]
    fn a_template_that_cannot_render_falls_back_with_a_warning() {
        let (lab, dir) = lab_with_draft();
        let tpl = lab
            .dir
            .path()
            .join(cycles::DEFAULT_REPO_DIR)
            .join("cycles/TEAM/templates/default.md");
        fs::write(&tpl, "# {title}\n{nonsense}\n").unwrap();
        // The draft's template resolves to the cycle default.
        let v = load_view(lab.repos(), &dir).unwrap();
        assert!(v.report_warning.as_deref().unwrap().contains("default"));
        assert!(v
            .report_markdown
            .contains("Prepare the monitor mount design"));

        // Without the cycle in any repository the built-in layout is used and ids stay raw.
        let v = load_view(&[], &dir).unwrap();
        assert!(v.participants.is_empty());
        assert!(v
            .report_markdown
            .contains("Prepare the monitor mount design"));
    }

    #[test]
    fn editing_an_item_saves_it_marks_it_and_returns_the_new_view() {
        let (lab, dir) = lab_with_draft();
        let v = update_item_checked(
            lab.repos(),
            &dir,
            "i001",
            ItemPatchDto {
                text: Some("  Prepare the mount  ".into()),
                assignee: Some(Some("sam".into())),
                due: Some(None),
                ..ItemPatchDto::default()
            },
        )
        .unwrap();
        let item = &v.draft.items[0];
        assert_eq!(item.text, "Prepare the mount");
        assert_eq!(item.assignee.as_deref(), Some("sam"));
        assert_eq!(item.due, None);
        assert!(item.edited);
        assert_eq!(item.certainty.assignee, CertaintyLevel::Stated);
        assert_eq!(item.certainty.due, CertaintyLevel::Unknown);
        assert!(v.report_markdown.contains("Sam Sample"));
        // It is on disk.
        let again = load_view(lab.repos(), &dir).unwrap();
        assert_eq!(again.draft.items[0].text, "Prepare the mount");

        // Failures change nothing.
        for bad in [
            ItemPatchDto {
                text: Some(" ".into()),
                ..Default::default()
            },
            ItemPatchDto {
                due: Some(Some("tomorrow".into())),
                ..Default::default()
            },
            ItemPatchDto {
                assignee: Some(Some("ghost".into())),
                ..Default::default()
            },
        ] {
            assert_eq!(
                update_item_checked(lab.repos(), &dir, "i001", bad)
                    .unwrap_err()
                    .code,
                "invalid"
            );
        }
        assert_eq!(
            update_item_checked(lab.repos(), &dir, "nope", ItemPatchDto::default())
                .unwrap_err()
                .code,
            "not_found"
        );
        assert_eq!(load_view(lab.repos(), &dir).unwrap(), again);
    }

    #[test]
    fn the_patch_tells_an_absent_field_from_a_cleared_one() {
        let p: ItemPatchDto = serde_json::from_str(r#"{"text":"x"}"#).unwrap();
        assert_eq!((p.assignee, p.due), (None, None));
        let p: ItemPatchDto =
            serde_json::from_str(r#"{"assignee":null,"due":"2026-12-01"}"#).unwrap();
        assert_eq!(p.assignee, Some(None));
        assert_eq!(p.due, Some(Some("2026-12-01".into())));
    }

    #[test]
    fn items_move_between_sections_and_order() {
        let (lab, dir) = lab_with_draft();
        // i002 has no section; move it into `hardware`, before i001.
        let v = move_item(lab.repos(), &dir, "i002", Some("hardware"), Some("i001")).unwrap();
        assert_eq!(id_order(&v), ["i002", "i001"]);
        assert_eq!(v.draft.items[0].section.as_deref(), Some("hardware"));
        assert!(v.draft.items[0].edited);
        // Out of every section, last.
        let v = move_item(lab.repos(), &dir, "i002", None, None).unwrap();
        assert_eq!(id_order(&v), ["i001", "i002"]);
        assert_eq!(v.draft.items[1].section, None);
        for (item, section, before, code) in [
            ("i001", Some("ghost"), None, "not_found"),
            ("ghost", None, None, "not_found"),
            ("i001", Some("hardware"), Some("i001"), "invalid"),
            ("i001", Some("hardware"), Some("i002"), "invalid"),
        ] {
            assert_eq!(
                move_item(lab.repos(), &dir, item, section, before)
                    .unwrap_err()
                    .code,
                code
            );
        }
    }

    #[test]
    fn items_are_added_and_deleted() {
        let (lab, dir) = lab_with_draft();
        let v = add_item(
            lab.repos(),
            &dir,
            NewItemDto {
                item_type: ItemType::Task,
                text: "Order the battery".into(),
                assignee: Some("alex".into()),
                assignees: Vec::new(),
                assign_everyone: false,
                due: Some("2026-12-01".into()),
                section: Some("hardware".into()),
            },
        )
        .unwrap();
        let added = v.draft.items.last().unwrap();
        assert_eq!(added.id, "u001");
        assert!(added.edited && added.source.is_none());
        assert_eq!(added.certainty.assignee, CertaintyLevel::Stated);
        assert!(v.report_markdown.contains("Order the battery"));

        let bad = |item: NewItemDto| add_item(lab.repos(), &dir, item).unwrap_err().code;
        let base = NewItemDto {
            item_type: ItemType::Note,
            text: "x".into(),
            assignee: None,
            assignees: Vec::new(),
            assign_everyone: false,
            due: None,
            section: None,
        };
        assert_eq!(
            bad(NewItemDto {
                text: "".into(),
                ..base.clone()
            }),
            "invalid"
        );
        assert_eq!(
            bad(NewItemDto {
                assignee: Some("ghost".into()),
                ..base.clone()
            }),
            "invalid"
        );
        assert_eq!(
            bad(NewItemDto {
                due: Some("soon".into()),
                ..base.clone()
            }),
            "invalid"
        );
        assert_eq!(
            bad(NewItemDto {
                section: Some("ghost".into()),
                ..base
            }),
            "not_found"
        );

        let v = delete_item(lab.repos(), &dir, "i001").unwrap();
        assert_eq!(v.draft.items.len(), 2);
        assert!(!v
            .report_markdown
            .contains("Prepare the monitor mount design"));
        assert_eq!(
            delete_item(lab.repos(), &dir, "i001").unwrap_err().code,
            "not_found"
        );
    }

    #[test]
    fn sections_are_renamed_added_removed_and_reordered() {
        let (lab, dir) = lab_with_draft();
        let v = set_sections(
            lab.repos(),
            &dir,
            vec![
                SectionDto {
                    id: String::new(),
                    title: "Open questions".into(),
                    description: String::new(),
                },
                SectionDto {
                    id: "hardware".into(),
                    title: "Mechanics".into(),
                    description: "x".into(),
                },
                SectionDto {
                    id: String::new(),
                    title: "Open questions".into(),
                    description: String::new(),
                },
            ],
        )
        .unwrap();
        let ids: Vec<&str> = v.draft.sections.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["open-questions", "hardware", "open-questions-2"]);
        assert_eq!(v.draft.sections[1].title, "Mechanics");
        assert_eq!(v.draft.items[0].section.as_deref(), Some("hardware"));

        // Removing a section frees its items (and marks them).
        let v = set_sections(
            lab.repos(),
            &dir,
            vec![SectionDto {
                id: "open-questions".into(),
                title: "Q".into(),
                description: String::new(),
            }],
        )
        .unwrap();
        assert_eq!(v.draft.items[0].section, None);
        assert!(v.draft.items[0].edited);

        for sections in [
            vec![SectionDto {
                id: "A B".into(),
                title: "x".into(),
                description: String::new(),
            }],
            vec![SectionDto {
                id: "a".into(),
                title: " ".into(),
                description: String::new(),
            }],
            vec![
                SectionDto {
                    id: "a".into(),
                    title: "x".into(),
                    description: String::new(),
                },
                SectionDto {
                    id: "a".into(),
                    title: "y".into(),
                    description: String::new(),
                },
            ],
        ] {
            assert_eq!(
                set_sections(lab.repos(), &dir, sections).unwrap_err().code,
                "invalid"
            );
        }
    }

    #[test]
    fn the_mode_changes_without_touching_any_item() {
        let (lab, dir) = lab_with_draft();
        let id = "20261116-100000";
        let before = load_view(lab.repos(), &dir).unwrap();

        let v = change_report_mode(
            lab.repos(),
            &lab.store,
            id,
            &dir,
            "template",
            Some("weekly".into()),
            None,
        )
        .unwrap();
        assert_eq!(v.draft.mode, ReportMode::Template);
        assert_eq!(v.draft.template.as_deref(), Some("weekly"));
        assert_eq!(v.draft.items, before.draft.items);
        assert_eq!(v.draft.sections, before.draft.sections);
        let stored = lab.store.get_report_settings(id).unwrap().unwrap();
        assert_eq!(stored.report_mode.as_deref(), Some("template"));
        assert_eq!(stored.report_template.as_deref(), Some("weekly"));
        // The cycle is kept.
        assert_eq!(stored.cycle_id.as_deref(), Some("TEAM"));

        let v = change_report_mode(lab.repos(), &lab.store, id, &dir, "fixed", None, None).unwrap();
        assert_eq!(v.draft.mode, ReportMode::Fixed);
        assert_eq!(
            lab.store
                .get_report_settings(id)
                .unwrap()
                .unwrap()
                .report_template,
            None
        );

        // By type: the cycle must define the type; the layout is the mapped template.
        let mut cycle = get_cycle(lab.repos(), "TEAM").unwrap().cycle;
        cycle
            .report
            .by_type
            .insert("budget".into(), "weekly".into());
        assert!(save_cycle(lab.repos(), &lab.store, cycle).unwrap().saved);
        let v = change_report_mode(
            lab.repos(),
            &lab.store,
            id,
            &dir,
            "by-type",
            None,
            Some("budget".into()),
        )
        .unwrap();
        assert_eq!(v.draft.mode, ReportMode::ByType);
        assert_eq!(v.draft.meeting_type.as_deref(), Some("budget"));
        assert_eq!(v.draft.template.as_deref(), Some("weekly"));
        assert_eq!(
            lab.store
                .get_report_settings(id)
                .unwrap()
                .unwrap()
                .meeting_type
                .as_deref(),
            Some("budget")
        );
    }

    #[test]
    fn a_mode_that_does_not_fit_the_cycle_is_refused_and_changes_nothing() {
        let (lab, dir) = lab_with_draft();
        let id = "20261116-100000";
        let before = load_view(lab.repos(), &dir).unwrap();
        let stored = lab.store.get_report_settings(id).unwrap();
        for (mode, template, kind) in [
            ("template", Some("ghost"), None),
            ("by-type", None, None),
            ("by-type", None, Some("ghost")),
            ("freeform", None, None),
        ] {
            let e = change_report_mode(
                lab.repos(),
                &lab.store,
                id,
                &dir,
                mode,
                template.map(String::from),
                kind.map(String::from),
            )
            .unwrap_err();
            assert_eq!(e.code, "report_mode_required", "{mode}");
        }
        assert_eq!(load_view(lab.repos(), &dir).unwrap(), before);
        assert_eq!(lab.store.get_report_settings(id).unwrap(), stored);
    }

    #[test]
    fn a_newer_draft_is_accepted_or_discarded() {
        let (lab, dir) = lab_with_draft();
        update_item(
            lab.repos(),
            &dir,
            "i001",
            ItemPatchDto {
                text: Some("Edited by hand".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(DraftFiles::new(&dir).has_user_edits().unwrap());
        fs::write(dir.join("work").join("draft.new.json"), FIXTURE).unwrap();

        let v = discard_new(lab.repos(), &dir).unwrap();
        assert!(!v.has_new_draft);
        assert_eq!(v.draft.items[0].text, "Edited by hand");
        assert!(!dir.join("work").join("draft.new.json").exists());

        fs::write(dir.join("work").join("draft.new.json"), FIXTURE).unwrap();
        let v = accept_new(lab.repos(), &dir).unwrap();
        assert!(!v.has_new_draft);
        assert_eq!(v.draft.items[0].text, "Prepare the monitor mount design");
        assert_eq!(
            accept_new(lab.repos(), &dir).unwrap_err().code,
            "no_new_draft"
        );
    }

    #[test]
    fn variants_render_checkboxes_or_plain_bullets() {
        let (lab, dir) = lab_with_draft();
        let md = render_variant(lab.repos(), &dir, "markdown").unwrap();
        let chat = render_variant(lab.repos(), &dir, "chat").unwrap();
        assert!(
            md.contains("- [ ] Prepare the monitor mount design"),
            "{md}"
        );
        assert!(!chat.contains("[ ]"), "{chat}");
        assert!(chat.contains("Prepare the monitor mount design"));
        assert_eq!(
            render_variant(lab.repos(), &dir, "html").unwrap_err().code,
            "invalid"
        );
    }

    #[test]
    fn the_draft_cannot_be_edited_while_extract_or_reduce_runs() {
        let (lab, _dir) = lab_with_draft();
        let names: Vec<&str> = queue::STAGES.iter().map(|s| s.as_str()).collect();
        // No job: nothing runs.
        ensure_draft_idle(&lab.store, "m1").unwrap();
        lab.meeting("m1", Some("TEAM"));
        ensure_draft_idle(&lab.store, "m1").unwrap();
        lab.store.create_job("m1", &names, "{}", 1).unwrap();
        ensure_draft_idle(&lab.store, "m1").unwrap();

        for running in ["extract", "reduce"] {
            lab.store
                .set_stage_status("m1", running, store::StageStatus::Running, None, 2)
                .unwrap();
            let e = ensure_draft_idle(&lab.store, "m1").unwrap_err();
            assert_eq!(e.code, "busy", "{running}");
            lab.store
                .set_stage_status("m1", running, store::StageStatus::Done, None, 3)
                .unwrap();
            ensure_draft_idle(&lab.store, "m1").unwrap();
        }
        // Other stages running (the speaker stage, for instance) do not block the editor.
        lab.store
            .set_stage_status("m1", "speaker_id", store::StageStatus::Running, None, 4)
            .unwrap();
        ensure_draft_idle(&lab.store, "m1").unwrap();
    }

    #[test]
    fn a_broken_draft_file_is_reported_not_overwritten() {
        let (lab, dir) = lab_with_draft();
        let path = dir.join("work").join("draft.json");
        fs::write(&path, r#"{"version":1}"#).unwrap();
        assert_eq!(
            load_view(lab.repos(), &dir).unwrap_err().code,
            "draft_invalid"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"version":1}"#);
    }

    #[test]
    fn update_item_checked_and_add_item_validate_multi_assignees_and_allow_everyone() {
        let (lab, dir) = lab_with_draft();
        let item_id = load_view(lab.repos(), &dir).unwrap().draft.items[0]
            .id
            .clone();

        // Unknown second assignee is rejected on update_item_checked.
        let err = update_item_checked(
            lab.repos(),
            &dir,
            &item_id,
            ItemPatchDto {
                assignees: Some(vec!["alex".into(), "ghost".into()]),
                ..ItemPatchDto::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid");

        // Valid multi-assignee update succeeds.
        let view = update_item_checked(
            lab.repos(),
            &dir,
            &item_id,
            ItemPatchDto {
                assignees: Some(vec!["alex".into(), "sam".into()]),
                assign_everyone: Some(false),
                ..ItemPatchDto::default()
            },
        )
        .unwrap();
        let updated = view.draft.items.iter().find(|i| i.id == item_id).unwrap();
        assert_eq!(updated.assignee.as_deref(), Some("alex"));
        assert_eq!(updated.assignees, vec!["alex", "sam"]);
        assert!(!updated.assign_everyone);

        // Unknown assignee in add_item is rejected.
        let err = add_item(
            lab.repos(),
            &dir,
            NewItemDto {
                item_type: ItemType::Task,
                text: "Check telemetry".into(),
                assignee: None,
                assignees: vec!["ghost".into()],
                assign_everyone: false,
                due: None,
                section: None,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid");

        // Adding a task assigned to everyone succeeds.
        let view = add_item(
            lab.repos(),
            &dir,
            NewItemDto {
                item_type: ItemType::Task,
                text: "Team retro".into(),
                assignee: None,
                assignees: vec![],
                assign_everyone: true,
                due: None,
                section: None,
            },
        )
        .unwrap();
        let added = view
            .draft
            .items
            .iter()
            .find(|i| i.text == "Team retro")
            .unwrap();
        assert!(added.assign_everyone);
    }

    #[test]
    fn accepting_a_new_draft_rekeys_ticks_of_matching_tasks() {
        let (lab, dir) = lab_with_draft();
        let draft = DraftFiles::new(&dir).load().unwrap();
        let mid = draft.meeting_id.clone();
        let cycle = draft.cycle.clone();
        let new_path = dir.join("work").join("draft.new.json");
        let task_id = draft
            .items
            .iter()
            .find(|i| i.item_type == ItemType::Task)
            .unwrap()
            .id
            .clone();

        // The new draft has the same task under another id, next to a task that is new.
        let renumbered = || {
            let mut value = draft.to_value();
            let items = value["items"].as_array_mut().unwrap();
            let mut fresh = items
                .iter()
                .find(|i| i["id"] == task_id.as_str())
                .unwrap()
                .clone();
            for i in items.iter_mut().filter(|i| i["id"] == task_id.as_str()) {
                i["id"] = "i050".into();
            }
            fresh["id"] = task_id.as_str().into();
            fresh["text"] = "A brand new task".into();
            items.push(fresh);
            serde_json::to_vec(&value).unwrap()
        };
        let seed = |at: i64| {
            lab.store
                .set_task_done(
                    &cycle,
                    &cycle_store::draft_key(&mid, &task_id),
                    true,
                    None,
                    at,
                )
                .unwrap();
            lab.store
                .set_task_done(&cycle, "draft:other/i001", true, None, at)
                .unwrap();
        };
        let rows = || {
            let mut rows: Vec<(String, i64)> = lab
                .store
                .list_task_completion_rows(&cycle)
                .unwrap()
                .into_iter()
                .map(|c| (c.task_key, c.updated_unix_ms))
                .collect();
            rows.sort();
            rows
        };
        let accept = |dir: &Path| {
            let old = DraftFiles::new(dir).load().ok();
            let view = accept_new(lab.repos(), dir).unwrap();
            let new = DraftFiles::new(dir).load().unwrap();
            assert_eq!(new.meeting_id, view.draft.meeting_id);
            remap_unpublished_draft_ticks(lab.repos(), old.as_ref(), &new, |c, p, m| {
                lab.store
                    .remap_task_completions(c, p, m)
                    .map_err(Into::into)
            });
        };

        // Case 1: not yet published in the repo -> the tick follows its task to the new id and
        // keeps its time; the new task starts open; other meetings are untouched.
        fs::write(&new_path, renumbered()).unwrap();
        seed(10);
        accept(&dir);
        assert_eq!(
            rows(),
            [
                (cycle_store::draft_key(&mid, "i050"), 10),
                ("draft:other/i001".to_string(), 10),
            ]
        );

        // Case 2: already published in the repo (meeting.json present) -> ticks stay as they are.
        let published = lab.repo().meetings_dir(&cycle).unwrap().join(&draft.date);
        fs::create_dir_all(&published).unwrap();
        fs::write(
            published.join("meeting.json"),
            serde_json::to_vec(&draft.to_value()).unwrap(),
        )
        .unwrap();
        fs::write(&new_path, serde_json::to_vec(&draft.to_value()).unwrap()).unwrap();
        seed(20);
        accept(&dir);
        assert_eq!(
            rows(),
            [
                (cycle_store::draft_key(&mid, &task_id), 20),
                (cycle_store::draft_key(&mid, "i050"), 10),
                ("draft:other/i001".to_string(), 20),
            ]
        );
    }

    #[test]
    fn deleting_a_draft_item_clears_its_tick_so_a_reused_id_starts_open() {
        let (lab, dir) = lab_with_draft();
        let added = add_item(
            lab.repos(),
            &dir,
            NewItemDto {
                item_type: ItemType::Task,
                text: "First manual task".into(),
                assignee: Some("alex".into()),
                assignees: vec![],
                assign_everyone: false,
                due: None,
                section: None,
            },
        )
        .unwrap();
        let mid = added.draft.meeting_id.clone();
        let cycle = added.draft.cycle.clone();
        let u001 = added
            .draft
            .items
            .iter()
            .find(|i| i.text == "First manual task")
            .unwrap()
            .id
            .clone();
        assert_eq!(u001, "u001");

        // Tick u001 done locally.
        let key = cycle_store::draft_key(&mid, &u001);
        lab.store
            .set_task_done(&cycle, &key, true, None, 10)
            .unwrap();

        // Delete u001 and clear its completion row (as delete_draft_item does).
        let after_del = delete_item(lab.repos(), &dir, &u001).unwrap();
        forget_deleted_item_tick(
            &after_del.draft.cycle,
            &after_del.draft.meeting_id,
            &u001,
            |c, k| lab.store.delete_task_completion(c, k).map_err(Into::into),
        );

        // Add a new task: add_item reuses u001, and it must be open in the briefing.
        let readded = add_item(
            lab.repos(),
            &dir,
            NewItemDto {
                item_type: ItemType::Task,
                text: "Replacement manual task".into(),
                assignee: Some("alex".into()),
                assignees: vec![],
                assign_everyone: false,
                due: None,
                section: None,
            },
        )
        .unwrap();
        let reused = readded
            .draft
            .items
            .iter()
            .find(|i| i.text == "Replacement manual task")
            .unwrap();
        assert_eq!(reused.id, "u001");

        let loaded_draft = DraftFiles::new(&dir).load().unwrap();
        let repos = lab.repos().to_vec();
        let source = crate::briefing::CycleStoreSource::new(move || repos.clone());
        let mut briefing = crate::briefing::build_briefing_with(
            &source,
            lab.repos(),
            &cycle,
            false,
            1_794_000_000_000,
            crate::briefing::LocalDrafts::Loaded(&[loaded_draft]),
        )
        .unwrap();
        let completions = lab.store.list_task_completion_rows(&cycle).unwrap();
        crate::briefing::apply_task_completions(&mut briefing, &completions, None);

        let open_ids: Vec<&str> = briefing
            .groups
            .iter()
            .flat_map(|g| g.tasks.iter().map(|t| t.id.as_str()))
            .collect();
        assert!(
            open_ids.contains(&key.as_str()),
            "reused u001 should be open, open={open_ids:?}"
        );
        assert!(
            !briefing.done.iter().any(|t| t.id == key),
            "reused u001 must not inherit the deleted item's completion"
        );
    }

    #[test]
    fn store_participants_resolve_across_load_render_edit_and_discard() {
        let (lab, dir) = lab_with_draft();
        // Add a store-only participant assigned on an item, plus an unrelated one from another project.
        lab.store
            .create_participant("pelena", "Elena Guest", 100)
            .unwrap();
        lab.store
            .create_participant_in(Some("OTHER"), "OTHER:other", "Other Project Person", 101)
            .unwrap();
        let assigned_store_p = lab.store.get_participant("pelena").unwrap().unwrap();
        let unrelated_p = lab.store.get_participant("OTHER:other").unwrap().unwrap();

        // Point item i001 to the store-only participant id (without a cycle repo).
        let files = DraftFiles::new(&dir);
        files
            .edit(|d| {
                d.items[0].assignee = Some(assigned_store_p.id.clone());
                d.items[0].assignees = vec![assigned_store_p.id.clone()];
                Ok(())
            })
            .unwrap();

        let people = ReportPeople::load(&lab.store, "20261116-100000").unwrap();
        let view = load_view_with_store(&[], &lab.store, &dir).unwrap();
        assert!(
            view.report_markdown.contains("Elena Guest"),
            "report should resolve store-only participant: {}",
            view.report_markdown
        );
        assert!(
            !view.report_markdown.contains(&assigned_store_p.id),
            "report must not leak raw store id"
        );
        // DraftView.participants must include the referenced store participant, NOT unrelated people.
        assert!(view
            .participants
            .iter()
            .any(|p| p.id == assigned_store_p.id && p.name == "Elena Guest"));
        assert!(
            !view.participants.iter().any(|p| p.id == unrelated_p.id),
            "unrelated store participants must not pollute DraftView.participants"
        );

        let chat = render_variant_with_store(&[], &lab.store, &dir, "chat").unwrap();
        assert!(chat.contains("Elena Guest"));
        assert!(!chat.contains(&assigned_store_p.id));

        // Mutating via update_item_with_participants must preserve resolved names.
        let edited = update_item_with_participants(
            &[],
            &people,
            &dir,
            &view.draft.items[0].id,
            ItemPatchDto {
                text: Some("Updated task text".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(edited.report_markdown.contains("Elena Guest"));
        assert!(!edited.report_markdown.contains(&assigned_store_p.id));

        // Discarding a new draft must also preserve resolved names.
        fs::write(dir.join("work").join("draft.new.json"), FIXTURE).unwrap();
        let discarded = discard_new_with_participants(&[], &people, &dir).unwrap();
        assert!(discarded.report_markdown.contains("Elena Guest"));
        assert!(!discarded.report_markdown.contains(&assigned_store_p.id));
    }

    #[test]
    fn report_header_leaves_out_unrelated_voice_profiles() {
        let (lab, dir) = lab_with_draft();
        save_template(
            lab.repos(),
            "TEAM",
            &TemplateDto {
                name: "weekly".into(),
                sections: Vec::new(),
                body: "{participants}\n\n{tasks}\n".into(),
            },
        )
        .unwrap();
        lab.store
            .create_participant("p-test", "ddddd", 100)
            .unwrap();
        lab.store
            .create_participant_in(Some("OTHER"), "OTHER:x", "Elsewhere Person", 101)
            .unwrap();
        lab.store
            .create_participant("p-guest", "Elena Guest", 102)
            .unwrap();
        DraftFiles::new(&dir)
            .edit(|d| {
                d.items[0].assignee = Some("p-guest".into());
                d.items[0].assignees = vec!["p-guest".into()];
                Ok(())
            })
            .unwrap();

        let people = ReportPeople::load(&lab.store, "20261116-100000").unwrap();
        let draft = DraftFiles::new(&dir).load().unwrap();
        let located = cycles::locate(lab.repos(), "TEAM").unwrap();
        let preview = load_view_with_participants(lab.repos(), &people, &dir)
            .unwrap()
            .report_markdown;
        let export = render_variant_with_store(lab.repos(), &lab.store, &dir, "chat").unwrap();
        let publish = render(located.as_ref(), &people, None, &draft, Variant::Markdown)
            .unwrap()
            .0;
        for text in [preview, export, publish] {
            for name in ["Alex Example", "Sam Sample", "Elena Guest"] {
                assert!(text.contains(name), "{name} is missing: {text}");
            }
            assert!(!text.contains("ddddd"), "{text}");
            assert!(!text.contains("Elsewhere Person"), "{text}");
        }
    }

    fn detected_voice(id: &str) -> store::VoiceRow {
        let (track, label) = id.split_once(':').unwrap();
        store::VoiceRow {
            voice_id: id.into(),
            track: track.into(),
            label: label.into(),
            embedding: Vec::new(),
            speech_ms: 5_000,
            decision: store::VoiceDecision::Unknown,
            score: None,
            matched_participant: None,
            assigned_participant: None,
            confirmed: false,
            auto_confirmed: false,
            merged_into: None,
        }
    }

    #[test]
    fn report_header_lists_the_people_detected_in_the_meeting() {
        const MEETING: &str = "20261116-100000";
        let (lab, dir) = lab_with_draft();
        save_template(
            lab.repos(),
            "TEAM",
            &TemplateDto {
                name: "weekly".into(),
                sections: Vec::new(),
                body: "{participants}\n\n{tasks}\n".into(),
            },
        )
        .unwrap();
        for (i, (id, name)) in [("p-ola", "Ola"), ("p-me", "Radek"), ("p-test", "ddddd")]
            .into_iter()
            .enumerate()
        {
            lab.store.create_participant(id, name, i as i64).unwrap();
        }
        // `alex` has a task and says nothing.
        DraftFiles::new(&dir)
            .edit(|d| {
                d.template = Some("weekly".into());
                d.items[0].item_type = ItemType::Task;
                d.items[0].assignee = Some("alex".into());
                d.items[0].assignees = vec!["alex".into()];
                Ok(())
            })
            .unwrap();
        fs::write(
            dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": MEETING,
                "language": "en",
                "speakers": [
                    { "id": "user", "label": "You", "kind": "user" },
                    { "id": "sys:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "sys" }
                ],
                "segments": [
                    { "id": 0, "track": "sys", "speaker": "sys:SPEAKER_00", "start_ms": 0, "end_ms": 900, "text": "Hi", "words": [] },
                    { "id": 1, "track": "mic", "speaker": "user", "start_ms": 1000, "end_ms": 1900, "text": "Hello", "words": [] }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let located = cycles::locate(lab.repos(), "TEAM").unwrap();
        // The header of the view, the chat variant and the publish render.
        let headers = || {
            let people = ReportPeople::load(&lab.store, MEETING).unwrap();
            let view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
            let chat = render_variant_with_store(lab.repos(), &lab.store, &dir, "chat").unwrap();
            let publish = render(
                located.as_ref(),
                &people,
                read_transcript(&dir).as_ref(),
                &DraftFiles::new(&dir).load().unwrap(),
                Variant::Markdown,
            )
            .unwrap()
            .0;
            let texts = [view.report_markdown.clone(), chat, publish];
            let first: Vec<String> = texts
                .iter()
                .map(|t| t.lines().next().unwrap_or_default().to_string())
                .collect();
            for text in &texts {
                assert!(text.contains("@Alex Example"), "{text}");
            }
            assert!(first.iter().all(|h| h == &first[0]), "{first:?}");
            (view, first[0].clone())
        };
        lab.store
            .put_meeting_voices(MEETING, &[detected_voice("sys:SPEAKER_00")])
            .unwrap();
        let set_voice = |assigned: Option<&str>| {
            queue::voices::assign_voice(&lab.store, MEETING, "sys:SPEAKER_00", assigned, 1)
                .unwrap();
        };

        let (view, header) = headers();
        assert_eq!(header, "Speaker 1");
        assert_eq!(view.header_people, ["Speaker 1"]);
        assert!(view.recorder_unnamed);

        assert!(lab.store.set_owner_participant(Some("p-me")).unwrap());
        set_voice(Some("p-ola"));
        let (view, header) = headers();
        assert_eq!(header, "Ola, Radek");
        assert_eq!(view.header_people, ["Ola", "Radek"]);
        assert!(!view.recorder_unnamed);

        assert!(lab.store.rename_participant("p-ola", "Ola Nowak").unwrap());
        assert_eq!(headers().1, "Ola Nowak, Radek");

        // Undo of the naming.
        set_voice(None);
        assert_eq!(headers().1, "Speaker 1, Radek");

        // The base of a hand edit has the same header, so it does not look like the user's.
        let mine = "# Mine\n\nSomebody else\n";
        let people = ReportPeople::load(&lab.store, MEETING).unwrap();
        save_report_markdown_with_participants(lab.repos(), &people, &dir, mine).unwrap();
        let base = fs::read_to_string(dir.join("work").join(REPORT_GENERATED_FILE)).unwrap();
        assert_eq!(base.lines().next(), Some("Speaker 1, Radek"));

        // The hand-edited report stays as written; the current people are beside it.
        set_voice(Some("p-ola"));
        let view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert_eq!(view.report_markdown, mine);
        assert_eq!(view.header_people, ["Ola Nowak", "Radek"]);
    }

    #[test]
    fn a_fallback_header_never_names_another_projects_participant() {
        let (lab, dir) = lab_with_draft();
        save_template(
            lab.repos(),
            "TEAM",
            &TemplateDto {
                name: "weekly".into(),
                sections: Vec::new(),
                body: "{participants}\n\n{tasks}\n".into(),
            },
        )
        .unwrap();
        // Another project has its own `kim`, and somebody a task points to by store id.
        for (id, name) in [("OTHER:kim", "Kim Secret"), ("OTHER:lee", "Lee Elsewhere")] {
            lab.store
                .create_participant_in(Some("OTHER"), id, name, 100)
                .unwrap();
        }
        DraftFiles::new(&dir)
            .edit(|d| {
                d.template = Some("weekly".into());
                d.items[0].item_type = ItemType::Task;
                d.items[0].assignee = Some("kim".into());
                d.items[0].assignees = vec!["kim".into(), "OTHER:lee".into()];
                Ok(())
            })
            .unwrap();

        let view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        let chat = render_variant_with_store(lab.repos(), &lab.store, &dir, "chat").unwrap();
        let publish = render(
            cycles::locate(lab.repos(), "TEAM").unwrap().as_ref(),
            &ReportPeople::load(&lab.store, "20261116-100000").unwrap(),
            None,
            &DraftFiles::new(&dir).load().unwrap(),
            Variant::Markdown,
        )
        .unwrap()
        .0;
        for text in [&view.report_markdown, &chat, &publish] {
            assert_eq!(
                text.lines().next(),
                Some("Alex Example, Sam Sample"),
                "{text}"
            );
            // The task keeps the assignee of this project and loses the other one.
            assert!(text.contains("@kim"), "{text}");
            for leak in ["Kim Secret", "Lee Elsewhere", "OTHER:"] {
                assert!(!text.contains(leak), "{leak}: {text}");
            }
        }
        assert!(
            !view
                .participants
                .iter()
                .any(|p| p.name == "Kim Secret" || p.name == "Lee Elsewhere"),
            "{:?}",
            view.participants
        );
    }

    #[test]
    fn a_shared_person_is_not_looked_up_by_the_slug_of_their_own_project() {
        let (lab, dir) = lab_with_draft();
        // `alex` of another project, shared with TEAM, where `alex` is somebody else.
        lab.store
            .create_participant_in(Some("OTHER"), "OTHER:alex", "Alex Other", 100)
            .unwrap();
        lab.store
            .add_participant_to_project("OTHER:alex", "TEAM", Some("alex-other"), 101)
            .unwrap();
        DraftFiles::new(&dir)
            .edit(|d| {
                d.items[0].item_type = ItemType::Task;
                d.items[0].assignee = Some("OTHER:alex".into());
                d.items[0].assignees = vec!["OTHER:alex".into()];
                Ok(())
            })
            .unwrap();

        let view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        let chat = render_variant_with_store(lab.repos(), &lab.store, &dir, "chat").unwrap();
        for text in [&view.report_markdown, &chat] {
            assert!(text.contains("@Alex Other"), "{text}");
        }
        assert!(
            view.participants
                .iter()
                .any(|p| p.id == "OTHER:alex" && p.name == "Alex Other"),
            "{:?}",
            view.participants
        );

        // Where the project has no `alex` of its own, the shared person does not become one.
        let mut draft = DraftFiles::new(&dir).load().unwrap();
        draft.items[0].assignee = Some("alex".into());
        draft.items[0].assignees = vec!["alex".into()];
        let shared = lab.store.list_participants().unwrap();
        let shared: Vec<ParticipantInfo> = shared
            .into_iter()
            .filter(|p| p.id == "OTHER:alex")
            .collect();
        assert!(!render_participants(&[], &shared, &draft)
            .iter()
            .any(|p| p.id == "alex"));
        assert!(!view_participants(&[], &shared, &draft)
            .iter()
            .any(|p| p.id == "alex"));
    }

    #[test]
    fn linked_store_participant_resolves_both_store_id_and_cycle_id_with_cycle_priority() {
        let (lab, dir) = lab_with_draft();
        // Give cycle participant `alex` a github handle so we can verify cycle metadata priority.
        let mut dto = get_cycle(lab.repos(), "TEAM").unwrap().cycle;
        dto.participants[0].github = Some("alex-gh".into());
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);

        // Find the store participant linked to `alex` (created by save_cycle) and assign its raw store id.
        let store_people = lab.store.list_participants().unwrap();
        let alex_store = store_people
            .iter()
            .find(|p| p.cycle_participant_id.as_deref() == Some("alex"))
            .expect("save_cycle links alex");
        assert_ne!(alex_store.id, "alex");

        DraftFiles::new(&dir)
            .edit(|d| {
                d.items[0].assignee = Some(alex_store.id.clone());
                d.items[0].assignees = vec![alex_store.id.clone()];
                Ok(())
            })
            .unwrap();

        let people = ReportPeople::load(&lab.store, "20261116-100000").unwrap();
        let view = load_view_with_participants(lab.repos(), &people, &dir).unwrap();
        assert!(
            view.report_markdown.contains("Alex Example"),
            "legacy store id must still resolve to cycle participant name: {}",
            view.report_markdown
        );
        assert!(
            !view.report_markdown.contains(&alex_store.id),
            "raw store id must not leak into report"
        );
        // Verify render_participants inherits github handle from cycle participant for the store id alias.
        let located = cycles::locate(lab.repos(), "TEAM").unwrap();
        let draft = DraftFiles::new(&dir).load().unwrap();
        let resolved =
            render_participants(&participants_of(located.as_ref()), &store_people, &draft);
        let store_alias = resolved
            .iter()
            .find(|p| p.id == alex_store.id)
            .expect("store id alias present");
        assert_eq!(store_alias.github.as_deref(), Some("alex-gh"));
        assert_eq!(store_alias.name, "Alex Example");

        // When no item references the raw store id, DraftView.participants must not duplicate Alex.
        DraftFiles::new(&dir)
            .edit(|d| {
                d.items[0].assignee = Some("alex".into());
                d.items[0].assignees = vec!["alex".into()];
                Ok(())
            })
            .unwrap();
        let clean_view = load_view_with_participants(lab.repos(), &people, &dir).unwrap();
        let alex_entries: Vec<_> = clean_view
            .participants
            .iter()
            .filter(|p| p.name == "Alex Example")
            .collect();
        assert_eq!(
            alex_entries.len(),
            1,
            "linked participant must not be duplicated in DraftView.participants: {alex_entries:?}"
        );
    }

    #[test]
    fn load_view_with_store_resolves_raw_source_speakers_to_names_or_display_labels() {
        let (lab, dir) = lab_with_draft();
        let meeting_id = load_view(lab.repos(), &dir).unwrap().draft.meeting_id;
        let _ = lab.store.create_meeting(&store::Meeting {
            id: meeting_id.clone(),
            title: "Sync".into(),
            started_unix_ms: 1_700_000_000_000,
            duration_ms: Some(60_000),
            state: store::MeetingState::Stopped,
            dir: meeting_id.clone(),
        });
        lab.store
            .create_participant("p-alice", "Alice Named", 1_700_000_000_000)
            .unwrap();
        lab.store
            .put_meeting_voices(
                &meeting_id,
                &[
                    store::VoiceRow {
                        voice_id: "mic-2:SPEAKER_00".into(),
                        track: "mic-2".into(),
                        label: "SPEAKER_00".into(),
                        speech_ms: 5_000,
                        decision: store::VoiceDecision::Auto,
                        score: None,
                        matched_participant: None,
                        assigned_participant: Some("p-alice".into()),
                        confirmed: true,
                        auto_confirmed: false,
                        merged_into: None,
                        embedding: Vec::new(),
                    },
                    store::VoiceRow {
                        voice_id: "sys:SPEAKER_01".into(),
                        track: "sys".into(),
                        label: "SPEAKER_01".into(),
                        speech_ms: 4_000,
                        decision: store::VoiceDecision::Unknown,
                        score: None,
                        matched_participant: None,
                        assigned_participant: None,
                        confirmed: false,
                        auto_confirmed: false,
                        merged_into: None,
                        embedding: Vec::new(),
                    },
                ],
            )
            .unwrap();

        DraftFiles::new(&dir)
            .edit(|d| {
                d.items[0].source = Some(Source {
                    track: "mic-2".into(),
                    speaker: "mic-2:SPEAKER_00".into(),
                    t_start_ms: 1000,
                    t_end_ms: 2000,
                    quote: "first quote".into(),
                    verified: true,
                    match_score: 1.0,
                });
                d.items[1].source = Some(Source {
                    track: "sys".into(),
                    speaker: "sys:SPEAKER_01".into(),
                    t_start_ms: 3000,
                    t_end_ms: 4000,
                    quote: "second quote".into(),
                    verified: true,
                    match_score: 1.0,
                });
                d.status_proposals.push(StatusProposal {
                    id: "s001".into(),
                    target: "#1".into(),
                    status: ProposedStatus::Done,
                    reason: "done".into(),
                    comment: None,
                    source: Some(Source {
                        track: "mic-2".into(),
                        speaker: "mic-2:SPEAKER_00".into(),
                        t_start_ms: 1000,
                        t_end_ms: 2000,
                        quote: "done".into(),
                        verified: true,
                        match_score: 1.0,
                    }),
                    decision: Decision::Proposed,
                    edited: false,
                    confidence: None,
                    auto_approved: false,
                });
                Ok(())
            })
            .unwrap();

        let view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert_eq!(
            view.draft.items[0].source.as_ref().unwrap().speaker,
            "Alice Named"
        );
        assert_eq!(
            view.draft.items[1].source.as_ref().unwrap().speaker,
            "Speaker_01"
        );
        assert_eq!(
            view.draft.status_proposals[0]
                .source
                .as_ref()
                .unwrap()
                .speaker,
            "Alice Named"
        );
    }

    #[test]
    fn resolve_source_speaker_uses_track_prefix_merged_voices_and_preserves_collisions() {
        let (lab, dir) = lab_with_draft();
        let meeting_id = load_view(lab.repos(), &dir).unwrap().draft.meeting_id;
        let _ = lab.store.create_meeting(&store::Meeting {
            id: meeting_id.clone(),
            title: "Sync".into(),
            started_unix_ms: 1_700_000_000_000,
            duration_ms: Some(60_000),
            state: store::MeetingState::Stopped,
            dir: meeting_id.clone(),
        });
        lab.store
            .create_participant("p-alice", "Alice Merged", 1_700_000_000_000)
            .unwrap();
        lab.store
            .put_meeting_voices(
                &meeting_id,
                &[
                    store::VoiceRow {
                        voice_id: "mic-2:SPEAKER_00".into(),
                        track: "mic-2".into(),
                        label: "SPEAKER_00".into(),
                        speech_ms: 10_000,
                        decision: store::VoiceDecision::Auto,
                        score: None,
                        matched_participant: None,
                        assigned_participant: Some("p-alice".into()),
                        confirmed: true,
                        auto_confirmed: false,
                        merged_into: None,
                        embedding: Vec::new(),
                    },
                    store::VoiceRow {
                        voice_id: "mic-2:SPEAKER_02".into(),
                        track: "mic-2".into(),
                        label: "SPEAKER_02".into(),
                        speech_ms: 5_000,
                        decision: store::VoiceDecision::Unknown,
                        score: None,
                        matched_participant: None,
                        assigned_participant: None,
                        confirmed: false,
                        auto_confirmed: false,
                        merged_into: Some("mic-2:SPEAKER_00".into()),
                        embedding: Vec::new(),
                    },
                    store::VoiceRow {
                        voice_id: "sys:SPEAKER_00".into(),
                        track: "sys".into(),
                        label: "SPEAKER_00".into(),
                        speech_ms: 8_000,
                        decision: store::VoiceDecision::Unknown,
                        score: None,
                        matched_participant: None,
                        assigned_participant: None,
                        confirmed: false,
                        auto_confirmed: false,
                        merged_into: None,
                        embedding: Vec::new(),
                    },
                ],
            )
            .unwrap();

        DraftFiles::new(&dir)
            .edit(|d| {
                // Unprefixed speaker with track="mic-2" should hit mic-2:SPEAKER_00 -> Alice Merged
                d.items[0].source = Some(Source {
                    track: "mic-2".into(),
                    speaker: "SPEAKER_00".into(),
                    t_start_ms: 1000,
                    t_end_ms: 2000,
                    quote: "unprefixed quote".into(),
                    verified: true,
                    match_score: 1.0,
                });
                // Merged voice should follow merged_into -> Alice Merged
                d.items[1].source = Some(Source {
                    track: "mic-2".into(),
                    speaker: "mic-2:SPEAKER_02".into(),
                    t_start_ms: 2000,
                    t_end_ms: 3000,
                    quote: "merged quote".into(),
                    verified: true,
                    match_score: 1.0,
                });
                // Colliding unnamed voice on sys track must keep track prefix
                d.status_proposals.push(StatusProposal {
                    id: "s002".into(),
                    target: "#2".into(),
                    status: ProposedStatus::Open,
                    reason: "open".into(),
                    comment: None,
                    source: Some(Source {
                        track: "sys".into(),
                        speaker: "sys:SPEAKER_00".into(),
                        t_start_ms: 3000,
                        t_end_ms: 4000,
                        quote: "sys quote".into(),
                        verified: true,
                        match_score: 1.0,
                    }),
                    decision: Decision::Proposed,
                    edited: false,
                    confidence: None,
                    auto_approved: false,
                });
                Ok(())
            })
            .unwrap();

        let view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert_eq!(
            view.draft.items[0].source.as_ref().unwrap().speaker,
            "Alice Merged"
        );
        assert_eq!(
            view.draft.items[1].source.as_ref().unwrap().speaker,
            "Alice Merged"
        );
        assert_eq!(
            view.draft.status_proposals[0]
                .source
                .as_ref()
                .unwrap()
                .speaker,
            "sys:Speaker_00"
        );
    }

    #[test]
    fn resolve_source_speaker_falls_back_to_transcript_labels_without_voices() {
        let (lab, dir) = lab_with_draft();
        let meeting_id = load_view(lab.repos(), &dir).unwrap().draft.meeting_id;
        let _ = lab.store.create_meeting(&store::Meeting {
            id: meeting_id.clone(),
            title: "Sync".into(),
            started_unix_ms: 1_700_000_000_000,
            duration_ms: Some(60_000),
            state: store::MeetingState::Stopped,
            dir: meeting_id.clone(),
        });
        let raw_transcript = serde_json::json!({
            "version": 1,
            "meeting_id": meeting_id,
            "duration_ms": 10000,
            "language": "en",
            "speakers": [
                { "id": "sys:SPEAKER_05", "label": "Speaker 6", "kind": "voice", "track": "sys" }
            ],
            "segments": []
        });
        std::fs::create_dir_all(dir.join("work")).unwrap();
        std::fs::write(
            dir.join("work").join("transcript.json"),
            serde_json::to_string_pretty(&raw_transcript).unwrap(),
        )
        .unwrap();

        DraftFiles::new(&dir)
            .edit(|d| {
                d.items[0].source = Some(Source {
                    track: "sys".into(),
                    speaker: "sys:SPEAKER_05".into(),
                    t_start_ms: 1000,
                    t_end_ms: 2000,
                    quote: "fallback quote".into(),
                    verified: true,
                    match_score: 1.0,
                });
                Ok(())
            })
            .unwrap();

        let view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert_eq!(
            view.draft.items[0].source.as_ref().unwrap().speaker,
            "Speaker 6"
        );
    }

    #[test]
    fn render_variant_with_store_omits_task_text_when_skip_tasks_is_enabled() {
        let (lab, dir) = lab_with_draft();
        let draft = DraftFiles::new(&dir).load().unwrap();
        let meeting_id = draft.meeting_id.clone();
        let task_text = draft
            .items
            .iter()
            .find(|i| i.item_type == ItemType::Task)
            .map(|i| i.text.clone())
            .expect("the fixture has a task");
        let _ = lab.store.create_meeting(&store::Meeting {
            id: meeting_id.clone(),
            title: "Sync".into(),
            started_unix_ms: 1_700_000_000_000,
            duration_ms: Some(60_000),
            state: store::MeetingState::Stopped,
            dir: meeting_id.clone(),
        });
        let before = render_variant_with_store(lab.repos(), &lab.store, &dir, "chat").unwrap();
        assert!(before.contains(&task_text));
        lab.store.set_meeting_skip_tasks(&meeting_id, true).unwrap();
        let after = render_variant_with_store(lab.repos(), &lab.store, &dir, "chat").unwrap();
        assert!(!after.contains(&task_text), "{after}");
    }

    #[test]
    fn load_view_with_store_filters_tasks_non_destructively_when_skip_tasks_is_enabled() {
        let (lab, dir) = lab_with_draft();
        let meeting_id = load_view(lab.repos(), &dir).unwrap().draft.meeting_id;
        let _ = lab.store.create_meeting(&store::Meeting {
            id: meeting_id.clone(),
            title: "Sync".into(),
            started_unix_ms: 1_700_000_000_000,
            duration_ms: Some(60_000),
            state: store::MeetingState::Stopped,
            dir: meeting_id.clone(),
        });

        // Baseline: tasks are visible.
        let baseline = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert!(baseline
            .draft
            .items
            .iter()
            .any(|i| i.item_type == ItemType::Task));

        // Enable skip_tasks: tasks are hidden in view and rendered report, but kept on disk.
        lab.store.set_meeting_skip_tasks(&meeting_id, true).unwrap();
        let skipped = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert!(skipped
            .draft
            .items
            .iter()
            .all(|i| i.item_type != ItemType::Task));
        assert!(!skipped.draft.items.is_empty());
        assert!(DraftFiles::new(&dir)
            .load()
            .unwrap()
            .items
            .iter()
            .any(|i| i.item_type == ItemType::Task));

        // Disable skip_tasks (undo): tasks reappear without re-extraction.
        lab.store
            .set_meeting_skip_tasks(&meeting_id, false)
            .unwrap();
        let restored = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert!(restored
            .draft
            .items
            .iter()
            .any(|i| i.item_type == ItemType::Task));
    }

    #[test]
    fn a_hand_edited_neutral_summary_is_kept_exported_and_reset() {
        let (lab, dir) = lab_with_draft();
        let people = ReportPeople::default();
        let report = load_view(lab.repos(), &dir).unwrap().report_markdown;
        let snap = neutral_snapshot(&lab, &dir);
        let neutral = || {
            crate::local_export::render_neutral_summary_markdown_from_snapshot(&snap, &dir).unwrap()
        };
        let generated = neutral();
        let mine = "# My summary\n\n@everyone agreed.\n";

        let view =
            save_neutral_summary_with_participants(lab.repos(), &people, &dir, mine).unwrap();
        assert!(view.neutral_edited);
        assert!(!view.report_edited);
        assert_eq!(view.report_markdown, report);
        assert_eq!(neutral(), mine);
        let dest = dir.join("summary.md");
        crate::local_export::save_neutral_summary_as_from_snapshot(
            &snap,
            &dir,
            &dest.to_string_lossy(),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), mine);
        assert!(DraftFiles::new(&dir).has_user_edits().unwrap());

        let reset = reset_neutral_summary_with_participants(lab.repos(), &people, &dir).unwrap();
        assert!(!reset.neutral_edited);
        assert_eq!(neutral(), generated);

        // Accepting the draft of a re-run replaces the edited summary, like the edited report.
        save_neutral_summary_with_participants(lab.repos(), &people, &dir, mine).unwrap();
        let files = DraftFiles::new(&dir);
        files.save_new(&files.load().unwrap()).unwrap();
        let accepted = accept_new(lab.repos(), &dir).unwrap();
        assert!(!accepted.neutral_edited);
        assert_eq!(neutral(), generated);
    }

    // A file another program holds without sharing its deletion, as Windows does it.
    #[cfg(windows)]
    #[test]
    fn both_edits_that_cannot_be_reset_are_named() {
        use std::os::windows::fs::OpenOptionsExt;
        let (lab, dir) = lab_with_draft();
        let people = ReportPeople::default();
        save_report_markdown_with_participants(lab.repos(), &people, &dir, "# Mine").unwrap();
        save_neutral_summary_with_participants(lab.repos(), &people, &dir, "Mine").unwrap();
        let files = DraftFiles::new(&dir);
        files.save_new(&files.load().unwrap()).unwrap();
        let held: Vec<_> = [report_override_path(&dir), neutral_override_path(&dir)]
            .into_iter()
            // FILE_SHARE_READ only.
            .map(|path| fs::OpenOptions::new().read(true).share_mode(1).open(path))
            .collect();
        assert!(held.iter().all(Result::is_ok));

        let warning = accept_new(lab.repos(), &dir)
            .unwrap()
            .report_warning
            .unwrap();
        assert!(warning.contains("Reset to generated report"), "{warning}");
        assert!(warning.contains("Reset to generated summary"), "{warning}");
    }

    fn neutral_snapshot(lab: &Lab, dir: &Path) -> crate::local_export::ExportSnapshot {
        let meeting_id = DraftFiles::new(dir).load().unwrap().meeting_id;
        let _ = lab.store.create_meeting(&store::Meeting {
            id: meeting_id.clone(),
            title: "Sync".into(),
            started_unix_ms: 1_700_000_000_000,
            duration_ms: Some(60_000),
            state: store::MeetingState::Stopped,
            dir: meeting_id.clone(),
        });
        crate::local_export::collect_export_snapshot(&lab.store, &meeting_id).unwrap()
    }

    #[test]
    fn save_report_markdown_persists_override_and_is_returned_by_render_variant() {
        let (lab, dir) = lab_with_draft();
        let edited = "# Edited Report\n\n- Custom line\n";
        let view = save_report_markdown_with_participants(
            lab.repos(),
            &ReportPeople::default(),
            &dir,
            edited,
        )
        .unwrap();
        assert_eq!(view.report_markdown, edited);

        let reloaded = load_view(lab.repos(), &dir).unwrap();
        assert_eq!(reloaded.report_markdown, edited);

        let rendered = render_variant_with_participants(
            lab.repos(),
            &ReportPeople::default(),
            &dir,
            "markdown",
            false,
        )
        .unwrap();
        assert_eq!(rendered, edited);
        assert!(reloaded.report_edited);
    }

    #[test]
    fn reset_report_markdown_returns_the_generated_report() {
        let (lab, dir) = lab_with_draft();
        let generated = load_view(lab.repos(), &dir).unwrap();
        assert!(!generated.report_edited);
        let edits_before = DraftFiles::new(&dir).has_user_edits().unwrap();
        save_report_markdown_with_participants(
            lab.repos(),
            &ReportPeople::default(),
            &dir,
            "# Mine\n",
        )
        .unwrap();
        // A hand-edited report protects the draft from a re-run of reduce.
        assert!(DraftFiles::new(&dir).has_user_edits().unwrap());
        let reset =
            reset_report_markdown_with_participants(lab.repos(), &ReportPeople::default(), &dir)
                .unwrap();
        assert!(!reset.report_edited);
        assert_eq!(reset.report_markdown, generated.report_markdown);
        assert_eq!(
            DraftFiles::new(&dir).has_user_edits().unwrap(),
            edits_before
        );
    }

    #[test]
    fn saving_a_report_override_keeps_the_first_generated_base_and_reset_removes_both() {
        let (lab, dir) = lab_with_draft();
        let work = dir.join("work");
        let generated = work.join(REPORT_GENERATED_FILE);
        let edited = work.join(REPORT_OVERRIDE_FILE);
        let shown = load_view(lab.repos(), &dir).unwrap().report_markdown;
        assert!(!generated.exists());

        save_report_markdown_with_participants(
            lab.repos(),
            &ReportPeople::default(),
            &dir,
            "# Mine\n",
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&generated).unwrap(), shown);
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "# Mine\n");

        // A second save does not replace the base, even when the draft changed meanwhile.
        std::fs::write(&generated, "first base").unwrap();
        save_report_markdown_with_participants(
            lab.repos(),
            &ReportPeople::default(),
            &dir,
            "# Mine again\n",
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&generated).unwrap(), "first base");

        reset_report_markdown_with_participants(lab.repos(), &ReportPeople::default(), &dir)
            .unwrap();
        assert!(!generated.exists());
        assert!(!edited.exists());
    }

    #[test]
    fn published_meeting_allows_item_section_mode_edits_but_refuses_while_running_and_status_stays_locked(
    ) {
        let (lab, dir) = lab_with_draft();
        let mid = "20261116-100000";

        // Before publishing: unlocked and unpublished.
        ensure_draft_editable(&lab.store, mid).unwrap();
        ensure_draft_unlocked(&lab.store, mid).unwrap();
        let initial = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert!(!initial.locked && !initial.published);

        // Enqueue a commit op (Queued): still editable and not yet published.
        let (op, _) = lab
            .store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: mid.into(),
                    target: store::OutboxTarget::Github,
                    op_key: "commit".into(),
                    kind: store::OutboxKind::CommitMeeting,
                    payload: "{}".into(),
                    after_op_key: None,
                },
                10,
            )
            .unwrap();
        ensure_draft_editable(&lab.store, mid).unwrap();
        ensure_draft_unlocked(&lab.store, mid).unwrap();

        // While Running: editable is refused with `publishing_now`, view is locked and published.
        let claimed = lab.store.claim_next_op(11, &[]).unwrap().unwrap();
        assert_eq!(claimed.id, op.id);
        let err = ensure_draft_editable(&lab.store, mid).unwrap_err();
        assert_eq!(err.code, "publishing_now");
        assert!(err.message.contains("wait until sending finishes"), "{err}");
        let sending_view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert!(sending_view.locked && sending_view.published);

        // Once Done (pushed: true): editable succeeds, view is unlocked but published.
        lab.store
            .complete_op(op.id, r#"{"pushed":true}"#, 12)
            .unwrap();
        ensure_draft_editable(&lab.store, mid).unwrap();
        let published_view = load_view_with_store(lab.repos(), &lab.store, &dir).unwrap();
        assert!(!published_view.locked);
        assert!(published_view.published);

        // Status decisions / proposals / accept-discard still use `ensure_draft_unlocked` -> `published`.
        let status_err = ensure_draft_unlocked(&lab.store, mid).unwrap_err();
        assert_eq!(status_err.code, "published");

        // Item edit, add item, sections edit, and report mode change work after publish.
        let edited = update_item_checked(
            lab.repos(),
            &dir,
            "i001",
            ItemPatchDto {
                assignee: Some(Some("sam".into())),
                ..ItemPatchDto::default()
            },
        )
        .unwrap();
        assert_eq!(edited.draft.items[0].assignee.as_deref(), Some("sam"));

        let added = add_item(
            lab.repos(),
            &dir,
            NewItemDto {
                item_type: ItemType::Task,
                text: "Follow up after publish".into(),
                assignee: Some("alex".into()),
                assignees: vec![],
                assign_everyone: false,
                due: None,
                section: Some("hardware".into()),
            },
        )
        .unwrap();
        assert!(added
            .draft
            .items
            .iter()
            .any(|i| i.text == "Follow up after publish"));

        let sectioned = set_sections(
            lab.repos(),
            &dir,
            vec![
                SectionDto {
                    id: "hardware".into(),
                    title: "Mechanics".into(),
                    description: String::new(),
                },
                SectionDto {
                    id: String::new(),
                    title: "Follow-ups".into(),
                    description: String::new(),
                },
            ],
        )
        .unwrap();
        assert_eq!(sectioned.draft.sections.len(), 2);

        let moded =
            change_report_mode(lab.repos(), &lab.store, mid, &dir, "fixed", None, None).unwrap();
        assert_eq!(moded.draft.mode, ReportMode::Fixed);

        // While extract/reduce runs, `ensure_draft_editable` still refuses with `busy`.
        let names: Vec<&str> = queue::STAGES.iter().map(|s| s.as_str()).collect();
        lab.store.create_job(mid, &names, "{}", 20).unwrap();
        lab.store
            .set_stage_status(mid, "reduce", store::StageStatus::Running, None, 21)
            .unwrap();
        assert_eq!(
            ensure_draft_editable(&lab.store, mid).unwrap_err().code,
            "busy"
        );
    }

    #[test]
    fn add_item_after_deleting_a_published_item_gets_a_fresh_id() {
        let (lab, dir) = lab_with_draft();
        let make = |text: &str| NewItemDto {
            item_type: ItemType::Task,
            text: text.into(),
            assignee: Some("alex".into()),
            assignees: vec![],
            assign_everyone: false,
            due: None,
            section: Some("hardware".into()),
        };

        // Add u001 and freeze snapshot 1.
        let v1 = add_item(lab.repos(), &dir, make("Published task 1")).unwrap();
        let u001 = v1.draft.items.last().unwrap().id.clone();
        assert_eq!(u001, "u001");
        let draft1 = DraftFiles::new(&dir).load().unwrap();
        publishers::flow::freeze(
            &dir,
            &publishers::flow::SnapshotInput {
                draft: &draft1,
                report_md: "# Report 1\n",
                transcript_md: None,
                images: &[],
            },
        )
        .unwrap();

        // Add u002 and freeze snapshot 2.
        let v2 = add_item(lab.repos(), &dir, make("Published task 2")).unwrap();
        let u002 = v2.draft.items.last().unwrap().id.clone();
        assert_eq!(u002, "u002");
        let draft2 = DraftFiles::new(&dir).load().unwrap();
        publishers::flow::freeze(
            &dir,
            &publishers::flow::SnapshotInput {
                draft: &draft2,
                report_md: "# Report 2\n",
                transcript_md: None,
                images: &[],
            },
        )
        .unwrap();

        // A stray file next to the snapshot folders and a folder without `meeting.json` are
        // not snapshots and do not block reservation.
        fs::write(
            dir.join(publishers::flow::SNAPSHOT_DIR).join("stray.txt"),
            "x",
        )
        .unwrap();
        fs::create_dir_all(dir.join(publishers::flow::SNAPSHOT_DIR).join("empty")).unwrap();

        // Delete both published items from the draft.
        delete_item(lab.repos(), &dir, "u001").unwrap();
        delete_item(lab.repos(), &dir, "u002").unwrap();

        // Adding a new item must skip both u001 and u002 and assign u003.
        let v3 = add_item(lab.repos(), &dir, make("Fresh task after delete")).unwrap();
        let fresh = v3.draft.items.last().unwrap();
        assert_eq!(fresh.id, "u003");
    }

    fn running_op(lab: &Lab, mid: &str, key: &str) -> i64 {
        let (op, _) = lab
            .store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: mid.into(),
                    target: store::OutboxTarget::Github,
                    op_key: key.into(),
                    kind: store::OutboxKind::CommitMeeting,
                    payload: "{}".into(),
                    after_op_key: None,
                },
                10,
            )
            .unwrap();
        lab.store.claim_next_op(11, &[]).unwrap().unwrap();
        op.id
    }

    fn new_task(text: &str) -> NewItemDto {
        NewItemDto {
            item_type: ItemType::Task,
            text: text.into(),
            assignee: Some("alex".into()),
            assignees: vec![],
            assign_everyone: false,
            due: None,
            section: Some("hardware".into()),
        }
    }

    #[test]
    fn reserved_ids_fail_closed_on_unreadable_or_malformed_snapshots() {
        let (lab, dir) = lab_with_draft();
        let mid = "20261116-100000";
        let base = dir.join(publishers::flow::SNAPSHOT_DIR);

        // No snapshot folder at all: nothing is reserved.
        assert!(snapshot_item_ids(&dir).unwrap().is_empty());

        let before = fs::read_to_string(dir.join("work").join("draft.json")).unwrap();
        for bad in [
            "{not valid json",
            "{\"items\": 5}",
            "{}",
            "{\"items\": [{}]}",
        ] {
            fs::create_dir_all(base.join("1")).unwrap();
            fs::write(base.join("1").join("meeting.json"), bad).unwrap();
            assert_eq!(snapshot_item_ids(&dir).unwrap_err().code, "io", "{bad}");
            let err =
                add_item_in_store(lab.repos(), &lab.store, mid, &dir, new_task("T")).unwrap_err();
            assert_eq!(err.code, "io", "{bad}");
            assert_eq!(
                fs::read_to_string(dir.join("work").join("draft.json")).unwrap(),
                before,
                "a refused add writes nothing"
            );
        }

        // The snapshot folder cannot be listed (it is a file): an error, not an empty set.
        fs::remove_dir_all(&base).unwrap();
        fs::write(&base, "not a folder").unwrap();
        assert_eq!(snapshot_item_ids(&dir).unwrap_err().code, "io");
        fs::remove_file(&base).unwrap();
        assert!(snapshot_item_ids(&dir).unwrap().is_empty());
    }

    #[test]
    fn store_known_item_ids_are_never_reused_even_without_snapshots() {
        let (lab, dir) = lab_with_draft();
        let mid = "20261116-100000";
        for (n, key) in [
            "issue:u001",
            "issue-update:2:u002",
            "notion:u003:r1",
            "commit",
            "discord",
        ]
        .into_iter()
        .enumerate()
        {
            lab.store
                .enqueue_op(
                    &store::NewOp {
                        meeting_id: mid.into(),
                        target: store::OutboxTarget::Github,
                        op_key: key.into(),
                        kind: store::OutboxKind::CommitMeeting,
                        payload: "{}".into(),
                        after_op_key: None,
                    },
                    n as i64,
                )
                .unwrap();
        }
        lab.store
            .put_external_ref(&store::ExternalRef {
                meeting_id: mid.into(),
                target: store::RefTarget::Notion,
                ref_key: "task:u004".into(),
                external_id: "page".into(),
                url: None,
                extra: "{}".into(),
                updated_unix_ms: 1,
            })
            .unwrap();
        let ids = reserved_item_ids(&lab.store, mid, &dir).unwrap();
        assert_eq!(
            ids,
            ["u001", "u002", "u003", "u004"]
                .into_iter()
                .map(String::from)
                .collect()
        );
        let view =
            add_item_in_store(lab.repos(), &lab.store, mid, &dir, new_task("Fresh")).unwrap();
        assert_eq!(view.draft.items.last().unwrap().id, "u005");
        assert_eq!(item_id_of_op_key("status:p1"), None);
    }

    #[test]
    fn guarded_edits_are_refused_while_sending_and_allowed_after_publication() {
        let (lab, dir) = lab_with_draft();
        let mid = "20261116-100000";
        let repos = lab.repos();
        let op = running_op(&lab, mid, "commit");
        let before = fs::read_to_string(dir.join("work").join("draft.json")).unwrap();

        let refused = |r: IpcResult<DraftView>| {
            assert_eq!(r.unwrap_err().code, "publishing_now");
        };
        refused(guarded(&lab.store, mid, |_, p| {
            update_item_checked_with_participants(
                repos,
                p,
                &dir,
                "i001",
                ItemPatchDto {
                    text: Some("x".into()),
                    ..ItemPatchDto::default()
                },
            )
        }));
        refused(guarded(&lab.store, mid, |_, p| {
            move_item_with_participants(repos, p, &dir, "i001", None, None)
        }));
        refused(guarded(&lab.store, mid, |_, p| {
            delete_item_with_participants(repos, p, &dir, "i001")
        }));
        refused(guarded(&lab.store, mid, |_, p| {
            set_sections_with_participants(repos, p, &dir, vec![])
        }));
        refused(guarded(&lab.store, mid, |s, _| {
            change_report_mode(repos, s, mid, &dir, "fixed", None, None)
        }));
        refused(guarded(&lab.store, mid, |_, p| {
            save_report_markdown_with_participants(repos, p, &dir, "# Mine\n")
        }));
        refused(guarded(&lab.store, mid, |_, p| {
            reset_report_markdown_with_participants(repos, p, &dir)
        }));
        refused(add_item_in_store(
            repos,
            &lab.store,
            mid,
            &dir,
            new_task("T"),
        ));
        assert_eq!(
            fs::read_to_string(dir.join("work").join("draft.json")).unwrap(),
            before
        );

        // Sending finished: the meeting is published and still editable.
        lab.store.complete_op(op, r#"{"pushed":true}"#, 12).unwrap();
        assert!(publishers::flow::is_locked(&lab.store, mid).unwrap());
        guarded(&lab.store, mid, |_, p| {
            update_item_checked_with_participants(
                repos,
                p,
                &dir,
                "i001",
                ItemPatchDto {
                    text: Some("Edited after publication".into()),
                    ..ItemPatchDto::default()
                },
            )
        })
        .unwrap();
        guarded(&lab.store, mid, |_, p| {
            save_report_markdown_with_participants(repos, p, &dir, "# Mine\n")
        })
        .unwrap();
        let view = add_item_in_store(repos, &lab.store, mid, &dir, new_task("T")).unwrap();
        assert!(view.draft.items.iter().any(|i| i.text == "T"));
        let saved = DraftFiles::new(&dir).load().unwrap();
        assert!(saved
            .items
            .iter()
            .any(|i| i.text == "Edited after publication"));
    }
}
