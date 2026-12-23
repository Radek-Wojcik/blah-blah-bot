//! Typed mirror of `schemas/meeting.schema.json`: the draft report of one meeting
//! (`work/draft.json`, later `meeting.json` in the cycle repository).

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ValidationIssue;
use crate::schema::{self, Schema};

/// Language setting of a cycle or a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageSetting {
    #[default]
    Auto,
    Pl,
    En,
}

/// A resolved output language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Pl,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReportMode {
    #[default]
    Fixed,
    Template,
    Auto,
    ByType,
}

impl ReportMode {
    /// Modes in which the sections come from a template file.
    pub fn uses_template_sections(self) -> bool {
        matches!(self, ReportMode::Template | ReportMode::ByType)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemType {
    Task,
    Decision,
    Topic,
    Note,
    Idea,
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertaintyLevel {
    Stated,
    Inferred,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certainty {
    pub assignee: CertaintyLevel,
    pub due: CertaintyLevel,
}

/// A section items can be assigned to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
}

/// Where an item came from. Times are milliseconds on the session clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub track: String,
    pub speaker: String,
    pub t_start_ms: u64,
    pub t_end_ms: u64,
    pub quote: String,
    pub verified: bool,
    #[serde(rename = "match")]
    pub match_score: f64,
}

/// Longest task description the schema allows, in characters.
pub const MAX_DETAILS_CHARS: usize = 2000;

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    pub text: String,
    /// Description of a task; `None` (and left out of the file) when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    /// Primary participant id (kept for backward compatibility with single-assignee readers).
    pub assignee: Option<String>,
    /// Full list of participant ids when multiple people are assigned (omitted when single/none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    /// When true, the item is assigned to everyone in the project.
    #[serde(default, skip_serializing_if = "is_false")]
    pub assign_everyone: bool,
    /// Spoken name of a named person not in `cycle.yaml`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_name: Option<String>,
    /// `YYYY-MM-DD`.
    pub due: Option<String>,
    pub certainty: Certainty,
    /// Section id; `None` means the built-in section of the type (fixed mode) or the last
    /// section.
    pub section: Option<String>,
    pub relates_to: Option<String>,
    /// `None` for items added by hand.
    pub source: Option<Source>,
    pub edited: bool,
}

impl Item {
    /// All assigned participant ids in order, deduplicated. Falls back to `assignee` when
    /// `assignees` is empty.
    pub fn effective_assignees(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for id in &self.assignees {
            let trimmed = id.trim();
            if !trimmed.is_empty() && !out.contains(&trimmed) {
                out.push(trimmed);
            }
        }
        if let Some(primary) = self
            .assignee
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !out.contains(&primary) {
                out.insert(0, primary);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    WindowSkipped,
    QuoteUnverified,
    AssigneeUnknown,
    SummaryFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    pub code: WarningCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_start_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_end_ms: Option<i64>,
}

/// The status an open issue or topic is proposed to get.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposedStatus {
    Done,
    Open,
}

/// What the user decided about a status proposal. Nothing is written back to GitHub or the
/// topics file before it is `Approved`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    #[default]
    Proposed,
    Approved,
    Rejected,
}

/// A proposed status change of an open issue or topic, with the evidence for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusProposal {
    /// `s1`, `s2`, ...
    pub id: String,
    /// An open issue (`#12`) or a topic id.
    pub target: String,
    pub status: ProposedStatus,
    /// Why the model thinks the status changed.
    pub reason: String,
    /// Text posted with the change; `None` until the user writes one.
    pub comment: Option<String>,
    /// `None` for proposals added by hand.
    pub source: Option<Source>,
    #[serde(default)]
    pub decision: Decision,
    pub edited: bool,
    /// How sure the model is, 0 to 100; `None` when it did not say or the change was added
    /// by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<u8>,
    /// The approval came from the confidence rule, not from the user.
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_approved: bool,
}

impl StatusProposal {
    /// Whether the user decided or edited this change. An untouched automatic approval is not
    /// the user's. The same rule as `has_user_edits` of the worker.
    pub fn touched_by_user(&self) -> bool {
        self.edited
            || (self.decision != Decision::Proposed
                && !(self.decision == Decision::Approved && self.auto_approved))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub version: u32,
    pub meeting_id: String,
    pub cycle: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    pub language: Language,
    pub mode: ReportMode,
    pub template: Option<String>,
    pub meeting_type: Option<String>,
    pub sections: Vec<Section>,
    pub summary: String,
    /// Concise 3 to 8 word title derived from the summary or top decision/topic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_title: Option<String>,
    /// True when the user edited `short_title` by hand; false means it was auto-generated
    /// and may be updated when speakers are named or renamed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub short_title_edited: bool,
    pub items: Vec<Item>,
    /// Left out of the file while empty, so a draft without proposals keeps the exact bytes
    /// it had before proposals existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_proposals: Vec<StatusProposal>,
    pub warnings: Vec<Warning>,
    /// Screenshots picked as the key ones (`img/<name>` or `<name>`). Left out of the file
    /// while empty; an empty list means every screenshot may be published.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_screenshots: Vec<String>,
}

impl Draft {
    /// Validates a JSON document against `schemas/meeting.schema.json` and converts it.
    pub fn from_value(value: &Value) -> Result<Draft, Vec<ValidationIssue>> {
        let issues = schema::validate(Schema::Meeting, value);
        if !issues.is_empty() {
            return Err(issues);
        }
        serde_json::from_value(value.clone()).map_err(|e| {
            vec![ValidationIssue::new(
                "",
                format!("cannot read meeting data: {e}"),
            )]
        })
    }

    pub fn from_json_str(text: &str) -> Result<Draft, Vec<ValidationIssue>> {
        let value: Value = serde_json::from_str(text)
            .map_err(|e| vec![ValidationIssue::new("", format!("invalid JSON: {e}"))])?;
        Self::from_value(&value)
    }

    /// The document as JSON, ready to be written as `meeting.json`.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("a draft always serializes")
    }

