//! The draft report of a meeting as the application edits it.
//!
//! The worker writes `work/draft.json` (`schemas/meeting.schema.json`) and, next to it,
//! `work/draft.base.sha256`: the lowercase hex SHA-256 of the exact bytes it wrote. The user
//! then changes items and sections in the editor; every change is saved into the same file
//! (touched items get `edited: true`). A draft has user edits when an item is marked edited
//! or when the bytes of `draft.json` no longer match the recorded hash (a deleted item or a
//! renamed section marks nothing, but changes the bytes). The next run of `reduce` then does
//! not overwrite the file: it writes `work/draft.new.json` instead, see
//! [`DraftFiles::accept_new_draft`].
//!
//! The operations are plain functions on a [`cycle_store::Draft`]: they validate, change
//! the draft in memory and fail without changing anything. [`DraftFiles`] loads and saves
//! the file; saving is atomic and refuses a document that does not validate.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use cycle_store::draft::MAX_DETAILS_CHARS;
use cycle_store::schema::{self, is_identifier};
use cycle_store::time::is_iso_date;
use cycle_store::{
    Certainty, CertaintyLevel, Decision, Draft, Item, ItemType, Language, Participant,
    ProposedStatus, RenderOptions, ReportMode, Schema, Section, StatusProposal, ValidationIssue,
    Variant,
};
use serde_json::Value;

/// Name of the draft written by the worker and edited by the user.
pub const DRAFT_FILE: &str = "draft.json";
/// Name of the draft a re-run of `reduce` writes when the draft has user edits.
pub const NEW_DRAFT_FILE: &str = "draft.new.json";
/// Hash of the bytes of the draft as `reduce` wrote it (lowercase hex SHA-256).
pub const BASE_HASH_FILE: &str = "draft.base.sha256";
/// The rendered report the user edited by hand; it counts as an edit of the draft.
pub const REPORT_EDITED_FILE: &str = "report.edited.md";
/// The neutral summary the user edited by hand; it counts as an edit of the draft as well.
pub const NEUTRAL_EDITED_FILE: &str = "neutral.edited.md";

#[derive(Debug, thiserror::Error)]
pub enum DraftError {
    #[error("the draft is not ready for this meeting")]
    NotReady,
    #[error("there is no newer draft to accept")]
    NoNewDraft,
    #[error("no such item: {0}")]
    NoItem(String),
    #[error("no such section: {0}")]
    NoSection(String),
    #[error("no such status change: {0}")]
    NoProposal(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("invalid draft: {0}")]
    Schema(String),
}

fn schema_error(issues: Vec<ValidationIssue>) -> DraftError {
    let first: Vec<String> = issues.iter().take(3).map(|i| i.to_string()).collect();
    DraftError::Schema(first.join("; "))
}

// ----- files -----------------------------------------------------------------------------

/// The draft files of one meeting, under `<meeting dir>/work`.
pub struct DraftFiles {
    work: PathBuf,
}

impl DraftFiles {
    pub fn new(meeting_dir: &Path) -> Self {
        Self {
            work: meeting_dir.join("work"),
        }
    }

    fn path(&self) -> PathBuf {
        self.work.join(DRAFT_FILE)
    }

    fn new_path(&self) -> PathBuf {
        self.work.join(NEW_DRAFT_FILE)
    }

    fn base_path(&self) -> PathBuf {
        self.work.join(BASE_HASH_FILE)
    }

    /// Whether a draft exists.
    pub fn exists(&self) -> bool {
        self.path().is_file()
    }

    /// Whether a re-run of `reduce` left a newer draft next to the edited one.
    pub fn has_new_draft(&self) -> bool {
        self.new_path().is_file()
    }

    /// Loads and validates `draft.json`.
    pub fn load(&self) -> Result<Draft, DraftError> {
        read_draft(&self.path())
    }

    /// Loads and validates `draft.new.json`.
    pub fn load_new(&self) -> Result<Draft, DraftError> {
        match read_draft(&self.new_path()) {
            Err(DraftError::NotReady) => Err(DraftError::NoNewDraft),
            other => other,
        }
    }

    /// Validates and writes `draft.json` through a temporary file and a rename, so a crash
    /// never leaves a truncated draft.
    pub fn save(&self, draft: &Draft) -> Result<(), DraftError> {
        write_draft(&self.path(), draft)
    }

    /// The draft, `None` when there is no `draft.json` yet; a file that cannot be read or does
    /// not validate is an error, never "no draft".
    pub fn load_if_present(&self) -> Result<Option<Draft>, DraftError> {
        if !self.exists() {
            return Ok(None);
        }
        self.load().map(Some)
    }

    /// Validates and writes `draft.new.json` (same atomic write as [`Self::save`]).
    pub fn save_new(&self, draft: &Draft) -> Result<(), DraftError> {
        write_draft(&self.new_path(), draft)
    }

    /// Whether the user changed anything in the draft: an item is marked `edited`, or the
    /// bytes of `draft.json` differ from the hash `reduce` recorded in `draft.base.sha256`.
    /// Without that file only the marks count. `false` when there is no draft.
    pub fn has_user_edits(&self) -> Result<bool, DraftError> {
        let hand_edited = [REPORT_EDITED_FILE, NEUTRAL_EDITED_FILE]
            .iter()
            .any(|name| self.work.join(name).is_file());
        if self.exists() && hand_edited {
            return Ok(true);
        }
        self.has_draft_edits()
    }

    /// [`Self::has_user_edits`] without the hand-edited texts: only `draft.json` itself. For
    /// code that rewrites the draft and keeps the recorded hash in step (speaker names).
    pub fn has_draft_edits(&self) -> Result<bool, DraftError> {
        let bytes = match fs::read(self.path()) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let text = String::from_utf8_lossy(&bytes);
        let draft = Draft::from_json_str(&text).map_err(schema_error)?;
        if has_edited_items(&draft) {
            return Ok(true);
        }
        Ok(match self.recorded_hash() {
            Some(recorded) => recorded != sha256_hex(&bytes),
            None => false,
        })
    }

    /// The hash `reduce` (or an accepted new draft) recorded, when there is one.
    fn recorded_hash(&self) -> Option<String> {
        let text = fs::read_to_string(self.base_path()).ok()?;
        let hash = text.trim().to_ascii_lowercase();
        (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hash)
    }

    /// Loads the draft, applies `change` and saves the result. Nothing is written when
    /// `change` fails.
    pub fn edit<T>(
        &self,
        change: impl FnOnce(&mut Draft) -> Result<T, DraftError>,
    ) -> Result<T, DraftError> {
        let mut draft = self.load()?;
        let out = change(&mut draft)?;
        self.save(&draft)?;
        Ok(out)
    }

    /// Replaces `draft.json` by `draft.new.json` (the user chose the new extraction over
    /// their edited draft). The new draft is validated first and the old one is replaced
    /// atomically; `draft.new.json` is gone afterwards.
    ///
    /// The new draft counts as untouched afterwards: `draft.base.sha256` gets its hash. The
    /// hash is written first, so a crash in between leaves the old draft protected (it does
    /// not match the new hash).
    pub fn accept_new_draft(&self) -> Result<Draft, DraftError> {
        let draft = self.load_new()?;
        let bytes = fs::read(self.new_path())?;
        write_bytes(&self.base_path(), sha256_hex(&bytes).as_bytes())?;
        fs::rename(self.new_path(), self.path())?;
        Ok(draft)
    }