    /// Updates summary, auto-generated short title, non-edited item text, task assignees,
    /// and resolved `assignee_unknown` warnings after speakers are named, merged, or renamed.
    ///
    /// Returns `true` when any field of the draft changed. Hand-edited items (`item.edited`)
    /// and hand-edited titles (`short_title_edited` or `!ctx.update_short_title`) are never
    /// overwritten.
    pub fn refresh_after_speaker_change(&mut self, ctx: &SpeakerRefreshContext<'_>) -> bool {
        let mut changed = false;

        let new_summary = substitute_labels(&self.summary, ctx.replacements);
        let summary_changed = new_summary != self.summary;
        if summary_changed {
            self.summary = new_summary;
            changed = true;
        }

        if ctx.update_short_title && !self.short_title_edited {
            let title_changed = match self.short_title.as_deref() {
                Some(st) => {
                    let updated = substitute_labels(st, ctx.replacements);
                    if updated != st {
                        self.short_title = Some(updated);
                        true
                    } else if summary_changed {
                        if let Some(derived) = derive_short_title_from_summary(&self.summary) {
                            if derived != st {
                                self.short_title = Some(derived);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                None => {
                    if let Some(derived) = derive_short_title_from_summary(&self.summary) {
                        self.short_title = Some(derived);
                        true
                    } else {
                        false
                    }
                }
            };
            if title_changed {
                changed = true;
            }
        }

        // Track spans that had an `assignee_unknown` warning mentioning an unrecognized speaker.
        let speaker_warning_spans: HashSet<(u64, u64)> = self
            .warnings
            .iter()
            .filter(|w| {
                w.code == WarningCode::AssigneeUnknown && is_speaker_unknown_warning(&w.message)
            })
            .filter_map(|w| {
                let s = u64::try_from(w.t_start_ms?).ok()?;
                let e = u64::try_from(w.t_end_ms?).ok()?;
                Some((s, e))
            })
            .collect();

        for item in &mut self.items {
            if item.edited {
                continue;
            }
            let new_text = substitute_labels(&item.text, ctx.replacements);
            if !new_text.trim().is_empty() && new_text != item.text {
                item.text = new_text;
                changed = true;
            }
            if let Some(details) = item.details.as_deref() {
                let new_details: String = substitute_labels(details, ctx.replacements)
                    .chars()
                    .take(MAX_DETAILS_CHARS)
                    .collect();
                if !new_details.trim().is_empty() && new_details != details {
                    item.details = Some(new_details);
                    changed = true;
                }
            }

            if item.item_type != ItemType::Task || item.assign_everyone {
                continue;
            }

            // 1. Re-resolve spoken `assignee_name` (including generic speaker labels like
            //    "Speaker_01", "Speaker 4", and compound "Aleks i Paulina") against confirmed
            //    voices and current participants. Check placeholder-to-voice BEFORE label
            //    substitution so a diarization placeholder still resolves directly to its exact
            //    participant id even when participant names are ambiguous or incomplete.
            if let Some(raw_name) = item.assignee_name.clone() {
                let orig_parts = split_person_names(&raw_name);
                if !orig_parts.is_empty() {
                    let mut ids: Vec<String> = item
                        .effective_assignees()
                        .into_iter()
                        .map(String::from)
                        .collect();
                    let mut remaining: Vec<String> = Vec::new();
                    let mut matched_any = false;
                    for orig_part in orig_parts {
                        if let Some(pid) = match_speaker_placeholder_to_voice(
                            &orig_part,
                            ctx.voice_to_participant,
                            ctx.colliding_numbers,
                        ) {
                            if !ids.iter().any(|x| x == &pid) {
                                ids.push(pid);
                            }
                            matched_any = true;
                            continue;
                        }
                        let substituted_part = substitute_labels(&orig_part, ctx.replacements);
                        let sub_parts = split_person_names(&substituted_part);
                        if sub_parts.is_empty() {
                            continue;
                        }
                        for part in sub_parts {
                            if let Some(pid) = match_participant_name(&part, ctx.participants)
                                .or_else(|| {
                                    match_speaker_placeholder_to_voice(
                                        &part,
                                        ctx.voice_to_participant,
                                        ctx.colliding_numbers,
                                    )
                                })
                            {
                                if !ids.iter().any(|x| x == &pid) {
                                    ids.push(pid);
                                }
                                matched_any = true;
                            } else {
                                remaining.push(part);
                            }
                        }
                    }
                    let new_assignee_name = if remaining.is_empty() {
                        None
                    } else {
                        Some(remaining.join(", "))
                    };
                    if matched_any || new_assignee_name.as_deref() != Some(raw_name.as_str()) {
                        apply_assignee_ids(item, &ids);
                        item.assignee_name = new_assignee_name;
                        if matched_any && item.certainty.assignee == CertaintyLevel::Unknown {
                            item.certainty.assignee = CertaintyLevel::Inferred;
                        }
                        changed = true;
                    }
                }
            }

            // 2a. Re-point a first-person task that was assigned from its speaker's previous
            //     name when that voice now belongs to someone else (rename back and forth).
            if item.assignees.is_empty() && item.assignee_name.is_none() {
                if let (Some(current), Some(src)) = (item.assignee.clone(), &item.source) {
                    let prev = ctx.previous_voice_to_participant.get(&src.speaker);
                    let now = ctx.voice_to_participant.get(&src.speaker);
                    if let (Some(prev), Some(now)) = (prev, now) {
                        if *prev == current && now != prev && is_first_person_commitment(&src.quote)
                        {
                            item.assignee = Some(now.clone());
                            changed = true;
                        }
                    }
                }
            }

            // 2. Re-resolve unassigned task whose speaker is now named (including tasks carrying
            //    a speaker placeholder in `assignee_name` that refers to the source speaker).
            if item.assignee.is_none() && item.assignees.is_empty() {
                if let Some(src) = &item.source {
                    let placeholder_matches_source = item
                        .assignee_name
                        .as_deref()
                        .is_none_or(|n| placeholder_matches_source_speaker(n, &src.speaker));
                    if placeholder_matches_source {
                        if let Some(pid) = ctx.voice_to_participant.get(&src.speaker) {
                            let first_person = is_first_person_commitment(&src.quote);
                            let warned_speaker =
                                speaker_warning_spans.contains(&(src.t_start_ms, src.t_end_ms));
                            if first_person || warned_speaker {
                                item.assignee = Some(pid.clone());
                                item.assignees.clear();
                                item.assignee_name = None;
                                item.certainty.assignee = if first_person {
                                    CertaintyLevel::Stated
                                } else {
                                    CertaintyLevel::Inferred
                                };
                                changed = true;
                            }
                        }
                    }
                }
            }
        }

        // 2b. Substitute speaker labels in non-edited status proposals.
        for proposal in &mut self.status_proposals {
            if proposal.edited {
                continue;
            }
            let new_reason = substitute_labels(&proposal.reason, ctx.replacements);
            if new_reason != proposal.reason {
                proposal.reason = new_reason;
                changed = true;
            }
            if let Some(comment) = proposal.comment.as_deref() {
                let new_comment = substitute_labels(comment, ctx.replacements);
                if new_comment != comment {
                    proposal.comment = Some(new_comment);
                    changed = true;
                }
            }
        }

        // 3. Drop stale `assignee_unknown` warnings for tasks that are now resolved.
        let resolved_spans: HashSet<(u64, u64)> = self
            .items
            .iter()
            .filter(|it| {
                it.item_type == ItemType::Task
                    && (it.assign_everyone || it.assignee.is_some() || !it.assignees.is_empty())
                    && it.assignee_name.is_none()
            })
            .filter_map(|it| it.source.as_ref().map(|s| (s.t_start_ms, s.t_end_ms)))
            .collect();
        if !resolved_spans.is_empty() {
            let before = self.warnings.len();
            self.warnings.retain(|w| {
                if w.code != WarningCode::AssigneeUnknown {
                    return true;
                }
                let span = w
                    .t_start_ms
                    .zip(w.t_end_ms)
                    .and_then(|(s, e)| Some((u64::try_from(s).ok()?, u64::try_from(e).ok()?)));
                span.is_none_or(|sp| !resolved_spans.contains(&sp))
            });
            if self.warnings.len() != before {
                changed = true;
            }
        }

        for warning in &mut self.warnings {
            let new_msg = substitute_labels(&warning.message, ctx.replacements);
            if new_msg != warning.message {
                warning.message = new_msg;
                changed = true;
            }
        }

        changed
    }
}

/// Inputs for [`Draft::refresh_after_speaker_change`].
pub struct SpeakerRefreshContext<'a> {
    /// Whole-token `(old_label, new_label)` replacements (e.g. `"Speaker 4"` -> `"Aleks"`).
    pub replacements: &'a [(String, String)],
    /// Maps transcript `voice_id` (e.g. `"system:SPEAKER_03"`) to cycle participant id.
    pub voice_to_participant: &'a HashMap<String, String>,
    /// The same mapping before the change. A first-person task assigned from the speaker's
    /// previous participant is re-pointed when the voice is renamed to someone else.
    pub previous_voice_to_participant: &'a HashMap<String, String>,
    /// Current participants as `(participant_id, display_name)`.
    pub participants: &'a [(String, String)],
    /// Whether `short_title` may be updated (false when the meeting title was hand-edited).
    pub update_short_title: bool,
    /// Diarization numbers shared by more than one distinct speaker (e.g. `system:SPEAKER_01`
    /// named and `mic:SPEAKER_01` not). A bare placeholder with such a number is ambiguous and
    /// never resolved to a single voice.
    pub colliding_numbers: &'a HashSet<u32>,
}

/// Parses generic numbered speaker placeholders like `Speaker_12`, `sys:SPEAKER_01`,
/// `Speaker 12`, `Mówca_03`, etc. into `(optional_track, separator, digits)`.
fn parse_speaker_placeholder(label: &str) -> Option<(Option<&str>, char, &str)> {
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
    let digits = &suffix[sep_idx + sep.len_utf8()..];
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some((track, sep, digits))
    } else {
        None
    }
}

/// Matches a diarization-style placeholder (e.g. `Speaker_01`, `sys:Speaker_01`) directly against
/// `voice_to_participant` keys without relying on `item.source.speaker`.
/// Returns `None` when the placeholder is a 1-based localized label (handled via `replacements`)
/// or when multiple tracks share the same speaker number and map to different participants.
fn match_speaker_placeholder_to_voice(
    placeholder: &str,
    voice_to_participant: &HashMap<String, String>,
    colliding_numbers: &HashSet<u32>,
) -> Option<String> {
    let trimmed = placeholder.trim();
    if let Some((_, pid)) = voice_to_participant
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(trimmed))
    {
        return Some(pid.clone());
    }
    let (p_track, sep, p_digits) = parse_speaker_placeholder(trimmed)?;
    // Keep 1-based localized space labels (e.g. "Speaker 1") separate from 0-based diarization IDs.
    if sep == ' ' && !p_digits.starts_with('0') {
        return None;
    }
    let p_num: u32 = p_digits.parse().ok()?;
    if p_track.is_none() && colliding_numbers.contains(&p_num) {
        return None;
    }
    let mut matched: Option<&str> = None;
    for (voice_id, pid) in voice_to_participant {
        let Some((v_track, _, v_digits)) = parse_speaker_placeholder(voice_id) else {
            continue;
        };
        if v_digits.parse::<u32>().ok() != Some(p_num) {
            continue;
        }
        if let Some(pt) = p_track {
            if !v_track.is_some_and(|vt| vt.eq_ignore_ascii_case(pt)) {
                continue;
            }
        }
        match matched {
            None => matched = Some(pid.as_str()),
            Some(existing) if existing == pid.as_str() => {}
            Some(_) => return None,
        }
    }
    matched.map(str::to_string)
}

/// Whether `assignee_name` is a single speaker placeholder compatible with `src_speaker`.
///
/// - A 1-based localized space label (`"Speaker 4"`, `"Mówca 2"`) has no diarization index of
///   its own and is treated as compatible with `src_speaker` (the caller separately verifies
///   a first-person commitment or unrecognized-speaker warning on that fragment).
/// - A 0-based diarization placeholder (`"Speaker_01"`, `"sys:Speaker_01"`) is compatible only
///   when its diarization number (and optional track prefix) matches `src_speaker`, preventing
///   Speaker A from stealing a task assigned to unnamed Speaker B.
fn placeholder_matches_source_speaker(assignee_name: &str, src_speaker: &str) -> bool {
    let trimmed = assignee_name.trim();
    if trimmed.eq_ignore_ascii_case(src_speaker.trim()) {
        return true;
    }
    let Some((p_track, sep, p_digits)) = parse_speaker_placeholder(trimmed) else {
        return false;
    };
    if p_track.is_none() && sep == ' ' && !p_digits.starts_with('0') {
        return true;
    }
    let Ok(p_num) = p_digits.parse::<u32>() else {
        return false;
    };
    let Some((s_track, s_sep, s_digits)) = parse_speaker_placeholder(src_speaker) else {
        return false;
    };
    if s_track.is_none() && s_sep == ' ' && !s_digits.starts_with('0') {
        return false;
    }
    if s_digits.parse::<u32>().ok() != Some(p_num) {
        return false;
    }
    if let Some(pt) = p_track {
        return s_track.is_some_and(|st| st.eq_ignore_ascii_case(pt));
    }
    true
}

/// Lowercases, collapses whitespace, and folds Polish diacritics to ASCII.
pub fn fold_person_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ą' => 'a',
            'ć' => 'c',
            'ę' => 'e',
            'ł' => 'l',
            'ń' => 'n',
            'ó' => 'o',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            other => other,
        })
        .collect()
}

/// Splits compound person names like `"Aleks i Paulina"`, `"Aleks oraz Paulina"`,
/// `"Aleks and Paulina"`, `"Aleks & Paulina"`, or `"Aleks, Paulina"` into individual names.
/// Single multi-word names like `"Aleksandra Kowalska"` are returned unchanged.
pub fn split_person_names(raw: &str) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    for segment in raw.split([',', '&', ';']) {
        let words: Vec<&str> = segment.split_whitespace().collect();
        let mut current: Vec<&str> = Vec::new();
        for word in words {
            let folded = fold_person_name(word);
            if matches!(folded.as_str(), "i" | "oraz" | "and") {
                // A conjunction never becomes part of a name ("Aleks and I" -> "Aleks").
                if !current.is_empty() {
                    chunks.push(current.join(" "));
                    current.clear();
                }
            } else {
                current.push(word);
            }
        }
        if !current.is_empty() {
            chunks.push(current.join(" "));
        }
    }
    let trim_chars: &[char] = &[
        ' ', '.', ',', ';', ':', '!', '?', '"', '\'', '(', ')', '[', ']',
    ];
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for chunk in chunks {
        let cleaned = chunk.trim_matches(trim_chars).trim().to_string();
        if cleaned.is_empty() {
            continue;
        }
        let key = fold_person_name(&cleaned);
        if !key.is_empty() && seen.insert(key) {
            out.push(cleaned);
        }
    }
    out
}

fn apply_assignee_ids(item: &mut Item, ids: &[String]) {
    match ids.len() {
        0 => {
            item.assignee = None;
            item.assignees.clear();
        }
        1 => {
            item.assignee = Some(ids[0].clone());
            item.assignees.clear();
        }
        _ => {
            item.assignee = Some(ids[0].clone());
            item.assignees = ids.to_vec();
        }
    }
}

fn match_participant_name(name: &str, participants: &[(String, String)]) -> Option<String> {
    let wanted = fold_person_name(name);
    if wanted.is_empty() {
        return None;
    }
    // 1. Exact id or exact folded full name match.
    let exact: Vec<&str> = participants
        .iter()
        .filter(|(id, display)| {
            id.eq_ignore_ascii_case(name.trim()) || fold_person_name(display) == wanted
        })
        .map(|(id, _)| id.as_str())
        .collect();
    if exact.len() == 1 {
        return Some(exact[0].to_string());
    }
    if exact.len() > 1 {
        return None;
    }
    // 2. Single-word given name match against first token of participant's display name.
    if wanted.split_whitespace().count() == 1 {
        let given: Vec<&str> = participants
            .iter()
            .filter(|(_, display)| {
                fold_person_name(display)
                    .split_whitespace()
                    .next()
                    .is_some_and(|first| first == wanted)
            })
            .map(|(id, _)| id.as_str())
            .collect();
        if given.len() == 1 {
            return Some(given[0].to_string());
        }
    }
    None
}