    /// Throws `draft.new.json` away and keeps the edited draft. The recorded hash stays, so
    /// the kept draft is still known to differ from what `reduce` wrote and a later re-run
    /// does not overwrite it.
    pub fn discard_new_draft(&self) -> Result<bool, DraftError> {
        match fs::remove_file(self.new_path()) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Substitutes speaker labels (e.g. `"Speaker 1"` -> `"Alice"`) in the draft's stored
    /// `summary` (description) and, when `update_short_title` is true, in `short_title`.
    /// Preserves the untouched-draft hash when the draft had no user edits beforehand.
    /// Returns `Ok(true)` if the draft changed and was saved.
    pub fn refresh_speaker_names(
        &self,
        replacements: &[(String, String)],
        update_short_title: bool,
    ) -> Result<bool, DraftError> {
        if replacements.is_empty() || !self.exists() {
            return Ok(false);
        }
        let had_edits = self.has_draft_edits()?;
        let mut draft = self.load()?;
        let mut changed = false;

        let new_summary = substitute_speaker_labels(&draft.summary, replacements);
        if new_summary != draft.summary {
            draft.summary = new_summary;
            changed = true;
        }
        if update_short_title && !draft.short_title_edited {
            if let Some(st) = draft.short_title.as_deref() {
                let new_st = substitute_speaker_labels(st, replacements);
                if new_st != st {
                    draft.short_title = Some(new_st);
                    changed = true;
                }
            }
        }
        if !changed {
            return Ok(false);
        }
        self.save(&draft)?;
        if !had_edits && self.base_path().is_file() {
            let bytes = fs::read(self.path())?;
            write_bytes(&self.base_path(), sha256_hex(&bytes).as_bytes())?;
        }
        Ok(true)
    }
}

/// Replaces whole-token occurrences of each `(from, to)` pair in `text` in a single
/// left-to-right pass, longest `from` first, so `"Speaker 10"` is matched before `"Speaker 1"`
/// and overlapping replacements (e.g. `("Alice", "Bob")` and `("Bob", "Charlie")`) never
/// cause double substitution.
pub fn substitute_speaker_labels(text: &str, replacements: &[(String, String)]) -> String {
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

/// Whether a stored meeting title looks auto-generated: empty, a default timestamp title
/// (`Meeting YYYY-MM-DD HH:MM` / `Spotkanie YYYY-MM-DD HH:MM`), or a title containing a generic
/// speaker label (`Speaker <N>` / `Mówca <N>`). Hand-edited titles are protected separately by
/// the stored `title_edited` / `short_title_edited` flags.
pub fn is_auto_generated_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    for prefix in ["Meeting ", "Spotkanie "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            // YYYY-MM-DD HH:MM (16 bytes)
            let b = rest.as_bytes();
            if b.len() == 16
                && b[4] == b'-'
                && b[7] == b'-'
                && b[10] == b' '
                && b[13] == b':'
                && b.iter()
                    .enumerate()
                    .all(|(i, c)| matches!(i, 4 | 7 | 10 | 13) || c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    contains_generic_speaker_label(trimmed)
}

fn contains_generic_speaker_label(text: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let capitalized_prefixes = ["Speaker", "SPEAKER", "Mówca", "MÓWCA", "Mowca", "MOWCA"];
    let lowercase_underscore_prefixes = ["speaker", "mówca", "mowca"];

    for (prefixes, allow_space_or_hyphen) in [
        (&capitalized_prefixes[..], true),
        (&lowercase_underscore_prefixes[..], false),
    ] {
        for prefix in prefixes {
            let mut offset = 0;
            while let Some(rel) = text[offset..].find(prefix) {
                let start = offset + rel;
                let before_ok = text[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !is_word(c) && c != '-');
                let after_prefix = &text[start + prefix.len()..];
                if before_ok {
                    if let Some(sep) = after_prefix.chars().next() {
                        let sep_ok =
                            sep == '_' || (allow_space_or_hyphen && matches!(sep, ' ' | '-'));
                        if sep_ok {
                            let after_sep = &after_prefix[sep.len_utf8()..];
                            let digits =
                                after_sep.bytes().take_while(|b| b.is_ascii_digit()).count();
                            let after_ok = after_sep[digits..]
                                .chars()
                                .next()
                                .is_none_or(|c| !is_word(c));
                            if digits > 0 && after_ok {
                                return true;
                            }
                        }
                    }
                }
                offset = start + prefix.len();
            }
        }
    }
    false
}

fn read_draft(path: &Path) -> Result<Draft, DraftError> {
    match fs::read_to_string(path) {
        Ok(text) => Draft::from_json_str(&text).map_err(schema_error),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(DraftError::NotReady),
        Err(e) => Err(e.into()),
    }
}

fn write_draft(path: &Path, draft: &Draft) -> Result<(), DraftError> {
    let value: Value = draft.to_value();
    let issues = schema::validate(Schema::Meeting, &value);
    if !issues.is_empty() {
        return Err(schema_error(issues));
    }
    let bytes = serde_json::to_vec_pretty(&value).map_err(std::io::Error::other)?;
    write_bytes(path, &bytes)?;
    Ok(())
}

/// Writes `bytes` through a temporary file with a name of its own (the process, a counter),
/// so two writers never share one, and renames it over `path`.
fn write_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(
        "{name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether an item of the draft is marked as edited, or a status change was decided or
/// edited. This is only one of the signs of user edits; see [`DraftFiles::has_user_edits`]
/// for the whole check.
pub fn has_edited_items(draft: &Draft) -> bool {
    draft.short_title_edited
        || draft.items.iter().any(|i| i.edited)
        || draft
            .status_proposals
            .iter()
            .any(StatusProposal::touched_by_user)
}

// ----- item operations -------------------------------------------------------------------

/// The changes of one item. `None` leaves a field as it is. `details`, `assignee` and `due` are
/// double options: `Some(None)` clears the value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemPatch {
    pub text: Option<String>,
    /// Description of a task; an empty text clears it like `Some(None)`.
    pub details: Option<Option<String>>,
    pub assignee: Option<Option<String>>,
    /// Full list of participant ids when setting multiple assignees (or clearing with empty vec).
    pub assignees: Option<Vec<String>>,
    /// When `Some(true)`, assigns the item to everyone in the project.
    pub assign_everyone: Option<bool>,
    pub due: Option<Option<String>>,
}

fn find(draft: &Draft, id: &str) -> Result<usize, DraftError> {
    draft
        .items
        .iter()
        .position(|i| i.id == id)
        .ok_or_else(|| DraftError::NoItem(id.to_string()))
}

fn check_section(draft: &Draft, section: Option<&str>) -> Result<(), DraftError> {
    match section {
        Some(id) if !draft.sections.iter().any(|s| s.id == id) => {
            Err(DraftError::NoSection(id.to_string()))
        }
        _ => Ok(()),
    }
}

/// Certainty after the user decided a value: stated when there is one, unknown when the
/// user cleared it.
fn decided(value: &Option<String>) -> CertaintyLevel {
    if value.is_some() {
        CertaintyLevel::Stated
    } else {
        CertaintyLevel::Unknown
    }
}

/// Changes the text, assignee or due date of an item. A value the user sets counts as
/// stated: the certainty of that field becomes `stated` (`unknown` when the user clears
/// it). The item is marked as edited.
pub fn update_item(draft: &mut Draft, id: &str, patch: &ItemPatch) -> Result<(), DraftError> {
    let index = find(draft, id)?;
    if let Some(text) = &patch.text {
        if text.trim().is_empty() {
            return Err(DraftError::Invalid(
                "the text of an item cannot be empty".into(),
            ));
        }
    }
    let details = patch.details.as_ref().map(|d| {
        d.as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
    });
    if let Some(Some(text)) = &details {
        if draft.items[index].item_type != ItemType::Task {
            return Err(DraftError::Invalid("only a task has a description".into()));
        }
        if text.chars().count() > MAX_DETAILS_CHARS {
            return Err(DraftError::Invalid(format!(
                "the description is longer than {MAX_DETAILS_CHARS} characters"
            )));
        }
    }
    if let Some(Some(due)) = &patch.due {
        if !is_iso_date(due) {
            return Err(DraftError::Invalid(format!(
                "the due date {due:?} is not YYYY-MM-DD"
            )));
        }
    }
    if let Some(Some(who)) = &patch.assignee {
        if who.trim().is_empty() {
            return Err(DraftError::Invalid(
                "the assignee cannot be an empty id".into(),
            ));
        }
    }
    if let Some(list) = &patch.assignees {
        if list.iter().any(|w| w.trim().is_empty()) {
            return Err(DraftError::Invalid(
                "an assignee cannot be an empty id".into(),
            ));
        }
    }
    let item = &mut draft.items[index];
    let mut touched = false;
    if let Some(text) = &patch.text {
        item.text = text.trim().to_string();
        touched = true;
    }
    if let Some(details) = details {
        item.details = details;
        touched = true;
    }
    if patch.assign_everyone == Some(true) {
        item.assign_everyone = true;
        item.assignee = None;
        item.assignees.clear();
        item.assignee_name = None;
        item.certainty.assignee = CertaintyLevel::Stated;
        touched = true;
    } else if let Some(list) = &patch.assignees {
        let mut deduped: Vec<String> = Vec::new();
        for id in list {
            let trimmed = id.trim().to_string();
            if !deduped.contains(&trimmed) {
                deduped.push(trimmed);
            }
        }
        item.assign_everyone = false;
        item.assignee = deduped.first().cloned();
        item.assignees = if deduped.len() > 1 {
            deduped
        } else {
            Vec::new()
        };
        item.assignee_name = None;
        item.certainty.assignee = decided(&item.assignee);
        touched = true;
    } else if let Some(assignee) = &patch.assignee {
        item.assign_everyone = false;
        item.assignee = assignee.clone();
        item.assignees.clear();
        item.assignee_name = None;
        item.certainty.assignee = decided(&item.assignee);
        touched = true;
    } else if patch.assign_everyone == Some(false) {
        item.assign_everyone = false;
        item.certainty.assignee = decided(&item.assignee);
        touched = true;
    }
    if let Some(due) = &patch.due {
        item.due = due.clone();
        item.certainty.due = decided(&item.due);
        touched = true;
    }
    if touched {
        item.edited = true;
    }
    Ok(())
}

/// Moves an item to a section (`None`: no section) and, with `before`, in front of another
/// item of that section; without it the item goes last. The item is marked as edited.
pub fn move_item(
    draft: &mut Draft,
    id: &str,
    section: Option<&str>,
    before: Option<&str>,
) -> Result<(), DraftError> {
    let index = find(draft, id)?;
    check_section(draft, section)?;
    if let Some(before_id) = before {
        if before_id == id {
            return Err(DraftError::Invalid(
                "an item cannot be moved before itself".into(),
            ));
        }
        let at = find(draft, before_id)?;
        if draft.items[at].section.as_deref() != section {
            return Err(DraftError::Invalid(format!(
                "item {before_id} is not in the section the item is moved to"
            )));
        }
    }
    let mut item = draft.items.remove(index);
    item.section = section.map(str::to_string);
    item.edited = true;
    let position = match before {
        Some(before_id) => find(draft, before_id)?,
        None => draft.items.len(),
    };
    draft.items.insert(position, item);
    Ok(())
}

/// Removes an item and returns it.
pub fn delete_item(draft: &mut Draft, id: &str) -> Result<Item, DraftError> {
    let index = find(draft, id)?;
    Ok(draft.items.remove(index))
}

/// An item the user adds by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewItem {
    pub item_type: ItemType,
    pub text: String,
    pub assignee: Option<String>,
    pub assignees: Vec<String>,
    pub assign_everyone: bool,
    pub due: Option<String>,
    pub section: Option<String>,
}

/// Adds an item by hand: no source, marked as edited, certainty `stated` for the fields
/// the user filled in and `unknown` for the others. Returns the new item's id.
pub fn add_item(draft: &mut Draft, new: NewItem) -> Result<String, DraftError> {
    add_item_reserving(draft, new, &HashSet::new())
}

/// Like [`add_item`], but never assigns an id present in `reserved` (for example, ids already
/// frozen in a publish snapshot of the meeting).
pub fn add_item_reserving(
    draft: &mut Draft,
    new: NewItem,
    reserved: &HashSet<String>,
) -> Result<String, DraftError> {
    if new.text.trim().is_empty() {
        return Err(DraftError::Invalid(
            "the text of an item cannot be empty".into(),
        ));
    }
    if new.assignees.iter().any(|w| w.trim().is_empty()) {
        return Err(DraftError::Invalid(
            "an assignee cannot be an empty id".into(),
        ));
    }
    if let Some(who) = &new.assignee {
        if who.trim().is_empty() {
            return Err(DraftError::Invalid(
                "the assignee cannot be an empty id".into(),
            ));
        }
    }
    if let Some(due) = &new.due {
        if !is_iso_date(due) {
            return Err(DraftError::Invalid(format!(
                "the due date {due:?} is not YYYY-MM-DD"
            )));
        }
    }
    check_section(draft, new.section.as_deref())?;
    let existing: HashSet<&str> = draft.items.iter().map(|i| i.id.as_str()).collect();
    let id = (1u64..)
        .map(|n| format!("u{n:03}"))
        .find(|id| !reserved.contains(id) && !existing.contains(id.as_str()))
        .expect("an unused id exists");
    let (assignee, assignees, assign_everyone) = if new.assign_everyone {
        (None, Vec::new(), true)
    } else if !new.assignees.is_empty() {
        let mut deduped: Vec<String> = Vec::new();
        for who in new.assignees.into_iter().chain(new.assignee) {
            let t = who.trim().to_string();
            if !deduped.contains(&t) {
                deduped.push(t);
            }
        }
        let primary = deduped.first().cloned();
        let multi = if deduped.len() > 1 {
            deduped
        } else {
            Vec::new()
        };
        (primary, multi, false)
    } else {
        (
            new.assignee.map(|w| w.trim().to_string()),
            Vec::new(),
            false,
        )
    };
    let assignee_certainty = if assign_everyone || assignee.is_some() {
        CertaintyLevel::Stated
    } else {
        CertaintyLevel::Unknown
    };
    draft.items.push(Item {
        id: id.clone(),
        item_type: new.item_type,
        text: new.text.trim().to_string(),
        details: None,
        certainty: Certainty {
            assignee: assignee_certainty,
            due: decided(&new.due),
        },
        assignee,
        assignees,
        assign_everyone,
        assignee_name: None,
        due: new.due,
        section: new.section,
        relates_to: None,
        source: None,
        edited: true,
    });
    Ok(id)
}

// ----- status changes --------------------------------------------------------------------

fn proposal_mut<'a>(draft: &'a mut Draft, id: &str) -> Result<&'a mut StatusProposal, DraftError> {
    draft
        .status_proposals
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| DraftError::NoProposal(id.to_string()))
}