fn is_speaker_unknown_warning(message: &str) -> bool {
    // Only the first-person warning is about the speaker of the source fragment. The joint-task
    // warning ("Speaker was not recognized for joint task") and the "assignee 'Speaker 2' is
    // not a participant" warning concern other people too, so naming the speaker alone must not
    // resolve them.
    message.to_lowercase().contains("unrecognized speaker")
}

fn is_first_person_commitment(quote: &str) -> bool {
    let folded = fold_person_name(quote);
    if folded.is_empty() {
        return false;
    }
    let words: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    const PL_FIRST: &[&str] = &[
        "zrobie",
        "przygotuje",
        "wysle",
        "sprawdze",
        "zamowie",
        "napisze",
        "ogarne",
        "zadzwonie",
        "dopisze",
        "poprawie",
        "zaktualizuje",
        "podesle",
        "przesle",
        "zalatwie",
        "zajme",
        "wezme",
        "biore",
        "zlece",
        "sprawdzam",
        "robie",
    ];
    if words.contains(&"ja")
        && words
            .iter()
            .any(|w| PL_FIRST.contains(w) || *w == "mam" || *w == "to")
    {
        return true;
    }
    // Unambiguous Polish 1st-person forms without "ja" (excluding forms identical to 3rd person without diacritics).
    const PL_FIRST_UNAMBIGUOUS: &[&str] = &[
        "zrobie",
        "sprawdze",
        "zamowie",
        "ogarne",
        "zadzwonie",
        "poprawie",
        "zalatwie",
        "zajme",
        "wezme",
        "biore",
        "zlece",
    ];
    if words.iter().any(|w| PL_FIRST_UNAMBIGUOUS.contains(w)) {
        return true;
    }
    for pair in words.windows(2) {
        if (pair[0] == "i" && matches!(pair[1], "will" | "can"))
            || (pair[0] == "i'll")
            || (pair[0] == "i'm" && pair[1] == "going")
        {
            return true;
        }
    }
    words.contains(&"i'll")
}

fn substitute_labels(text: &str, replacements: &[(String, String)]) -> String {
    let mut pairs: Vec<(&str, &str)> = replacements
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .filter(|(a, b)| !a.is_empty() && a != b)
        .collect();
    if pairs.is_empty() || text.is_empty() {
        return text.to_string();
    }
    pairs.sort_by_key(|pair| std::cmp::Reverse(pair.0.len()));

    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut pos = 0usize;
    let mut prev_char: Option<char> = None;

    while pos < text.len() {
        let rest = &text[pos..];
        let boundary_before = prev_char.is_none_or(|c| !is_word(c));
        let mut matched: Option<(&str, &str)> = None;
        if boundary_before {
            for &(from, to) in &pairs {
                if let Some(tail) = rest.strip_prefix(from) {
                    let after = tail.chars().next();
                    if after.is_none_or(|c| !is_word(c)) {
                        matched = Some((from, to));
                        break;
                    }
                }
            }
        }
        if let Some((from, to)) = matched {
            out.push_str(to);
            prev_char = from.chars().next_back();
            pos += from.len();
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            prev_char = Some(ch);
            pos += ch.len_utf8();
        }
    }
    out
}

fn derive_short_title_from_summary(summary: &str) -> Option<String> {
    let clean: String = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    let first = clean.split(['.', '!', '?']).next().unwrap_or(&clean).trim();
    let trim_chars: &[char] = &['.', ',', '!', '?', ';', ':', '"', '\'', '(', ')', '[', ']'];
    let mut words: Vec<&str> = first
        .split_whitespace()
        .map(|w| w.trim_matches(trim_chars))
        .filter(|w| !w.is_empty())
        .take(8)
        .collect();
    if words.len() < 3 {
        return None;
    }
    while words.len() > 3 && words.join(" ").chars().count() > 70 {
        words.pop();
    }
    let title = words.join(" ");
    (title.chars().count() <= 70).then_some(title)
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn item(id: &str, t: ItemType, text: &str) -> Item {
        Item {
            id: id.into(),
            item_type: t,
            text: text.into(),
            details: None,
            assignee: None,
            assignees: Vec::new(),
            assign_everyone: false,
            assignee_name: None,
            due: None,
            certainty: Certainty {
                assignee: CertaintyLevel::Unknown,
                due: CertaintyLevel::Unknown,
            },
            section: None,
            relates_to: None,
            source: None,
            edited: false,
        }
    }

    pub fn source(verified: bool) -> Source {
        Source {
            track: "app:discord".into(),
            speaker: "alex".into(),
            t_start_ms: 1000,
            t_end_ms: 4000,
            quote: "quote".into(),
            verified,
            match_score: if verified { 0.97 } else { 0.4 },
        }
    }

    pub fn draft(items: Vec<Item>) -> Draft {
        Draft {
            version: 1,
            meeting_id: "m-1".into(),
            cycle: "NOMAD".into(),
            date: "2026-11-13".into(),
            language: Language::En,
            mode: ReportMode::Fixed,
            template: None,
            meeting_type: None,
            sections: vec![],
            summary: "We agreed on the mount.".into(),
            short_title: None,
            short_title_edited: false,
            items,
            status_proposals: vec![],
            warnings: vec![],
            key_screenshots: vec![],
        }
    }

    pub fn proposal(id: &str, target: &str, status: ProposedStatus) -> StatusProposal {
        StatusProposal {
            id: id.into(),
            target: target.into(),
            status,
            reason: "It was reported finished.".into(),
            comment: None,
            source: Some(source(true)),
            decision: Decision::Proposed,
            edited: false,
            confidence: None,
            auto_approved: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn descriptions_and_confidence_are_left_out_when_absent_and_kept_when_present() {
        let mut d = draft(vec![item("i1", ItemType::Task, "Order profiles")]);
        d.status_proposals = vec![proposal("s1", "#12", ProposedStatus::Done)];
        let value = d.to_value();
        assert!(value["items"][0].get("details").is_none());
        assert!(value["status_proposals"][0].get("confidence").is_none());
        assert!(value["status_proposals"][0].get("auto_approved").is_none());

        d.items[0].details = Some("Four 40x40 profiles.".into());
        d.status_proposals[0].confidence = Some(94);
        d.status_proposals[0].decision = Decision::Approved;
        d.status_proposals[0].auto_approved = true;
        assert_eq!(Draft::from_value(&d.to_value()).unwrap(), d);
        d.status_proposals[0].confidence = Some(101);
        assert!(Draft::from_value(&d.to_value()).is_err());
    }

    #[test]
    fn a_speaker_rename_reaches_the_description_of_an_unedited_task_only() {
        let mut plain = item("i1", ItemType::Task, "Order profiles");
        plain.details = Some("Speaker_01 wants four of them.".into());
        let mut edited = plain.clone();
        edited.id = "i2".into();
        edited.edited = true;
        let mut d = draft(vec![plain, edited]);
        let replacements = vec![("Speaker_01".into(), "Marek".into())];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &HashMap::new(),
            previous_voice_to_participant: &HashMap::new(),
            participants: &[],
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };
        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(
            d.items[0].details.as_deref(),
            Some("Marek wants four of them.")
        );
        assert_eq!(
            d.items[1].details.as_deref(),
            Some("Speaker_01 wants four of them.")
        );
    }

    #[test]
    fn draft_round_trips_and_validates() {
        let mut t = item("i1", ItemType::Task, "Design the mount");
        t.assignee = Some("alex".into());
        t.due = Some("2026-11-20".into());
        t.source = Some(source(true));
        let d = draft(vec![t]);
        let value = d.to_value();
        assert!(schema::validate(Schema::Meeting, &value).is_empty());
        assert_eq!(Draft::from_value(&value).unwrap(), d);
    }

    #[test]
    fn assignee_name_round_trips_and_an_old_draft_without_it_loads() {
        let mut t = item("i1", ItemType::Task, "Send the invoice");
        t.assignee_name = Some("Marta Outside".into());
        let d = draft(vec![t]);
        let value = d.to_value();
        assert_eq!(value["items"][0]["assignee_name"], "Marta Outside");
        assert!(schema::validate(Schema::Meeting, &value).is_empty());
        assert_eq!(Draft::from_value(&value).unwrap(), d);

        let old = draft(vec![item("i1", ItemType::Task, "Old task")]);
        let mut value = old.to_value();
        assert!(value["items"][0].get("assignee_name").is_none());
        value["items"][0]
            .as_object_mut()
            .unwrap()
            .remove("assignee_name");
        let loaded = Draft::from_value(&value).unwrap();
        assert_eq!(loaded.items[0].assignee_name, None);
    }

    #[test]
    fn a_draft_without_proposals_has_no_proposals_key() {
        let d = draft(vec![item("i1", ItemType::Note, "x")]);
        assert!(d.to_value().get("status_proposals").is_none());
        // And a document that lacks the key loads with none.
        let loaded = Draft::from_value(&d.to_value()).unwrap();
        assert!(loaded.status_proposals.is_empty());
    }

    #[test]
    fn proposals_round_trip_and_validate() {
        let mut d = draft(vec![item("i1", ItemType::Note, "x")]);
        let mut p = proposal("s1", "#12", ProposedStatus::Done);
        p.decision = Decision::Approved;
        p.comment = Some("Merged today.".into());
        let mut by_hand = proposal("s2", "topic-3", ProposedStatus::Open);
        by_hand.source = None;
        by_hand.edited = true;
        d.status_proposals = vec![p, by_hand];
        let value = d.to_value();
        assert!(
            schema::validate(Schema::Meeting, &value).is_empty(),
            "{value}"
        );
        assert_eq!(value["status_proposals"][0]["decision"], "approved");
        assert_eq!(value["status_proposals"][1]["source"], Value::Null);
        assert_eq!(Draft::from_value(&value).unwrap(), d);
    }

    #[test]
    fn broken_proposals_are_rejected_with_a_path() {
        let mut d = draft(vec![]);
        d.status_proposals = vec![proposal("s1", "#12", ProposedStatus::Done)];
        for (key, bad) in [
            ("id", serde_json::json!("p1")),
            ("status", serde_json::json!("closed")),
            ("decision", serde_json::json!("maybe")),
            ("target", serde_json::json!("")),
        ] {
            let mut value = d.to_value();
            value["status_proposals"][0][key] = bad;
            let issues = Draft::from_value(&value).unwrap_err();
            assert!(
                issues
                    .iter()
                    .any(|i| i.path.starts_with("status_proposals[0]")),
                "{key}: {issues:?}"
            );
        }
        let mut value = d.to_value();
        value["status_proposals"][0]["extra"] = serde_json::json!(true);
        assert!(Draft::from_value(&value).is_err());
    }

    #[test]
    fn invalid_draft_is_rejected_with_a_path() {
        let mut value = draft(vec![item("i1", ItemType::Note, "x")]).to_value();
        value["items"][0]["type"] = serde_json::json!("meme");
        let issues = Draft::from_value(&value).unwrap_err();
        assert!(
            issues.iter().any(|i| i.path == "items[0].type"),
            "{issues:?}"
        );
    }

    #[test]
    fn legacy_draft_without_multi_assignee_or_short_title_deserializes() {
        let legacy = serde_json::json!({
            "version": 1,
            "meeting_id": "m-legacy",
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "en",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Legacy summary.",
            "items": [{
                "id": "i1",
                "type": "task",
                "text": "Ship widget",
                "assignee": "alex",
                "due": null,
                "certainty": {"assignee": "stated", "due": "unknown"},
                "section": null,
                "relates_to": null,
                "source": null,
                "edited": false
            }],
            "warnings": []
        });
        let parsed = Draft::from_value(&legacy).unwrap();
        assert_eq!(parsed.short_title, None);
        assert!(!parsed.short_title_edited);
        assert_eq!(parsed.items[0].assignee.as_deref(), Some("alex"));
        assert!(parsed.items[0].assignees.is_empty());
        assert!(!parsed.items[0].assign_everyone);
        assert_eq!(parsed.items[0].effective_assignees(), vec!["alex"]);
    }

    #[test]
    fn draft_with_short_title_and_short_title_edited_validates_against_schema() {
        let mut d = draft(vec![]);
        d.short_title = Some("Sprint Review".into());
        d.short_title_edited = true;
        let value = d.to_value();
        let round_trip = Draft::from_value(&value).unwrap();
        assert_eq!(round_trip.short_title.as_deref(), Some("Sprint Review"));
        assert!(round_trip.short_title_edited);
    }

    #[test]
    fn split_person_names_splits_conjunctions_and_keeps_full_names() {
        assert_eq!(
            split_person_names("Aleks i Paulina"),
            vec!["Aleks", "Paulina"]
        );
        assert_eq!(
            split_person_names("Aleks oraz Paulina"),
            vec!["Aleks", "Paulina"]
        );
        assert_eq!(
            split_person_names("Aleks and Paulina"),
            vec!["Aleks", "Paulina"]
        );
        assert_eq!(
            split_person_names("Aleks & Paulina"),
            vec!["Aleks", "Paulina"]
        );
        assert_eq!(
            split_person_names("Aleks, Paulina"),
            vec!["Aleks", "Paulina"]
        );
        assert_eq!(
            split_person_names("Aleksandra Kowalska"),
            vec!["Aleksandra Kowalska"]
        );
        assert_eq!(split_person_names("Aleks i Aleks"), vec!["Aleks"]);
        assert_eq!(split_person_names("Aleks and I"), vec!["Aleks"]);
    }

    #[test]
    fn refresh_repoints_speaker_task_when_voice_is_renamed_to_someone_else() {
        let mut task = item("i1", ItemType::Task, "Przygotować prezentację");
        task.assignee = Some("aleks".into());
        task.source = Some(Source {
            track: "system".into(),
            speaker: "system:SPEAKER_03".into(),
            t_start_ms: 1000,
            t_end_ms: 4000,
            quote: "Ja przygotuję prezentację.".into(),
            verified: true,
            match_score: 0.98,
        });
        let mut d = draft(vec![task]);
        let previous = HashMap::from([("system:SPEAKER_03".to_string(), "aleks".to_string())]);
        let current = HashMap::from([("system:SPEAKER_03".to_string(), "paulina".to_string())]);
        let participants = vec![
            ("aleks".into(), "Aleks".into()),
            ("paulina".into(), "Paulina".into()),
        ];
        let replacements: Vec<(String, String)> = vec![];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &current,
            previous_voice_to_participant: &previous,
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };
        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.items[0].assignee.as_deref(), Some("paulina"));
        // Back again.
        let ctx_back = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &previous,
            previous_voice_to_participant: &current,
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };
        assert!(d.refresh_after_speaker_change(&ctx_back));
        assert_eq!(d.items[0].assignee.as_deref(), Some("aleks"));
    }

    #[test]
    fn refresh_ignores_addressee_warning_for_speaker_resolution() {
        let mut task = item("i1", ItemType::Task, "Przygotować prezentację");
        task.source = Some(Source {
            track: "system".into(),
            speaker: "system:SPEAKER_03".into(),
            t_start_ms: 1000,
            t_end_ms: 4000,
            quote: "Paulina, przygotuj prezentację.".into(),
            verified: true,
            match_score: 0.98,
        });
        let mut d = draft(vec![task]);
        d.warnings.push(Warning {
            code: WarningCode::AssigneeUnknown,
            message: "The assignee 'Speaker 2' is not a participant of the cycle: x".into(),
            t_start_ms: Some(1000),
            t_end_ms: Some(4000),
        });
        let mut voice_map = HashMap::new();
        voice_map.insert("system:SPEAKER_03".into(), "aleks".into());
        let participants = vec![("aleks".into(), "Aleks".into())];
        let replacements: Vec<(String, String)> = vec![];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };
        d.refresh_after_speaker_change(&ctx);
        assert_eq!(d.items[0].assignee, None);
    }

    #[test]
    fn refresh_after_speaker_change_resolves_speaker_tasks_outsider_names_and_title() {
        let mut task_speaker = item("i1", ItemType::Task, "Przygotować prezentację");
        task_speaker.source = Some(Source {
            track: "system".into(),
            speaker: "system:SPEAKER_03".into(),
            t_start_ms: 1000,
            t_end_ms: 4000,
            quote: "Ja przygotuję prezentację na jutro.".into(),
            verified: true,
            match_score: 0.98,
        });

        let mut task_compound = item("i2", ItemType::Task, "Sprawdzić budżet");
        task_compound.assignee_name = Some("Aleks i Paulina".into());
        task_compound.certainty.assignee = CertaintyLevel::Stated;
        task_compound.source = Some(Source {
            track: "system".into(),
            speaker: "system:SPEAKER_00".into(),
            t_start_ms: 5000,
            t_end_ms: 8000,
            quote: "Aleks i Paulina sprawdzą budżet.".into(),
            verified: true,
            match_score: 0.99,
        });

        let mut edited_task = item("i3", ItemType::Task, "Zadanie od Speaker 4");
        edited_task.edited = true;
        edited_task.source = Some(Source {
            track: "system".into(),
            speaker: "system:SPEAKER_03".into(),
            t_start_ms: 9000,
            t_end_ms: 11000,
            quote: "Zrobię to sam.".into(),
            verified: true,
            match_score: 0.95,
        });

        let mut d = draft(vec![task_speaker, task_compound, edited_task]);
        d.summary = "Radek i Mówca 4 omówili plan projektu.".into();
        d.short_title = Some("Radek i Mówca 4 plan".into());
        d.warnings.push(Warning {
            code: WarningCode::AssigneeUnknown,
            message: "First-person task with unrecognized speaker - confirm who owns: Przygotować prezentację".into(),
            t_start_ms: Some(1000),
            t_end_ms: Some(4000),
        });

        let replacements = vec![
            ("Speaker 4".into(), "Aleks".into()),
            ("Mówca 4".into(), "Aleks".into()),
        ];
        let mut voice_map = HashMap::new();
        voice_map.insert("system:SPEAKER_03".into(), "aleks".into());
        let participants = vec![
            ("radek".into(), "Radek".into()),
            ("aleks".into(), "Aleks".into()),
            ("paulina".into(), "Paulina".into()),
        ];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: true,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.summary, "Radek i Aleks omówili plan projektu.");
        assert_eq!(d.short_title.as_deref(), Some("Radek i Aleks plan"));
        // Task 1: resolved from speaker voice_id + first-person quote, warning cleared.
        assert_eq!(d.items[0].assignee.as_deref(), Some("aleks"));
        assert_eq!(d.items[0].certainty.assignee, CertaintyLevel::Stated);
        assert!(d.warnings.is_empty());
        // Task 2: compound "Aleks i Paulina" split and resolved to both participants.
        assert_eq!(d.items[1].assignee.as_deref(), Some("aleks"));
        assert_eq!(d.items[1].assignees, vec!["aleks", "paulina"]);
        assert_eq!(d.items[1].assignee_name, None);
        // Task 3: hand-edited item was untouched.
        assert_eq!(d.items[2].text, "Zadanie od Speaker 4");
        assert_eq!(d.items[2].assignee, None);
    }

    #[test]
    fn refresh_after_speaker_change_replaces_underscore_labels_in_assignee_name_proposals_and_warnings(
    ) {
        let mut task = item("i1", ItemType::Task, "Speaker_01 prepares deployment");
        task.assignee_name = Some("Speaker_01".into());
        let mut joint = item("i2", ItemType::Task, "Speaker_04 reviews checklist");
        joint.source = Some(Source {
            track: "system".into(),
            speaker: "system:SPEAKER_04".into(),
            t_start_ms: 5000,
            t_end_ms: 7000,
            quote: "Ok, let's check.".into(),
            verified: true,
            match_score: 0.9,
        });
        let mut d = draft(vec![task, joint]);
        d.summary = "Speaker_01 and Speaker_04 aligned on the release.".into();
        d.short_title = Some("Speaker_01 and Speaker_04 release".into());
        d.status_proposals.push(StatusProposal {
            id: "s1".into(),
            target: "#12".into(),
            status: ProposedStatus::Done,
            reason: "Speaker_01 confirmed it is done.".into(),
            comment: Some("Closed by Speaker_01".into()),
            source: None,
            decision: Decision::Proposed,
            edited: false,
            confidence: None,
            auto_approved: false,
        });
        d.warnings.push(Warning {
            code: WarningCode::AssigneeUnknown,
            message: "Speaker was not recognized for joint task - confirm assignees for: Speaker_04 reviews checklist".into(),
            t_start_ms: Some(5000),
            t_end_ms: Some(7000),
        });
        d.warnings.push(Warning {
            code: WarningCode::QuoteUnverified,
            message: "Could not verify quote from Speaker_01".into(),
            t_start_ms: None,
            t_end_ms: None,
        });

        let replacements = vec![
            ("Speaker_01".into(), "Marek".into()),
            ("Speaker_04".into(), "Ewa".into()),
        ];
        let mut voice_map = HashMap::new();
        voice_map.insert("system:SPEAKER_01".into(), "p_marek".into());
        voice_map.insert("system:SPEAKER_04".into(), "p_ewa".into());
        let participants = vec![
            ("p_marek".into(), "Marek".into()),
            ("p_ewa".into(), "Ewa".into()),
        ];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: true,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.short_title.as_deref(), Some("Marek and Ewa release"));
        assert_eq!(d.summary, "Marek and Ewa aligned on the release.");
        assert_eq!(d.items[0].text, "Marek prepares deployment");
        assert_eq!(d.items[0].assignee.as_deref(), Some("p_marek"));
        assert_eq!(d.items[0].assignee_name, None);
        assert_eq!(d.items[1].text, "Ewa reviews checklist");
        // A joint task is never resolved by naming only the speaker of its fragment.
        assert_eq!(d.items[1].assignee, None);
        assert_eq!(d.status_proposals[0].reason, "Marek confirmed it is done.");
        assert_eq!(
            d.status_proposals[0].comment.as_deref(),
            Some("Closed by Marek")
        );
        // The joint-task warning stays (labels replaced); the other warning had its label replaced.
        assert_eq!(d.warnings.len(), 2);
        assert_eq!(
            d.warnings[0].message,
            "Speaker was not recognized for joint task - confirm assignees for: Ewa reviews checklist"
        );
        assert_eq!(d.warnings[1].message, "Could not verify quote from Marek");
    }

    #[test]
    fn refresh_after_speaker_change_handles_unknown_speaker_without_profile_single_and_multi() {
        let mut single = item("i1", ItemType::Task, "Speaker_01 prepares slides");
        single.assignee_name = Some("Speaker_01".into());

        let mut multi_unmatched = item("i2", ItemType::Task, "Speaker_01 and Speaker_02 test");
        multi_unmatched.assignee_name = Some("Speaker_01 i Speaker_02".into());

        let mut multi_mixed = item("i3", ItemType::Task, "Speaker_01 and Ewa review");
        multi_mixed.assignee_name = Some("Speaker_01 i Ewa".into());

        let mut d = draft(vec![single, multi_unmatched, multi_mixed]);
        let replacements = vec![
            ("Speaker_01".into(), "Guest Alex".into()),
            ("Speaker_02".into(), "Guest Bob".into()),
        ];
        // Only Ewa has a profile; Guest Alex and Guest Bob have NO profile in `participants`.
        let participants = vec![("p_ewa".into(), "Ewa".into())];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &HashMap::new(),
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        // Single assignee without profile: label replaced in assignee_name, no raw Speaker_01 left.
        assert_eq!(d.items[0].assignee, None);
        assert_eq!(d.items[0].assignee_name.as_deref(), Some("Guest Alex"));
        assert_eq!(d.items[0].text, "Guest Alex prepares slides");
        // Multi assignee where neither has a profile: both labels replaced in assignee_name.
        assert_eq!(d.items[1].assignee, None);
        assert_eq!(
            d.items[1].assignee_name.as_deref(),
            Some("Guest Alex, Guest Bob")
        );
        // Mixed multi assignee: matched profile moves to assignee, unmatched stays in assignee_name.
        assert_eq!(d.items[2].assignee.as_deref(), Some("p_ewa"));
        assert_eq!(d.items[2].assignee_name.as_deref(), Some("Guest Alex"));
    }

    #[test]
    fn refresh_after_speaker_change_preserves_edited_and_avoids_prefix_collision() {
        let mut t1 = item("i1", ItemType::Task, "Speaker_1 helps Speaker_10");
        t1.assignee_name = Some("Speaker_1 i Speaker_10".into());
        let mut edited_item = item("i2", ItemType::Task, "Speaker_1 custom edited text");
        edited_item.assignee_name = Some("Speaker_1".into());
        edited_item.edited = true;

        let mut d = draft(vec![t1, edited_item]);
        d.status_proposals.push(StatusProposal {
            id: "s1".into(),
            target: "#12".into(),
            status: ProposedStatus::Done,
            reason: "Speaker_1 and Speaker_10 agreed.".into(),
            comment: Some("Note by Speaker_10 and Speaker_1".into()),
            source: None,
            decision: Decision::Proposed,
            edited: false,
            confidence: None,
            auto_approved: false,
        });
        d.status_proposals.push(StatusProposal {
            id: "s2".into(),
            target: "#13".into(),
            status: ProposedStatus::Open,
            reason: "Speaker_1 edited reason".into(),
            comment: Some("Speaker_1 edited comment".into()),
            source: None,
            decision: Decision::Approved,
            edited: true,
            confidence: None,
            auto_approved: false,
        });
        d.warnings.push(Warning {
            code: WarningCode::QuoteUnverified,
            message: "Speaker_10 and Speaker_1 mentioned".into(),
            t_start_ms: None,
            t_end_ms: None,
        });

        let replacements = vec![("Speaker_1".into(), "Ola".into())];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &HashMap::new(),
            previous_voice_to_participant: &HashMap::new(),
            participants: &[],
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        // Prefix collision: Speaker_10 must NEVER be turned into Ola0.
        assert_eq!(d.items[0].text, "Ola helps Speaker_10");
        assert_eq!(d.items[0].assignee_name.as_deref(), Some("Ola, Speaker_10"));
        assert_eq!(d.status_proposals[0].reason, "Ola and Speaker_10 agreed.");
        assert_eq!(
            d.status_proposals[0].comment.as_deref(),
            Some("Note by Speaker_10 and Ola")
        );
        assert_eq!(d.warnings[0].message, "Speaker_10 and Ola mentioned");

        // Edited items and edited status proposals must stay untouched.
        assert_eq!(d.items[1].text, "Speaker_1 custom edited text");
        assert_eq!(d.items[1].assignee_name.as_deref(), Some("Speaker_1"));
        assert_eq!(d.status_proposals[1].reason, "Speaker_1 edited reason");
        assert_eq!(
            d.status_proposals[1].comment.as_deref(),
            Some("Speaker_1 edited comment")
        );
    }

    #[test]
    fn refresh_resolves_speaker_placeholder_assignee_when_voice_is_named() {
        let mut task = item("i001", ItemType::Task, "Handle the migration");
        task.assignee = None;
        task.assignees.clear();
        task.assignee_name = Some("Speaker_11".into());
        task.certainty.assignee = CertaintyLevel::Unknown;
        task.source = Some(Source {
            track: "sys".into(),
            speaker: "sys:SPEAKER_11".into(),
            t_start_ms: 5_000,
            t_end_ms: 8_000,
            quote: "Will handle the migration.".into(),
            verified: true,
            match_score: 0.95,
        });
        let mut d = draft(vec![task]);

        let mut voice_map = HashMap::new();
        voice_map.insert("sys:SPEAKER_11".to_string(), "alex".to_string());
        let participants = vec![("alex".to_string(), "Alex Example".to_string())];
        let ctx = SpeakerRefreshContext {
            replacements: &[],
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.items[0].assignee.as_deref(), Some("alex"));
        assert_eq!(d.items[0].assignee_name, None);
        assert_eq!(d.items[0].certainty.assignee, CertaintyLevel::Inferred);
    }

    #[test]
    fn refresh_does_not_let_speaker_a_steal_task_assigned_to_unnamed_speaker_b() {
        let mut task = item("i001", ItemType::Task, "Run database migration");
        task.assignee = None;
        task.assignees.clear();
        task.assignee_name = Some("Speaker_01".into());
        task.certainty.assignee = CertaintyLevel::Unknown;
        task.source = Some(Source {
            track: "mic".into(),
            speaker: "mic:SPEAKER_00".into(),
            t_start_ms: 1_000,
            t_end_ms: 4_000,
            quote: "Speaker_01 will run the database migration.".into(),
            verified: true,
            match_score: 0.95,
        });
        let mut d = draft(vec![task]);

        // Only Speaker_00 (Alice) is named so far; Speaker_01 is still unnamed.
        let mut voice_map = HashMap::new();
        voice_map.insert("mic:SPEAKER_00".to_string(), "alice".to_string());
        let participants = vec![("alice".to_string(), "Alice Example".to_string())];
        let ctx = SpeakerRefreshContext {
            replacements: &[],
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(!d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.items[0].assignee, None);
        assert_eq!(d.items[0].assignee_name.as_deref(), Some("Speaker_01"));

        // Once Speaker_01 (Bob) is named, the task resolves to Bob even though Alice spoke it.
        voice_map.insert("sys:SPEAKER_01".to_string(), "bob".to_string());
        let participants_both = vec![
            ("alice".to_string(), "Alice Example".to_string()),
            ("bob".to_string(), "Bob Example".to_string()),
        ];
        let ctx2 = SpeakerRefreshContext {
            replacements: &[],
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants_both,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx2));
        assert_eq!(d.items[0].assignee.as_deref(), Some("bob"));
        assert_eq!(d.items[0].assignee_name, None);
    }

    #[test]
    fn refresh_resolves_placeholder_without_source_and_skips_edited_items() {
        let mut no_source = item("i001", ItemType::Task, "Prepare release notes");
        no_source.assignee = None;
        no_source.assignees.clear();
        no_source.assignee_name = Some("Speaker_00".into());
        no_source.source = None;

        let mut edited = item("i002", ItemType::Task, "Edited task");
        edited.assignee = None;
        edited.assignees.clear();
        edited.assignee_name = Some("Speaker_00".into());
        edited.source = None;
        edited.edited = true;

        let mut d = draft(vec![no_source, edited]);

        let mut voice_map = HashMap::new();
        voice_map.insert("sys:SPEAKER_00".to_string(), "alice".to_string());
        let participants = vec![("alice".to_string(), "Alice Example".to_string())];
        let ctx = SpeakerRefreshContext {
            replacements: &[],
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.items[0].assignee.as_deref(), Some("alice"));
        assert_eq!(d.items[0].assignee_name, None);
        // Edited item must remain untouched.
        assert_eq!(d.items[1].assignee, None);
        assert_eq!(d.items[1].assignee_name.as_deref(), Some("Speaker_00"));
    }

    #[test]
    fn refresh_placeholder_respects_track_prefix_on_collision() {
        let mut bare = item("i001", ItemType::Task, "Bare placeholder");
        bare.assignee = None;
        bare.assignee_name = Some("Speaker_00".into());

        let mut sys_prefixed = item("i002", ItemType::Task, "Sys placeholder");
        sys_prefixed.assignee = None;
        sys_prefixed.assignee_name = Some("sys:Speaker_00".into());

        let mut d = draft(vec![bare, sys_prefixed]);

        let mut voice_map = HashMap::new();
        voice_map.insert("mic:SPEAKER_00".to_string(), "alice".to_string());
        voice_map.insert("sys:SPEAKER_00".to_string(), "bob".to_string());
        let participants = vec![
            ("alice".to_string(), "Alice Example".to_string()),
            ("bob".to_string(), "Bob Example".to_string()),
        ];
        let ctx = SpeakerRefreshContext {
            replacements: &[],
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        // Ambiguous unprefixed placeholder must not pick the wrong track.
        assert_eq!(d.items[0].assignee, None);
        assert_eq!(d.items[0].assignee_name.as_deref(), Some("Speaker_00"));
        // Track-prefixed placeholder resolves deterministically.
        assert_eq!(d.items[1].assignee.as_deref(), Some("bob"));
        assert_eq!(d.items[1].assignee_name, None);
    }

    #[test]
    fn refresh_bare_placeholder_is_not_resolved_when_its_number_collides_with_an_unnamed_voice() {
        // system:SPEAKER_01 is named, mic:SPEAKER_01 is not: a bare "Speaker_01" could be either.
        let mut bare = item("i001", ItemType::Task, "Bare placeholder");
        bare.assignee = None;
        bare.assignee_name = Some("Speaker_01".into());
        let mut prefixed = item("i002", ItemType::Task, "Prefixed placeholder");
        prefixed.assignee = None;
        prefixed.assignee_name = Some("system:Speaker_01".into());
        let mut d = draft(vec![bare, prefixed]);

        let voice_map = HashMap::from([("system:SPEAKER_01".to_string(), "alice".to_string())]);
        let participants = vec![("alice".to_string(), "Alice Example".to_string())];
        let colliding = HashSet::from([1u32]);
        let ctx = SpeakerRefreshContext {
            replacements: &[],
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &colliding,
        };
        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.items[0].assignee, None);
        assert_eq!(d.items[0].assignee_name.as_deref(), Some("Speaker_01"));
        assert_eq!(d.items[1].assignee.as_deref(), Some("alice"));
        assert_eq!(d.items[1].assignee_name, None);
    }

    #[test]
    fn refresh_resolves_localized_placeholder_via_source_and_ambiguous_name_via_voice_map() {
        // 1) Localized "Speaker 4" placeholder on a first-person task resolves via source.speaker
        //    even when replacements do not carry "Speaker 4".
        let mut localized = item("i001", ItemType::Task, "Prepare the presentation");
        localized.assignee = None;
        localized.assignee_name = Some("Speaker 4".into());
        localized.certainty.assignee = CertaintyLevel::Unknown;
        localized.source = Some(Source {
            track: "system".into(),
            speaker: "system:SPEAKER_03".into(),
            t_start_ms: 1_000,
            t_end_ms: 4_000,
            quote: "I will prepare the presentation.".into(),
            verified: true,
            match_score: 0.95,
        });

        // 2) Diarization placeholder "Speaker_01" resolves directly via voice_to_participant
        //    BEFORE label substitution, even when participant display names are duplicated.
        let mut ambiguous = item("i002", ItemType::Task, "Deploy the service");
        ambiguous.assignee = None;
        ambiguous.assignee_name = Some("Speaker_01".into());
        ambiguous.certainty.assignee = CertaintyLevel::Unknown;

        // 3) Unnamed speaker placeholder "Speaker_02" stays as label until that speaker is named.
        let mut unnamed = item("i003", ItemType::Task, "Write release notes");
        unnamed.assignee = None;
        unnamed.assignee_name = Some("Speaker_02".into());
        unnamed.certainty.assignee = CertaintyLevel::Unknown;

        let mut d = draft(vec![localized, ambiguous, unnamed]);

        let mut voice_map = HashMap::new();
        voice_map.insert("system:SPEAKER_03".to_string(), "jan".to_string());
        voice_map.insert("system:SPEAKER_01".to_string(), "alice-1".to_string());
        let participants = vec![
            ("jan".to_string(), "Jan Kowalski".to_string()),
            ("alice-1".to_string(), "Alice".to_string()),
            ("alice-2".to_string(), "Alice".to_string()),
        ];
        let replacements = vec![("Speaker_01".to_string(), "Alice".to_string())];
        let ctx = SpeakerRefreshContext {
            replacements: &replacements,
            voice_to_participant: &voice_map,
            previous_voice_to_participant: &HashMap::new(),
            participants: &participants,
            update_short_title: false,
            colliding_numbers: &HashSet::new(),
        };

        assert!(d.refresh_after_speaker_change(&ctx));
        assert_eq!(d.items[0].assignee.as_deref(), Some("jan"));
        assert_eq!(d.items[0].assignee_name, None);
        assert_eq!(d.items[0].certainty.assignee, CertaintyLevel::Stated);

        assert_eq!(d.items[1].assignee.as_deref(), Some("alice-1"));
        assert_eq!(d.items[1].assignee_name, None);
        assert_eq!(d.items[1].certainty.assignee, CertaintyLevel::Inferred);

        assert_eq!(d.items[2].assignee, None);
        assert_eq!(d.items[2].assignee_name.as_deref(), Some("Speaker_02"));
    }
}