/// Decides a proposed status change. Nothing is written back to GitHub or `topics.yaml`
/// before the user publishes it. Every call is an action of the user: it ends an automatic
/// approval (`auto_approved`), and the proposal then counts as edited so that a withdrawal is
/// not forgotten. `comment` follows the
/// double option of the item patch: `None` leaves the text as it is, `Some(None)` (or an
/// empty text) clears it, `Some(Some(text))` replaces it; a changed text marks the proposal
/// as edited.
pub fn set_status_decision(
    draft: &mut Draft,
    id: &str,
    decision: Decision,
    comment: Option<Option<String>>,
) -> Result<(), DraftError> {
    let proposal = proposal_mut(draft, id)?;
    if let Some(text) = comment {
        let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        if text != proposal.comment {
            proposal.comment = text;
            proposal.edited = true;
        }
    }
    proposal.decision = decision;
    if proposal.auto_approved {
        proposal.auto_approved = false;
        proposal.edited = true;
    }
    Ok(())
}

/// Adds a status change by hand, for an open issue (`#12`) or a topic id: no source, not yet
/// approved. One change per target. Returns the new id (`s1`, `s2`, ...).
pub fn add_status_proposal(
    draft: &mut Draft,
    target: &str,
    status: ProposedStatus,
    comment: Option<String>,
) -> Result<String, DraftError> {
    let target = target.trim();
    let issue = target
        .strip_prefix('#')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    // A bare number would be taken for a topic id here and for an issue elsewhere.
    let bare_number = !target.is_empty() && target.bytes().all(|b| b.is_ascii_digit());
    if !issue && (bare_number || !is_identifier(target)) {
        return Err(DraftError::Invalid(
            "the target is an issue number such as #12 or the id of a topic".into(),
        ));
    }
    if draft.status_proposals.iter().any(|p| p.target == target) {
        return Err(DraftError::Invalid(format!(
            "{target} has a status change already"
        )));
    }
    let comment = comment
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    let next = draft
        .status_proposals
        .iter()
        .filter_map(|p| p.id.strip_prefix('s')?.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let id = format!("s{next}");
    draft.status_proposals.push(StatusProposal {
        id: id.clone(),
        target: target.to_string(),
        status,
        reason: comment
            .clone()
            .unwrap_or_else(|| "Added by hand.".to_string()),
        comment,
        source: None,
        decision: Decision::Proposed,
        edited: true,
        confidence: None,
        auto_approved: false,
    });
    Ok(id)
}

// ----- sections and mode -----------------------------------------------------------------

/// Replaces the sections of the draft by `sections`, in this order: that covers renaming
/// (same id, new title), adding, removing and reordering. Items of a removed section lose
/// their section (they fall under the last section when rendered) and are marked as
/// edited. Returns the number of items that lost their section.
pub fn set_sections(draft: &mut Draft, sections: Vec<Section>) -> Result<usize, DraftError> {
    let mut seen = std::collections::HashSet::new();
    for s in &sections {
        if !is_identifier(&s.id) {
            return Err(DraftError::Invalid(format!(
                "{:?} is not a valid section id (lowercase letters, digits, - and _)",
                s.id
            )));
        }
        if s.title.trim().is_empty() {
            return Err(DraftError::Invalid(format!(
                "section {} needs a title",
                s.id
            )));
        }
        if !seen.insert(s.id.clone()) {
            return Err(DraftError::Invalid(format!(
                "section {} is listed twice",
                s.id
            )));
        }
    }
    let mut orphaned = 0;
    for item in &mut draft.items {
        if item.section.as_deref().is_some_and(|id| !seen.contains(id)) {
            item.section = None;
            item.edited = true;
            orphaned += 1;
        }
    }
    draft.sections = sections;
    Ok(orphaned)
}

/// An id for a new section made from its title, not used by another section.
pub fn section_id_for(draft: &Draft, title: &str) -> String {
    let mut base: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if !base.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        base = format!("section-{base}");
        base = base.trim_end_matches('-').to_string();
    }
    let mut id = base.clone();
    let mut n = 2;
    while draft.sections.iter().any(|s| s.id == id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Changes the report mode, the template and the meeting type. Only the layout changes:
/// no item is touched, so nothing is re-extracted and no item is marked as edited.
pub fn set_mode_and_template(
    draft: &mut Draft,
    mode: ReportMode,
    template: Option<String>,
    meeting_type: Option<String>,
) {
    draft.mode = mode;
    draft.template = template;
    draft.meeting_type = meeting_type;
}

// ----- rendering -------------------------------------------------------------------------

/// Title of the report for `{title}`: the draft has none, so it is made from the cycle and
/// the date in the report language.
pub fn default_title(draft: &Draft, lang: Language) -> String {
    let word = match lang {
        Language::Pl => "Spotkanie",
        Language::En => "Meeting",
    };
    format!("{word} {} {}", draft.cycle, draft.date)
}

/// Renders the draft to Markdown with `template_body` in the language `lang` (the built-in
/// headings use it). `participants` are the cycle's, to turn assignee ids into names.
/// Deterministic: no model is involved.
pub fn render_report(
    draft: &Draft,
    participants: &[Participant],
    template_body: &str,
    lang: Language,
    variant: Variant,
) -> Result<String, DraftError> {
    let opts = RenderOptions {
        title: default_title(draft, lang),
        variant,
        ..RenderOptions::default()
    };
    render_report_with(draft, participants, template_body, lang, &opts)
}

/// [`render_report`] with explicit options (title, transcript link).
pub fn render_report_with(
    draft: &Draft,
    participants: &[Participant],
    template_body: &str,
    lang: Language,
    opts: &RenderOptions,
) -> Result<String, DraftError> {
    let mut localized = draft.clone();
    localized.language = lang;
    cycle_store::render(&localized, participants, template_body, opts).map_err(schema_error)
}

/// Non-destructively removes `ItemType::Task` items (and stale `AssigneeUnknown` warnings
/// belonging only to tasks) from an in-memory `Draft` when the recording has "Don't create tasks"
/// enabled. The underlying `draft.json` on disk is never modified so toggling the setting off
/// restores tasks without re-extracting.
pub fn filter_tasks_from_draft(draft: &mut Draft) {
    let had_tasks = draft.items.iter().any(|i| i.item_type == ItemType::Task);
    if !had_tasks {
        return;
    }
    draft.items.retain(|i| i.item_type != ItemType::Task);
    draft
        .warnings
        .retain(|w| w.code != cycle_store::WarningCode::AssigneeUnknown);
}

/// How far apart (ms) the quotes of two items may start to still count as the same statement.
const REDRAFT_SOURCE_WINDOW_MS: u64 = 3000;

fn normalized(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// What makes a task item the same task: the normalised text and its owner (the participant, or
/// the normalised spoken name).
fn task_signature(item: &Item) -> (String, String) {
    let owner = item
        .assignee
        .clone()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            item.assignee_name
                .as_deref()
                .map(normalized)
                .filter(|n| !n.is_empty())
        })
        .unwrap_or_default();
    (normalized(&item.text), owner)
}

/// Pairs the task items of a draft with the ones of a newer draft of the same meeting (a
/// re-run numbers its items from `i001` again): `(old id, new id)`, one to one. First by equal
/// signature (text and owner; of several equal ones the pair whose quotes are closest in time
/// goes first), then, among the items still free, by quotes that start within three seconds of
/// each other and whose owners do not differ (the same owner goes first, then the smaller gap).
/// Each round assigns the best candidate pairs first over all items, not in list order. Items of
/// other types are ignored. Used to carry the done state of a task over to its new id.
pub fn match_redrafted_tasks(old: &Draft, new: &Draft) -> Vec<(String, String)> {
    let tasks = |d: &Draft| -> Vec<usize> {
        d.items
            .iter()
            .enumerate()
            .filter(|(_, i)| i.item_type == ItemType::Task)
            .map(|(n, _)| n)
            .collect()
    };
    let old_tasks = tasks(old);
    let new_tasks = tasks(new);
    let mut old_taken = vec![false; old.items.len()];
    let mut new_taken = vec![false; new.items.len()];
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let gap = |o: usize, n: usize| -> Option<u64> {
        let a = old.items[o].source.as_ref()?.t_start_ms;
        let b = new.items[n].source.as_ref()?.t_start_ms;
        Some(a.abs_diff(b))
    };

    // Round 1: equal signature.
    let mut candidates: Vec<(u64, usize, usize)> = Vec::new();
    for &n in &new_tasks {
        let sig = task_signature(&new.items[n]);
        for &o in &old_tasks {
            if task_signature(&old.items[o]) == sig {
                candidates.push((gap(o, n).unwrap_or(u64::MAX), o, n));
            }
        }
    }
    candidates.sort_unstable();
    for (_, o, n) in candidates {
        if !old_taken[o] && !new_taken[n] {
            old_taken[o] = true;
            new_taken[n] = true;
            pairs.push((o, n));
        }
    }

    // Round 2: the same statement, said about the same time, by compatible owners.
    let mut candidates: Vec<(u8, u64, usize, usize)> = Vec::new();
    for &n in &new_tasks {
        if new_taken[n] {
            continue;
        }
        for &o in &old_tasks {
            if old_taken[o] {
                continue;
            }
            let Some(gap) = gap(o, n).filter(|g| *g <= REDRAFT_SOURCE_WINDOW_MS) else {
                continue;
            };
            let (old_owner, new_owner) = (
                task_signature(&old.items[o]).1,
                task_signature(&new.items[n]).1,
            );
            let rank = if old_owner == new_owner {
                0
            } else if old_owner.is_empty() || new_owner.is_empty() {
                1
            } else {
                continue;
            };
            candidates.push((rank, gap, o, n));
        }
    }
    candidates.sort_unstable();
    for (_, _, o, n) in candidates {
        if !old_taken[o] && !new_taken[n] {
            old_taken[o] = true;
            new_taken[n] = true;
            pairs.push((o, n));
        }
    }
    pairs.sort_by_key(|&(_, n)| n);
    pairs
        .into_iter()
        .map(|(o, n)| (old.items[o].id.clone(), new.items[n].id.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cycle_store::{Source, DEFAULT_TEMPLATE_TEXT};

    const FIXTURE: &str = include_str!("../../../worker/tests/fixtures/meeting.valid.json");

    fn draft() -> Draft {
        Draft::from_json_str(FIXTURE).unwrap()
    }

    /// A draft with three items in two sections.
    fn sectioned() -> Draft {
        let mut d = draft();
        d.sections = vec![
            section("hardware", "Hardware"),
            section("software", "Software"),
        ];
        let mut items = Vec::new();
        for (id, sec) in [("a", "hardware"), ("b", "hardware"), ("c", "software")] {
            let mut i = d.items[1].clone();
            i.id = id.into();
            i.text = format!("Item {id}");
            i.section = Some(sec.into());
            i.edited = false;
            items.push(i);
        }
        d.items = items;
        d
    }

    fn section(id: &str, title: &str) -> Section {
        Section {
            id: id.into(),
            title: title.into(),
            description: String::new(),
        }
    }

    fn ids(d: &Draft) -> Vec<&str> {
        d.items.iter().map(|i| i.id.as_str()).collect()
    }

    fn tmp() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("work")).unwrap();
        t
    }

    #[test]
    fn setting_values_clears_the_certainty_to_stated_and_marks_the_item() {
        let mut d = draft();
        // i001 has an inferred due date; i002 has nothing.
        assert_eq!(d.items[0].certainty.due, CertaintyLevel::Inferred);
        update_item(
            &mut d,
            "i001",
            &ItemPatch {
                due: Some(Some("2026-12-01".into())),
                ..ItemPatch::default()
            },
        )
        .unwrap();
        assert_eq!(d.items[0].due.as_deref(), Some("2026-12-01"));
        assert_eq!(d.items[0].certainty.due, CertaintyLevel::Stated);
        assert!(d.items[0].edited);

        d.items[1].edited = false;
        update_item(
            &mut d,
            "i002",
            &ItemPatch {
                text: Some("  Add a third arm ".into()),
                assignee: Some(Some("alex".into())),
                ..ItemPatch::default()
            },
        )
        .unwrap();
        let i = &d.items[1];
        assert_eq!(i.text, "Add a third arm");
        assert_eq!(i.assignee.as_deref(), Some("alex"));
        assert_eq!(i.certainty.assignee, CertaintyLevel::Stated);
        // The due date was not touched.
        assert_eq!(i.certainty.due, CertaintyLevel::Unknown);
        assert!(i.edited);
    }

    #[test]
    fn clearing_a_value_makes_it_unknown() {
        let mut d = draft();
        update_item(
            &mut d,
            "i001",
            &ItemPatch {
                assignee: Some(None),
                ..ItemPatch::default()
            },
        )
        .unwrap();
        assert_eq!(d.items[0].assignee, None);
        assert_eq!(d.items[0].certainty.assignee, CertaintyLevel::Unknown);
    }

    #[test]
    fn an_empty_patch_changes_nothing_and_bad_values_are_refused_whole() {
        let mut d = sectioned();
        let before = d.clone();
        update_item(&mut d, "a", &ItemPatch::default()).unwrap();
        assert_eq!(d, before);
        for patch in [
            ItemPatch {
                text: Some("  ".into()),
                ..ItemPatch::default()
            },
            ItemPatch {
                text: Some("fine".into()),
                due: Some(Some("tomorrow".into())),
                ..ItemPatch::default()
            },
            ItemPatch {
                assignee: Some(Some(String::new())),
                ..ItemPatch::default()
            },
        ] {
            assert!(matches!(
                update_item(&mut d, "a", &patch),
                Err(DraftError::Invalid(_))
            ));
        }
        // The valid text in the second patch was not applied either.
        assert_eq!(d, before);
        assert!(matches!(
            update_item(&mut d, "zzz", &ItemPatch::default()),
            Err(DraftError::NoItem(_))
        ));
    }

    #[test]
    fn moving_an_item_changes_its_section_and_position() {
        let mut d = sectioned();
        move_item(&mut d, "c", Some("hardware"), Some("a")).unwrap();
        assert_eq!(ids(&d), ["c", "a", "b"]);
        assert_eq!(d.items[0].section.as_deref(), Some("hardware"));
        assert!(d.items[0].edited);
        assert!(!d.items[1].edited, "only the moved item is touched");

        move_item(&mut d, "c", Some("software"), None).unwrap();
        assert_eq!(ids(&d), ["a", "b", "c"]);

        move_item(&mut d, "a", None, None).unwrap();
        assert_eq!(d.items.last().unwrap().section, None);
    }

    #[test]
    fn a_bad_move_leaves_the_draft_as_it_was() {
        let mut d = sectioned();
        let before = d.clone();
        assert!(matches!(
            move_item(&mut d, "a", Some("ghost"), None),
            Err(DraftError::NoSection(_))
        ));
        assert!(matches!(
            move_item(&mut d, "a", Some("hardware"), Some("c")),
            Err(DraftError::Invalid(_))
        ));
        assert!(matches!(
            move_item(&mut d, "a", Some("hardware"), Some("a")),
            Err(DraftError::Invalid(_))
        ));
        assert!(matches!(
            move_item(&mut d, "a", Some("hardware"), Some("nope")),
            Err(DraftError::NoItem(_))
        ));
        assert_eq!(d, before);
    }

    #[test]
    fn deleting_an_item_removes_it() {
        let mut d = sectioned();
        let gone = delete_item(&mut d, "b").unwrap();
        assert_eq!(gone.id, "b");
        assert_eq!(ids(&d), ["a", "c"]);
        assert!(matches!(
            delete_item(&mut d, "b"),
            Err(DraftError::NoItem(_))
        ));
    }

    #[test]
    fn an_added_item_has_no_source_and_is_marked_as_edited() {
        let mut d = sectioned();
        let id = add_item(
            &mut d,
            NewItem {
                item_type: ItemType::Task,
                text: " Order the battery ".into(),
                assignee: Some("alex".into()),
                assignees: Vec::new(),
                assign_everyone: false,
                due: None,
                section: Some("hardware".into()),
            },
        )
        .unwrap();
        let item = d.items.last().unwrap();
        assert_eq!(item.id, id);
        assert_eq!(item.text, "Order the battery");
        assert!(item.source.is_none() && item.edited);
        assert_eq!(item.certainty.assignee, CertaintyLevel::Stated);
        assert_eq!(item.certainty.due, CertaintyLevel::Unknown);
        // Ids stay unique.
        let second = add_item(
            &mut d,
            NewItem {
                item_type: ItemType::Note,
                text: "x".into(),
                assignee: None,
                assignees: Vec::new(),
                assign_everyone: false,
                due: None,
                section: None,
            },
        )
        .unwrap();
        assert_ne!(second, id);
        assert!(matches!(
            add_item(
                &mut d,
                NewItem {
                    item_type: ItemType::Note,
                    text: "x".into(),
                    assignee: None,
                    assignees: Vec::new(),
                    assign_everyone: false,
                    due: None,
                    section: Some("ghost".into()),
                }
            ),
            Err(DraftError::NoSection(_))
        ));
    }

    #[test]
    fn add_item_reserving_skips_reserved_and_existing_ids() {
        let mut d = sectioned();
        let make = |text: &str| NewItem {
            item_type: ItemType::Task,
            text: text.into(),
            assignee: None,
            assignees: Vec::new(),
            assign_everyone: false,
            due: None,
            section: None,
        };
        let first = add_item(&mut d, make("First")).unwrap();
        assert_eq!(first, "u001");
        delete_item(&mut d, &first).unwrap();

        // Reserving u001 prevents reuse after deletion.
        let mut reserved = HashSet::from(["u001".to_string()]);
        let second = add_item_reserving(&mut d, make("Second"), &reserved).unwrap();
        assert_eq!(second, "u002");

        // Reserving u001 + u003 while u002 is still in the draft jumps straight to u004.
        reserved.insert("u003".to_string());
        let third = add_item_reserving(&mut d, make("Third"), &reserved).unwrap();
        assert_eq!(third, "u004");
    }

    #[test]
    fn add_item_reserving_goes_past_three_digits() {
        let mut d = sectioned();
        let reserved: HashSet<String> = (1..1000).map(|n| format!("u{n:03}")).collect();
        let id = add_item_reserving(
            &mut d,
            NewItem {
                item_type: ItemType::Task,
                text: "Late".into(),
                assignee: None,
                assignees: Vec::new(),
                assign_everyone: false,
                due: None,
                section: None,
            },
            &reserved,
        )
        .unwrap();
        assert_eq!(id, "u1000");
    }

    #[test]
    fn sections_can_be_renamed_added_reordered_and_removed() {
        let mut d = sectioned();
        // Rename, add one, reorder.
        let orphaned = set_sections(
            &mut d,
            vec![
                section("ideas", "Ideas"),
                section("software", "Code"),
                section("hardware", "Hardware"),
            ],
        )
        .unwrap();
        assert_eq!(orphaned, 0);
        let titles: Vec<_> = d.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Ideas", "Code", "Hardware"]);
        assert!(d.items.iter().all(|i| !i.edited), "no item changed");

        // Remove `hardware`: a and b lose their section and are marked.
        let orphaned = set_sections(&mut d, vec![section("software", "Code")]).unwrap();
        assert_eq!(orphaned, 2);
        assert_eq!(d.items[0].section, None);
        assert!(d.items[0].edited && d.items[1].edited);
        assert_eq!(d.items[2].section.as_deref(), Some("software"));
        assert!(!d.items[2].edited);
    }

    #[test]
    fn invalid_section_lists_are_refused_without_a_change() {
        let mut d = sectioned();
        let before = d.clone();
        for bad in [
            vec![section("Bad Id", "x")],
            vec![section("a", "  ")],
            vec![section("a", "A"), section("a", "B")],
        ] {
            assert!(matches!(
                set_sections(&mut d, bad),
                Err(DraftError::Invalid(_))
            ));
        }
        assert_eq!(d, before);
    }

    #[test]
    fn new_section_ids_are_made_from_titles_and_never_clash() {
        let d = sectioned();
        assert_eq!(section_id_for(&d, "Open questions"), "open-questions");
        assert_eq!(section_id_for(&d, "Hardware"), "hardware-2");
        assert_eq!(section_id_for(&d, "2nd phase"), "section-2nd-phase");
        assert!(is_identifier(&section_id_for(&d, "Przegląd budżetu!")));
        assert!(is_identifier(&section_id_for(&d, "???")));
    }

    #[test]
    fn mode_and_template_change_the_layout_only() {
        let mut d = sectioned();
        let items = d.items.clone();
        set_mode_and_template(
            &mut d,
            ReportMode::ByType,
            Some("budget".into()),
            Some("budget".into()),
        );
        assert_eq!(d.mode, ReportMode::ByType);
        assert_eq!(d.template.as_deref(), Some("budget"));
        assert_eq!(d.meeting_type.as_deref(), Some("budget"));
        assert_eq!(d.items, items);
        assert!(Draft::from_value(&d.to_value()).is_ok());
    }

    #[test]
    fn every_operation_leaves_a_valid_document() {
        let mut d = sectioned();
        update_item(
            &mut d,
            "a",
            &ItemPatch {
                text: Some("changed".into()),
                due: Some(Some("2026-12-24".into())),
                ..ItemPatch::default()
            },
        )
        .unwrap();
        move_item(&mut d, "c", Some("hardware"), Some("a")).unwrap();
        add_item(
            &mut d,
            NewItem {
                item_type: ItemType::Budget,
                text: "Budget for tests".into(),
                assignee: None,
                assignees: Vec::new(),
                assign_everyone: false,
                due: None,
                section: None,
            },
        )
        .unwrap();
        delete_item(&mut d, "b").unwrap();
        set_sections(&mut d, vec![section("hardware", "Hardware")]).unwrap();
        assert!(schema::validate(Schema::Meeting, &d.to_value()).is_empty());
    }

    #[test]
    fn a_saved_draft_loads_back_identical_and_edits_persist() {
        let dir = tmp();
        let files = DraftFiles::new(dir.path());
        assert!(matches!(files.load(), Err(DraftError::NotReady)));
        assert!(!files.exists());
        fs::write(dir.path().join("work/draft.json"), FIXTURE).unwrap();
        assert!(files.exists());
        assert_eq!(files.load().unwrap(), draft());

        files
            .edit(|d| {
                update_item(
                    d,
                    "i001",
                    &ItemPatch {
                        text: Some("Prepare the monitor mount and the cables".into()),
                        ..ItemPatch::default()
                    },
                )
            })
            .unwrap();
        files
            .edit(|d| {
                add_item(
                    d,
                    NewItem {
                        item_type: ItemType::Note,
                        text: "Remember the cables".into(),
                        assignee: None,
                        assignees: Vec::new(),
                        assign_everyone: false,
                        due: None,
                        section: None,
                    },
                )
                .map(|_| ())
            })
            .unwrap();
        // A fresh handle sees everything, and no temporary file is left behind.
        let back = DraftFiles::new(dir.path()).load().unwrap();
        assert_eq!(
            back.items[0].text,
            "Prepare the monitor mount and the cables"
        );
        assert!(back.items[0].edited);
        assert_eq!(back.items.len(), 3);
        assert!(has_edited_items(&back));
        let leftovers: Vec<_> = fs::read_dir(dir.path().join("work"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    /// The bytes `reduce` writes: no item is marked as edited.
    fn pristine_bytes() -> Vec<u8> {
        let mut d = draft();
        for item in &mut d.items {
            item.edited = false;
        }
        serde_json::to_vec_pretty(&d.to_value()).unwrap()
    }

    /// A draft as `reduce` leaves it: the file and the hash of its bytes.
    fn reduced(dir: &Path) -> DraftFiles {
        let bytes = pristine_bytes();
        fs::write(dir.join("work/draft.json"), &bytes).unwrap();
        fs::write(
            dir.join("work").join(BASE_HASH_FILE),
            format!("{}\n", sha256_hex(&bytes)),
        )
        .unwrap();
        DraftFiles::new(dir)
    }

    #[test]
    fn an_untouched_draft_has_no_user_edits() {
        let dir = tmp();
        let files = DraftFiles::new(dir.path());
        // No draft at all: nothing to protect.
        assert!(!files.has_user_edits().unwrap());
        let files = reduced(dir.path());
        assert!(!files.has_user_edits().unwrap());
        // Without a recorded hash only the marks on items count.
        fs::remove_file(dir.path().join("work").join(BASE_HASH_FILE)).unwrap();
        assert!(!files.has_user_edits().unwrap());
    }

    #[test]
    fn a_hand_edited_report_counts_as_a_user_edit() {
        let dir = tmp();
        let files = reduced(dir.path());
        assert!(!files.has_user_edits().unwrap());
        fs::write(dir.path().join("work").join(REPORT_EDITED_FILE), "# Mine\n").unwrap();
        assert!(files.has_user_edits().unwrap());
    }

    #[test]
    fn a_hand_edited_neutral_summary_counts_as_a_user_edit() {
        let dir = tmp();
        let files = reduced(dir.path());
        fs::write(
            dir.path().join("work").join(NEUTRAL_EDITED_FILE),
            "# Mine\n",
        )
        .unwrap();
        assert!(files.has_user_edits().unwrap());
        assert!(!files.has_draft_edits().unwrap());
    }

    #[test]
    fn deleting_an_item_or_renaming_a_section_counts_as_an_edit_without_any_mark() {
        for operation in 0..3 {
            let dir = tmp();
            let files = reduced(dir.path());
            files
                .edit(|d| match operation {
                    0 => delete_item(d, "i001").map(|_| ()),
                    1 => set_sections(d, vec![section("renamed", "Renamed")]).map(|_| ()),
                    _ => {
                        set_mode_and_template(d, ReportMode::Fixed, None, None);
                        Ok(())
                    }
                })
                .unwrap();
            let draft = files.load().unwrap();
            if operation != 1 {
                assert!(
                    !has_edited_items(&draft),
                    "operation {operation} marks nothing"
                );
            }
            assert!(files.has_user_edits().unwrap(), "operation {operation}");
            // The same bytes under a hash that does not exist: marks decide.
            fs::remove_file(dir.path().join("work").join(BASE_HASH_FILE)).unwrap();
            assert_eq!(files.has_user_edits().unwrap(), has_edited_items(&draft));
        }
    }

    #[test]
    fn accepting_a_new_draft_makes_it_pristine_and_discarding_keeps_the_edits_protected() {
        let dir = tmp();
        let files = reduced(dir.path());
        files.edit(|d| delete_item(d, "i001").map(|_| ())).unwrap();
        assert!(files.has_user_edits().unwrap());

        let mut fresh = draft();
        fresh.summary = "Fresh.".into();
        for item in &mut fresh.items {
            item.edited = false;
        }
        let fresh_bytes = serde_json::to_vec_pretty(&fresh.to_value()).unwrap();
        let new_path = dir.path().join("work").join(NEW_DRAFT_FILE);
        fs::write(&new_path, &fresh_bytes).unwrap();
        assert!(files.discard_new_draft().unwrap());
        assert!(
            files.has_user_edits().unwrap(),
            "discarding keeps the protection"
        );

        fs::write(&new_path, &fresh_bytes).unwrap();
        files.accept_new_draft().unwrap();
        let recorded = fs::read_to_string(dir.path().join("work").join(BASE_HASH_FILE)).unwrap();
        assert_eq!(recorded.trim(), sha256_hex(&fresh_bytes));
        assert!(!files.has_user_edits().unwrap());
        // The next user operation changes the bytes and so counts again.
        files
            .edit(|d| {
                set_mode_and_template(d, ReportMode::Fixed, None, None);
                Ok(())
            })
            .unwrap();
        assert!(files.has_user_edits().unwrap());
    }

    #[test]
    fn the_hash_is_lowercase_hex_of_the_exact_bytes() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // An upper-case or damaged record is read as it is meant, or ignored.
        let dir = tmp();
        let files = reduced(dir.path());
        let upper = sha256_hex(&pristine_bytes()).to_uppercase();
        fs::write(dir.path().join("work").join(BASE_HASH_FILE), upper).unwrap();
        assert!(!files.has_user_edits().unwrap());
        fs::write(dir.path().join("work").join(BASE_HASH_FILE), "not a hash").unwrap();
        assert!(!files.has_user_edits().unwrap());
    }

    #[test]
    fn concurrent_saves_use_their_own_temporary_files() {
        let dir = tmp();
        fs::write(dir.path().join("work/draft.json"), FIXTURE).unwrap();
        let path = dir.path().join("work/draft.json");
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for i in 0..20 {
                        let mut d = draft();
                        d.summary = format!("writer {n} round {i}");
                        write_draft(&path, &d).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        // Whatever won, the file is a whole, valid draft and no temporary file is left.
        assert!(DraftFiles::new(dir.path())
            .load()
            .unwrap()
            .summary
            .starts_with("writer"));
        let tmps = fs::read_dir(dir.path().join("work"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(tmps, 0);
    }

    #[test]
    fn a_failed_edit_writes_nothing() {
        let dir = tmp();
        fs::write(dir.path().join("work/draft.json"), FIXTURE).unwrap();
        let files = DraftFiles::new(dir.path());
        let err = files.edit(|d| delete_item(d, "ghost").map(|_| ()));
        assert!(matches!(err, Err(DraftError::NoItem(_))));
        assert_eq!(files.load().unwrap(), draft());
    }

    #[test]
    fn saving_refuses_a_document_that_breaks_the_schema() {
        let dir = tmp();
        let files = DraftFiles::new(dir.path());
        let mut d = draft();
        d.version = 99;
        assert!(matches!(files.save(&d), Err(DraftError::Schema(_))));
        assert!(!files.exists());
    }

    #[test]
    fn an_invalid_file_is_reported_not_loaded() {
        let dir = tmp();
        fs::write(dir.path().join("work/draft.json"), "{\"version\": 1}").unwrap();
        assert!(matches!(
            DraftFiles::new(dir.path()).load(),
            Err(DraftError::Schema(_))
        ));
        fs::write(dir.path().join("work/draft.json"), "not json").unwrap();
        assert!(matches!(
            DraftFiles::new(dir.path()).load(),
            Err(DraftError::Schema(_))
        ));
    }

    #[test]
    fn accepting_the_new_draft_replaces_the_edited_one() {
        let dir = tmp();
        let files = DraftFiles::new(dir.path());
        assert!(matches!(
            files.accept_new_draft(),
            Err(DraftError::NoNewDraft)
        ));
        fs::write(dir.path().join("work/draft.json"), FIXTURE).unwrap();
        files
            .edit(|d| {
                update_item(
                    d,
                    "i002",
                    &ItemPatch {
                        text: Some("My own wording".into()),
                        ..ItemPatch::default()
                    },
                )
            })
            .unwrap();
        let mut fresh = draft();
        fresh.summary = "A new summary.".into();
        fresh.items.truncate(1);
        fs::write(
            dir.path().join("work/draft.new.json"),
            serde_json::to_vec(&fresh.to_value()).unwrap(),
        )
        .unwrap();
        assert!(files.has_new_draft());
        // Until the user decides, the edited draft is what loads.
        assert_eq!(files.load().unwrap().items[1].text, "My own wording");

        let accepted = files.accept_new_draft().unwrap();
        assert_eq!(accepted.summary, "A new summary.");
        assert_eq!(files.load().unwrap(), fresh);
        assert!(!files.has_new_draft());
    }

    #[test]
    fn an_invalid_new_draft_is_not_accepted_and_the_old_one_stays() {
        let dir = tmp();
        let files = DraftFiles::new(dir.path());
        fs::write(dir.path().join("work/draft.json"), FIXTURE).unwrap();
        fs::write(dir.path().join("work/draft.new.json"), "{}").unwrap();
        assert!(matches!(
            files.accept_new_draft(),
            Err(DraftError::Schema(_))
        ));
        assert_eq!(files.load().unwrap(), draft());
        assert!(files.discard_new_draft().unwrap());
        assert!(!files.discard_new_draft().unwrap());
    }

    fn people() -> Vec<Participant> {
        vec![Participant {
            id: "alex".into(),
            name: "Alex Example".into(),
            github: None,
            discord: None,
        }]
    }

    #[test]
    fn the_report_is_rendered_in_the_requested_language_without_a_model() {
        let mut d = draft();
        d.mode = ReportMode::Fixed;
        d.sections.clear();
        d.items[0].section = None;
        d.items[1].section = None;
        let en = render_report(
            &d,
            &people(),
            DEFAULT_TEMPLATE_TEXT,
            Language::En,
            Variant::Markdown,
        )
        .unwrap();
        assert!(en.starts_with("# Meeting TEAM 2026-11-16"), "{en}");
        assert!(en.contains("## Tasks"), "{en}");
        assert!(en.contains("Alex Example"), "{en}");
        assert!(en.contains("- [ ]"), "{en}");

        let pl = render_report(
            &d,
            &people(),
            DEFAULT_TEMPLATE_TEXT,
            Language::Pl,
            Variant::Markdown,
        )
        .unwrap();
        assert!(pl.starts_with("# Spotkanie TEAM 2026-11-16"), "{pl}");
        assert!(pl.contains("## Zadania"), "{pl}");
        assert!(!pl.contains("## Tasks"));

        let chat = render_report(
            &d,
            &people(),
            DEFAULT_TEMPLATE_TEXT,
            Language::En,
            Variant::Chat,
        )
        .unwrap();
        assert!(!chat.contains("- [ ]"), "{chat}");
        // Rendering does not change the draft.
        assert_eq!(d.language, Language::En);
    }

    #[test]
    fn an_unknown_placeholder_is_an_error_not_a_blank() {
        let err = render_report(
            &draft(),
            &people(),
            "{nonsense}",
            Language::En,
            Variant::Markdown,
        )
        .unwrap_err();
        assert!(matches!(err, DraftError::Schema(_)));
    }

    #[test]
    fn unverified_items_keep_their_marker_in_the_report() {
        let mut d = draft();
        d.sections.clear();
        d.items[0].section = None;
        let mut src: Source = d.items[0].source.clone().unwrap();
        src.verified = false;
        d.items[0].source = Some(src);
        let md = render_report(
            &d,
            &people(),
            DEFAULT_TEMPLATE_TEXT,
            Language::En,
            Variant::Markdown,
        )
        .unwrap();
        assert!(md.contains("unverified"), "{md}");
    }

    fn with_proposals() -> Draft {
        let mut d = draft();
        d.status_proposals = vec![StatusProposal {
            id: "s1".into(),
            target: "#12".into(),
            status: ProposedStatus::Done,
            reason: "It was reported finished.".into(),
            comment: None,
            source: None,
            decision: Decision::Proposed,
            edited: false,
            confidence: None,
            auto_approved: false,
        }];
        d
    }

    /// The cases the worker's `has_user_edits` is tested with too.
    #[test]
    fn edit_detection_agrees_with_the_worker() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../worker/tests/fixtures/edit-detection.json"
        ))
        .unwrap();
        for case in cases {
            let mut d = with_proposals();
            d.items.iter_mut().for_each(|i| i.edited = false);
            d.short_title_edited = false;
            let p = &mut d.status_proposals[0];
            p.decision = serde_json::from_value(case["decision"].clone()).unwrap();
            p.edited = case["edited"].as_bool().unwrap();
            p.auto_approved = case["auto_approved"].as_bool().unwrap();
            assert_eq!(
                has_edited_items(&d),
                case["touched"].as_bool().unwrap(),
                "{case}"
            );
        }
    }

    #[test]
    fn a_click_ends_an_automatic_approval_and_stays_recorded() {
        for decision in [Decision::Approved, Decision::Proposed, Decision::Rejected] {
            let mut d = with_proposals();
            d.items.iter_mut().for_each(|i| i.edited = false);
            d.status_proposals[0].decision = Decision::Approved;
            d.status_proposals[0].auto_approved = true;
            assert!(!has_edited_items(&d));
            set_status_decision(&mut d, "s1", decision, None).unwrap();
            let p = &d.status_proposals[0];
            assert_eq!(
                (p.decision, p.auto_approved, p.edited),
                (decision, false, true)
            );
            assert!(has_edited_items(&d));
        }
    }

    #[test]
    fn a_description_is_set_cleared_and_only_for_tasks() {
        let mut d = draft();
        d.items[0].item_type = ItemType::Task;
        d.items[0].edited = false;
        d.items[1].item_type = ItemType::Idea;
        let task = d.items[0].id.clone();
        let idea = d.items[1].id.clone();
        let patch = |text: Option<&str>| ItemPatch {
            details: Some(text.map(String::from)),
            ..ItemPatch::default()
        };

        update_item(&mut d, &task, &patch(Some("  Two pieces.  "))).unwrap();
        assert_eq!(d.items[0].details.as_deref(), Some("Two pieces."));
        assert!(d.items[0].edited);
        update_item(&mut d, &task, &ItemPatch::default()).unwrap();
        assert_eq!(d.items[0].details.as_deref(), Some("Two pieces."));
        update_item(&mut d, &task, &patch(None)).unwrap();
        assert_eq!(d.items[0].details, None);

        let longest = "ą".repeat(MAX_DETAILS_CHARS);
        update_item(&mut d, &task, &patch(Some(&longest))).unwrap();
        assert!(schema::validate(Schema::Meeting, &d.to_value()).is_empty());
        let too_long = "ą".repeat(MAX_DETAILS_CHARS + 1);
        assert!(update_item(&mut d, &task, &patch(Some(&too_long))).is_err());
        assert!(update_item(&mut d, &idea, &patch(Some("No."))).is_err());
    }

    #[test]
    fn deciding_a_status_change_keeps_everything_else() {
        let mut d = with_proposals();
        assert!(!has_edited_items(&d) || d.items.iter().any(|i| i.edited));
        let before = d.status_proposals[0].clone();
        set_status_decision(&mut d, "s1", Decision::Approved, None).unwrap();
        let p = &d.status_proposals[0];
        assert_eq!(p.decision, Decision::Approved);
        assert_eq!(
            (&p.reason, &p.comment, p.edited),
            (&before.reason, &before.comment, false)
        );
        assert!(has_edited_items(&d), "a decision is a user edit");

        set_status_decision(
            &mut d,
            "s1",
            Decision::Approved,
            Some(Some("  Done on Friday ".into())),
        )
        .unwrap();
        assert_eq!(
            d.status_proposals[0].comment.as_deref(),
            Some("Done on Friday")
        );
        assert!(d.status_proposals[0].edited);
        set_status_decision(&mut d, "s1", Decision::Rejected, Some(Some("   ".into()))).unwrap();
        assert_eq!(d.status_proposals[0].comment, None);
        assert_eq!(d.status_proposals[0].decision, Decision::Rejected);
        assert!(matches!(
            set_status_decision(&mut d, "s9", Decision::Approved, None),
            Err(DraftError::NoProposal(_))
        ));
    }

    #[test]
    fn a_status_change_added_by_hand_waits_for_approval() {
        let mut d = draft();
        let id = add_status_proposal(
            &mut d,
            " #7 ",
            ProposedStatus::Done,
            Some("Closed in the meeting".into()),
        )
        .unwrap();
        assert_eq!(id, "s1");
        let p = &d.status_proposals[0];
        assert_eq!(
            (p.target.as_str(), p.decision, p.edited),
            ("#7", Decision::Proposed, true)
        );
        assert_eq!(p.comment.as_deref(), Some("Closed in the meeting"));
        assert!(p.source.is_none());
        let topic = add_status_proposal(&mut d, "t-2", ProposedStatus::Open, None).unwrap();
        assert_eq!(topic, "s2");
        assert_eq!(d.status_proposals[1].reason, "Added by hand.");
        for bad in ["", "#", "#x", "12", "two words", "#7"] {
            assert!(
                add_status_proposal(&mut d, bad, ProposedStatus::Done, None).is_err(),
                "{bad:?}"
            );
        }
        assert!(schema::validate(Schema::Meeting, &d.to_value()).is_empty());
    }

    #[test]
    fn substitute_speaker_labels_is_single_pass_without_double_substitution() {
        let out = substitute_speaker_labels(
            "Alice met Bob and Speaker 10 and Speaker 1.",
            &[
                ("Alice".into(), "Bob".into()),
                ("Bob".into(), "Charlie".into()),
                ("Speaker 1".into(), "Ola".into()),
            ],
        );
        assert_eq!(out, "Bob met Charlie and Speaker 10 and Ola.");
    }

    #[test]
    fn is_auto_generated_title_recognizes_timestamps_and_speaker_labels() {
        assert!(is_auto_generated_title(""));
        assert!(is_auto_generated_title("Meeting 2026-11-13 14:25"));
        assert!(is_auto_generated_title("Spotkanie 2026-11-13 14:25"));
        assert!(is_auto_generated_title("Speaker 1 onboarding"));
        assert!(is_auto_generated_title("Speaker 1 and Speaker 2 sync"));
        assert!(is_auto_generated_title("Speaker_01 and Speaker_04 sync"));
        assert!(is_auto_generated_title("SPEAKER_00 review"));
        assert!(is_auto_generated_title("Mówca 2 review"));
        assert!(is_auto_generated_title("Mowca_03 notes"));
        assert!(is_auto_generated_title("speaker_01 debrief"));
        assert!(!is_auto_generated_title("Q4 Launch Review"));
        assert!(!is_auto_generated_title("MySpeaker 1 review"));
        assert!(!is_auto_generated_title("MySpeaker_01 review"));
        assert!(!is_auto_generated_title("Fix speaker 2 audio"));
        assert!(!is_auto_generated_title("Keynote speaker 1 notes"));
        assert!(!is_auto_generated_title("smart-speaker-1 launch"));
        assert!(!is_auto_generated_title("bluetooth-Speaker-2 launch"));
    }

    #[test]
    fn short_title_edited_blocks_speaker_sync_overwrite() {
        let mut d = draft();
        d.short_title = Some("Speaker 1 custom roadmap".into());
        d.short_title_edited = true;
        assert!(has_edited_items(&d));

        let dir = crate::test_util::TestDir::new("short-title-edited");
        let files = DraftFiles::new(&dir);
        files.save(&d).unwrap();
        files
            .refresh_speaker_names(&[("Speaker 1".into(), "Ola".into())], true)
            .unwrap();
        let after = files.load().unwrap();
        assert_eq!(
            after.short_title.as_deref(),
            Some("Speaker 1 custom roadmap")
        );
    }

    #[test]
    fn ops_add_item_merges_assignee_and_assignees_when_both_provided() {
        let mut d = draft();
        let id = add_item(
            &mut d,
            NewItem {
                item_type: ItemType::Task,
                text: "Joint review".into(),
                assignee: Some("kate".into()),
                assignees: vec!["alex".into(), "sam".into()],
                assign_everyone: false,
                due: None,
                section: None,
            },
        )
        .unwrap();
        let item = d.items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(item.assignee.as_deref(), Some("alex"));
        assert_eq!(item.assignees, vec!["alex", "sam", "kate"]);
    }

    #[test]
    fn ops_update_item_and_add_item_support_multi_assignee_and_everyone() {
        let mut d = draft();
        let added_id = add_item(
            &mut d,
            NewItem {
                item_type: ItemType::Task,
                text: "Pair review".into(),
                assignee: None,
                assignees: vec!["alex".into(), "sam".into(), "alex".into()],
                assign_everyone: false,
                due: None,
                section: None,
            },
        )
        .unwrap();
        let added = d.items.iter().find(|i| i.id == added_id).unwrap();
        assert_eq!(added.assignee.as_deref(), Some("alex"));
        assert_eq!(added.assignees, vec!["alex", "sam"]);
        assert!(!added.assign_everyone);
        assert_eq!(added.certainty.assignee, CertaintyLevel::Stated);

        // Toggle assign_everyone on the added item.
        update_item(
            &mut d,
            &added_id,
            &ItemPatch {
                assign_everyone: Some(true),
                ..ItemPatch::default()
            },
        )
        .unwrap();
        let updated = d.items.iter().find(|i| i.id == added_id).unwrap();
        assert!(updated.assign_everyone);
        assert_eq!(updated.assignee, None);
        assert!(updated.assignees.is_empty());
        assert_eq!(updated.certainty.assignee, CertaintyLevel::Stated);

        // Add an item with assign_everyone: true directly.
        let everyone_id = add_item(
            &mut d,
            NewItem {
                item_type: ItemType::Task,
                text: "All-hands prep".into(),
                assignee: Some("alex".into()),
                assignees: vec!["alex".into()],
                assign_everyone: true,
                due: None,
                section: None,
            },
        )
        .unwrap();
        let ev = d.items.iter().find(|i| i.id == everyone_id).unwrap();
        assert!(ev.assign_everyone);
        assert_eq!(ev.assignee, None);
        assert!(ev.assignees.is_empty());

        // Validate resulting document against schemas/meeting.schema.json.
        assert!(schema::validate(Schema::Meeting, &d.to_value()).is_empty());
    }

    #[test]
    fn filter_tasks_from_draft_removes_tasks_and_task_warnings_validating_schema() {
        let mut d = Draft::from_json_str(FIXTURE).unwrap();
        d.warnings.push(cycle_store::Warning {
            code: cycle_store::WarningCode::AssigneeUnknown,
            message: "Speaker 1 unknown".into(),
            t_start_ms: Some(1000),
            t_end_ms: Some(2000),
        });
        assert!(d.items.iter().any(|i| i.item_type == ItemType::Task));
        assert!(d.items.iter().any(|i| i.item_type != ItemType::Task));

        filter_tasks_from_draft(&mut d);
        assert!(d.items.iter().all(|i| i.item_type != ItemType::Task));
        assert!(!d.items.is_empty());
        assert!(d
            .warnings
            .iter()
            .all(|w| w.code != cycle_store::WarningCode::AssigneeUnknown));
        assert!(schema::validate(Schema::Meeting, &d.to_value()).is_empty());
    }

    #[test]
    fn redrafted_tasks_match_by_signature_then_by_source_time() {
        let task = |id: &str, text: &str, who: Option<&str>, at: Option<u64>| {
            let mut i = draft().items[1].clone();
            i.id = id.into();
            i.item_type = ItemType::Task;
            i.text = text.into();
            i.assignee = who.map(String::from);
            i.assignee_name = None;
            i.source = at.map(|t| Source {
                track: "t".into(),
                speaker: "s".into(),
                t_start_ms: t,
                t_end_ms: t + 1000,
                quote: "q".into(),
                verified: true,
                match_score: 1.0,
            });
            i
        };
        let mut note = task("i009", "A note", None, Some(500));
        note.item_type = ItemType::Note;
        let mut old = draft();
        old.items = vec![
            task("i001", "Order the cable", Some("alex"), Some(10_000)),
            task("i002", "Draw the diagram", Some("bob"), Some(20_000)),
            task("i003", "Call the vendor", None, Some(30_000)),
            task("i004", "Gone later", None, Some(90_000)),
            note,
        ];
        let mut new = draft();
        new.items = vec![
            // A new task, matched by nothing.
            task("i001", "Brand new", None, Some(50_000)),
            // The ids are swapped; the text differs only in case and spacing.
            task("i002", " draw  the DIAGRAM ", Some("bob"), Some(21_000)),
            task("i003", "Order the cable", Some("alex"), Some(10_000)),
            // Rephrased, with the quote at about the same time.
            task("i004", "Phone the vendor", None, Some(31_500)),
            // The same text and quote time as the old note: a note is not a task.
            task("i005", "A note", None, Some(500)),
        ];
        new.items[4].item_type = ItemType::Note;

        let pairs = match_redrafted_tasks(&old, &new);
        assert_eq!(
            pairs,
            [
                ("i002".to_string(), "i002".to_string()),
                ("i001".to_string(), "i003".to_string()),
                ("i003".to_string(), "i004".to_string()),
            ]
        );
        // One to one: no id repeats on either side.
        let mut olds: Vec<_> = pairs.iter().map(|p| p.0.clone()).collect();
        olds.sort();
        olds.dedup();
        assert_eq!(olds.len(), pairs.len());
    }

    #[test]
    fn redraft_matching_is_global_and_respects_owners() {
        let task = |id: &str, text: &str, who: Option<&str>, at: u64| {
            let mut i = draft().items[1].clone();
            i.id = id.into();
            i.item_type = ItemType::Task;
            i.text = text.into();
            i.assignee = who.map(String::from);
            i.assignee_name = None;
            i.source = Some(Source {
                track: "t".into(),
                speaker: "s".into(),
                t_start_ms: at,
                t_end_ms: at + 1000,
                quote: "q".into(),
                verified: true,
                match_score: 1.0,
            });
            i
        };
        let with = |items: Vec<Item>| {
            let mut d = draft();
            d.items = items;
            d
        };
        // An earlier new item (2500 ms away) must not take the old task that a later one
        // matches at 0 ms.
        let old = with(vec![task("i001", "Old words", None, 10_000)]);
        let new = with(vec![
            task("i001", "Other words", None, 12_500),
            task("i002", "Rephrased", None, 10_000),
        ]);
        assert_eq!(
            match_redrafted_tasks(&old, &new),
            [("i001".to_string(), "i002".to_string())]
        );

        // The window is inclusive at 3000 ms and closed at 3001 ms.
        let new = with(vec![task("i001", "Rephrased", None, 13_000)]);
        assert_eq!(match_redrafted_tasks(&old, &new).len(), 1);
        let new = with(vec![task("i001", "Rephrased", None, 13_001)]);
        assert!(match_redrafted_tasks(&old, &new).is_empty());

        // Two different owners within three seconds never cross-match.
        let old = with(vec![task("i001", "Order it", Some("alex"), 10_000)]);
        let new = with(vec![task("i001", "Buy it", Some("sam"), 10_500)]);
        assert!(match_redrafted_tasks(&old, &new).is_empty());

        // Of two equal signatures the one with the closest quote time is taken.
        let old = with(vec![
            task("i001", "Same", None, 1_000),
            task("i002", "Same", None, 50_000),
        ]);
        let new = with(vec![task("i001", "Same", None, 50_200)]);
        assert_eq!(
            match_redrafted_tasks(&old, &new),
            [("i002".to_string(), "i001".to_string())]
        );
    }

    #[test]
    fn a_missing_draft_is_none_but_an_unreadable_one_is_an_error() {
        let dir = tmp();
        let files = DraftFiles::new(dir.path());
        assert!(files.load_if_present().unwrap().is_none());
        fs::write(dir.path().join("work").join(DRAFT_FILE), "not json").unwrap();
        assert!(files.load_if_present().is_err());
    }
}
