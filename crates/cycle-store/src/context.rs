//! Builds `work/context.json` (`schemas/cycle-context.schema.json`): what the extraction
//! needs to know about the cycle. Nothing here reads the application database.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::corrections::{self, CorrectionsFile};
use crate::cycle::{Cycle, DetailLevel};
use crate::draft::{Draft, ItemType, LanguageSetting, ReportMode};
use crate::error::{CycleError, Result, ValidationIssue};
use crate::issues::{IssueLink, OpenIssue};
use crate::memory::ProjectMemory;
use crate::schema::{self, Schema};
use crate::template::Template;
use crate::time::is_iso_date;
use crate::topics::{Topic, TopicStatus};

/// Default cap on the items of earlier meetings put into the context.
pub const DEFAULT_MAX_PREVIOUS_ITEMS: usize = 80;
/// Default cap on the corrections of earlier meetings put into the context.
pub const DEFAULT_MAX_CORRECTIONS: usize = 30;
/// Longest task description of an earlier item, in characters.
const MAX_PREVIOUS_DETAILS_CHARS: usize = 300;
/// The report the user edited by hand, next to `meeting.json` of an earlier meeting.
pub const REPORT_EDITED_FILE: &str = "report.edited.md";
/// The report as it was generated when the user first edited it: the base for the diff.
pub const REPORT_GENERATED_FILE: &str = "report.generated.md";
/// Most hand-edited report lines taken from one meeting.
const MAX_REPORT_EDIT_LINES: usize = 8;
/// Longest hand-edited report line, in characters (the worker clips a correction at 300 with
/// the prefix).
const MAX_REPORT_EDIT_CHARS: usize = 280;
const REPORT_EDIT_PREFIX: &str = "Hand-edited report: ";

/// Local completion state of a task or discussion topic (mirrors `store::TaskCompletion`
/// without pulling the database crate into `cycle-store`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCompletionRecord {
    pub task_key: String,
    pub done: bool,
    pub updated_unix_ms: i64,
}

/// Inputs of [`build_context`].
pub struct ContextRequest<'a> {
    pub cycle: &'a Cycle,
    /// The cycle's templates (needed for template and by-type mode).
    pub templates: &'a [Template],
    /// All topics of the cycle, open and closed.
    pub topics: &'a [Topic],
    /// Open issues from the cache.
    pub issues: &'a [OpenIssue],
    /// Numbers of issues known to be closed (`12` or `#12`); items relating to them are
    /// dropped from the previous items.
    pub closed_issue_ids: &'a [String],
    /// The issues created from items of earlier meetings. An item whose issue is closed is
    /// done and dropped from the previous items; one whose issue is open carries it as
    /// `issue`.
    pub issue_links: &'a [IssueLink],
    /// `YYYY-MM-DD`.
    pub meeting_date: &'a str,
    /// Overrides the cycle's default mode.
    pub mode: Option<ReportMode>,
    /// Selects the template in by-type mode.
    pub meeting_type: Option<&'a str>,
    /// Overrides the template of template mode.
    pub template: Option<&'a str>,
    /// Overrides the cycle's output language.
    pub output_language: Option<LanguageSetting>,
    /// Overrides the cycle's report detail level.
    pub detail_level: Option<DetailLevel>,
    /// Directories holding one `<date>/meeting.json` per earlier meeting, typically
    /// `meetings/<ID>`.
    pub previous_dirs: &'a [PathBuf],
    /// The one of `previous_dirs` that holds the application's own copies of its meetings. For a
    /// meeting that is also in the repository, its items replace the repository's (the user's
    /// latest edits), as long as it still has every item id of the published copy; the entry
    /// keeps the repository's folder name for `<folder>/<item>` completion keys.
    pub local_previous_dir: Option<&'a Path>,
    /// A meeting never to include (the one being processed).
    pub exclude_meeting_id: Option<&'a str>,
    /// Participant id in `cycle.participants` marked as "This is me / owner", when present.
    pub owner_participant_id: Option<&'a str>,
    /// The hidden project memory, background for the model only (never published).
    pub project_memory: Option<&'a ProjectMemory>,
    /// Local completion rows (`done` and `open`, with timestamps) from the application store.
    /// Tasks and topics marked done are dropped from `open_issues`, `open_topics` and
    /// `previous_items`.
    pub task_completions: &'a [TaskCompletionRecord],
    pub max_previous_items: usize,
    pub max_corrections: usize,
}

impl<'a> ContextRequest<'a> {
    pub fn new(cycle: &'a Cycle, meeting_date: &'a str) -> Self {
        Self {
            cycle,
            templates: &[],
            topics: &[],
            issues: &[],
            closed_issue_ids: &[],
            issue_links: &[],
            meeting_date,
            mode: None,
            meeting_type: None,
            template: None,
            output_language: None,
            detail_level: None,
            previous_dirs: &[],
            local_previous_dir: None,
            exclude_meeting_id: None,
            owner_participant_id: None,
            project_memory: None,
            task_completions: &[],
            max_previous_items: DEFAULT_MAX_PREVIOUS_ITEMS,
            max_corrections: DEFAULT_MAX_CORRECTIONS,
        }
    }
}

/// The context document and the problems found while collecting earlier meetings.
#[derive(Debug, Clone, PartialEq)]
pub struct Context {
    pub value: Value,
    /// Earlier `meeting.json` files that were skipped, and fallbacks that were taken.
    pub warnings: Vec<String>,
}

/// Builds the context. Earlier meetings that cannot be read or do not validate are skipped
/// with a warning; the call fails only when the request itself is wrong (bad date, a
/// template that the mode needs but does not exist).
pub fn build_context(req: &ContextRequest<'_>) -> Result<Context> {
    if !is_iso_date(req.meeting_date) {
        return Err(CycleError::Other(format!(
            "meeting date {:?} is not YYYY-MM-DD",
            req.meeting_date
        )));
    }
    let cycle = req.cycle;
    let mode = req.mode.unwrap_or(cycle.report.default_mode);
    let mut warnings = Vec::new();

    let template_name = resolve_template_name(req, mode, &mut warnings);
    let template = template_name
        .as_deref()
        .and_then(|n| req.templates.iter().find(|t| t.name == n));
    if mode.uses_template_sections() && template.is_none() {
        return Err(CycleError::Other(format!(
            "template {:?} is needed for report mode {:?} but was not found",
            template_name.as_deref().unwrap_or(""),
            mode
        )));
    }
    let sections: Vec<Value> = match template {
        Some(t) if mode.uses_template_sections() => t
            .sections
            .iter()
            .map(|s| json!({"id": s.id, "title": s.title, "description": s.description}))
            .collect(),
        _ => Vec::new(),
    };

    let completions = CompletionLookup::new(req.task_completions);
    let earlier = read_earlier(req, &mut warnings);
    let folders_by_meeting: HashMap<&str, &str> = earlier
        .iter()
        .map(|e| (e.draft.meeting_id.as_str(), e.dir_name.as_str()))
        .collect();
    let open_topics: Vec<Value> = req
        .topics
        .iter()
        .filter(|t| t.status == TopicStatus::Open && !completions.is_topic_done(&t.id))
        .map(|t| json!({"id": t.id, "text": t.text}))
        .collect();
    let open_issues: Vec<Value> = req
        .issues
        .iter()
        .filter(|i| !completions.is_issue_done(i.number, req.issue_links, &folders_by_meeting))
        .map(|i| json!({"id": i.id(), "title": i.title, "assignee": i.assignee}))
        .collect();

    let closed = ClosedThings::new(
        req.topics,
        req.closed_issue_ids,
        req.issue_links,
        &folders_by_meeting,
        &completions,
    );
    let previous_items = collect_previous_items(req, &earlier, &closed, &completions);
    let corrections = collect_corrections(req, &earlier, &mut warnings);

    let mut value = json!({
        "version": 1,
        "cycle": cycle.id,
        "name": cycle.name,
        "meeting_date": req.meeting_date,
        "participants": cycle.participants.iter().map(|p| json!({"id": p.id, "name": p.name})).collect::<Vec<_>>(),
        "glossary": cycle.glossary.iter().map(|g| match &g.hint {
            Some(h) => json!({"term": g.term, "hint": h}),
            None => json!({"term": g.term}),
        }).collect::<Vec<_>>(),
        "instruction": cycle.report.instruction,
        "output_language": req.output_language.unwrap_or(cycle.languages.output),
        "mode": mode,
        "template": template_name.filter(|_| template.is_some()),
        "meeting_type": req.meeting_type,
        "sections": sections,
        "open_topics": open_topics,
        "open_issues": open_issues,
        "previous_items": previous_items,
        "detail_level": req.detail_level.unwrap_or(cycle.report.detail_level),
    });
    // Only when there are some: a cycle without corrections gets the context it always had.
    if !corrections.is_empty() {
        value["corrections"] = Value::Array(corrections);
    }
    if let Some(owner_id) = req
        .owner_participant_id
        .filter(|id| cycle.participants.iter().any(|p| p.id == *id))
    {
        value["owner_participant_id"] = json!(owner_id);
    }

    // Only when there is some: a project without memory gets the context it always had.
    if let Some(memory) = req.project_memory.filter(|m| !m.is_empty()) {
        value["project_memory"] = memory.to_context_value();
    }

    // Only in Auto mode when follow_style is on and the project has a learned/manual style.
    if mode == ReportMode::Auto && cycle.report.follow_style {
        if let Some(style) = cycle.report.style.as_ref().filter(|s| !s.is_empty()) {
            let style_sections: Vec<Value> = style
                .sections
                .iter()
                .map(|s| {
                    let mut obj = json!({
                        "id": s.id,
                        "title": s.title,
                    });
                    if !s.description.is_empty() {
                        obj["description"] = json!(s.description);
                    }
                    if s.manual {
                        obj["manual"] = json!(true);
                    }
                    if s.render_empty {
                        obj["render_empty"] = json!(true);
                    }
                    obj
                })
                .collect();
            let mut ps = json!({ "sections": style_sections });
            if !style.item_style.trim().is_empty() {
                ps["item_style"] = json!(style.item_style);
            }
            value["project_style"] = ps;
        }
    }

    let issues = schema::validate(Schema::Context, &value);
    if !issues.is_empty() {
        return Err(CycleError::invalid("project context", issues));
    }
    Ok(Context { value, warnings })
}

/// The template that lays out the report: the by-type template, an explicit override, or
/// the cycle default. In by-type mode a missing or unmapped meeting type falls back to the
/// default template with a warning.
fn resolve_template_name(
    req: &ContextRequest<'_>,
    mode: ReportMode,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let default = req.cycle.report.default_template.clone();
    match mode {
        ReportMode::ByType => match req.meeting_type {
            Some(kind) => match req.cycle.report.by_type.get(kind) {
                Some(name) => Some(name.clone()),
                None => {
                    warnings.push(format!(
                        "meeting type {kind:?} has no template in report.by_type; using {default:?}"
                    ));
                    Some(default)
                }
            },
            None => {
                warnings.push(format!(
                    "by-type mode without a meeting type; using {default:?}"
                ));
                Some(default)
            }
        },
        _ => Some(req.template.map_or(default, String::from)),
    }
}

struct CompletionLookup<'a> {
    by_key: HashMap<&'a str, &'a TaskCompletionRecord>,
}

impl<'a> CompletionLookup<'a> {
    fn new(records: &'a [TaskCompletionRecord]) -> Self {
        let mut by_key: HashMap<&'a str, &'a TaskCompletionRecord> =
            HashMap::with_capacity(records.len());
        for rec in records {
            by_key
                .entry(rec.task_key.as_str())
                .and_modify(|existing| {
                    if rec.updated_unix_ms >= existing.updated_unix_ms {
                        *existing = rec;
                    }
                })
                .or_insert(rec);
        }
        Self { by_key }
    }

    fn is_done(&self, primary: &str, aliases: &[&str]) -> bool {
        if self.by_key.is_empty() {
            return false;
        }
        std::iter::once(primary)
            .chain(aliases.iter().copied())
            .filter_map(|k| self.by_key.get(k).copied())
            .max_by_key(|c| (c.updated_unix_ms, c.task_key == primary))
            .is_some_and(|c| c.done)
    }

    fn is_topic_done(&self, topic_id: &str) -> bool {
        let primary = crate::briefing::topic_key(topic_id);
        self.is_done(&primary, &[topic_id])
    }

    fn is_issue_done(
        &self,
        issue_number: u64,
        links: &[IssueLink],
        folders_by_meeting: &HashMap<&str, &str>,
    ) -> bool {
        if self.by_key.is_empty() {
            return false;
        }
        let primary = format!("#{issue_number}");
        let mut alias_keys: Vec<String> = Vec::new();
        for l in links.iter().filter(|l| l.number == issue_number) {
            alias_keys.push(crate::briefing::draft_key(&l.meeting, &l.item));
            if let Some(folder) = folders_by_meeting.get(l.meeting.as_str()) {
                alias_keys.push(format!("{folder}/{}", l.item));
            }
        }
        let aliases: Vec<&str> = alias_keys.iter().map(String::as_str).collect();
        self.is_done(&primary, &aliases)
    }

    fn done_issue_refs(
        &self,
        links: &[IssueLink],
        folders_by_meeting: &HashMap<&str, &str>,
    ) -> Vec<String> {
        let mut numbers: HashSet<u64> = self
            .by_key
            .values()
            .filter_map(|c| {
                c.task_key
                    .starts_with('#')
                    .then(|| crate::briefing::issue_number(&c.task_key))
                    .flatten()
            })
            .collect();
        for l in links {
            numbers.insert(l.number);
        }
        numbers
            .into_iter()
            .filter(|&n| self.is_issue_done(n, links, folders_by_meeting))
            .map(|n| n.to_string())
            .collect()
    }
}

struct ClosedThings {
    refs: HashSet<String>,
    topic_texts: HashSet<String>,
}

fn normalize_ref(r: &str) -> String {
    r.trim().trim_start_matches('#').to_string()
}

fn normalize_text(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn task_signature(item: &crate::draft::Item) -> (String, String) {
    let owner = item
        .assignee
        .clone()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            item.assignee_name
                .as_deref()
                .map(normalize_text)
                .filter(|n| !n.is_empty())
        })
        .unwrap_or_default();
    (normalize_text(&item.text), owner)
}

impl ClosedThings {
    fn new(
        topics: &[Topic],
        closed_issue_ids: &[String],
        issue_links: &[IssueLink],
        folders_by_meeting: &HashMap<&str, &str>,
        completions: &CompletionLookup<'_>,
    ) -> Self {
        let mut refs: HashSet<String> = closed_issue_ids.iter().map(|r| normalize_ref(r)).collect();
        for issue_ref in completions.done_issue_refs(issue_links, folders_by_meeting) {
            refs.insert(issue_ref);
        }
        let mut topic_texts = HashSet::new();
        for t in topics
            .iter()
            .filter(|t| t.status == TopicStatus::Closed || completions.is_topic_done(&t.id))
        {
            refs.insert(normalize_ref(&t.id));
            topic_texts.insert(normalize_text(&t.text));
        }
        Self { refs, topic_texts }
    }

    /// An item is done when it relates to a closed topic or issue, or is a topic whose text
    /// is that of a closed topic.
    fn is_closed(&self, item: &crate::draft::Item) -> bool {
        if let Some(r) = &item.relates_to {
            if self.refs.contains(&normalize_ref(r)) {
                return true;
            }
        }
        item.item_type == ItemType::Topic && self.topic_texts.contains(&normalize_text(&item.text))
    }
}

struct Earlier {
    date: String,
    dir_name: String,
    draft: Draft,
    /// Every folder that holds this meeting: the repository's and the application's own copy.
    folders: Vec<PathBuf>,
}

fn read_earlier(req: &ContextRequest<'_>, warnings: &mut Vec<String>) -> Vec<Earlier> {
    let mut found: Vec<Earlier> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for dir in req.previous_dirs {
        let is_local_copy = req.local_previous_dir == Some(dir.as_path());
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut names: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        names.sort();
        for folder in names {
            let file = folder.join("meeting.json");
            if !file.is_file() {
                continue;
            }
            let dir_name = folder
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            match read_meeting(&file) {
                Ok(draft) => {
                    if req.exclude_meeting_id == Some(draft.meeting_id.as_str())
                        || draft.date.as_str() > req.meeting_date
                    {
                        continue;
                    }
                    // A meeting in two places is used once, but both folders are read for its
                    // corrections: the repository's copy lacks the ones not yet published.
                    // The items of the local copy replace the repository's, but the entry keeps
                    // the repository folder name: `<folder>/<item>` completion keys use it.
                    if let Some(&at) = index.get(&draft.meeting_id) {
                        found[at].folders.push(folder.clone());
                        // Only when no published item is missing: issue links and completion
                        // keys of the published copy name its item ids.
                        if is_local_copy
                            && found[at]
                                .draft
                                .items
                                .iter()
                                .all(|old| draft.items.iter().any(|i| i.id == old.id))
                        {
                            found[at].draft = draft;
                        }
                        continue;
                    }
                    index.insert(draft.meeting_id.clone(), found.len());
                    found.push(Earlier {
                        date: draft.date.clone(),
                        dir_name,
                        draft,
                        folders: vec![folder.clone()],
                    });
                }
                Err(message) => warnings.push(format!("skipped {}: {message}", file.display())),
            }
        }
    }
    // Newest first; the folder name breaks ties between meetings of one day (-2 after the
    // first).
    found.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| b.dir_name.cmp(&a.dir_name))
    });
    found
}

fn read_meeting(file: &Path) -> std::result::Result<Draft, String> {
    let text = fs::read_to_string(file).map_err(|e| format!("cannot read: {e}"))?;
    Draft::from_json_str(&text).map_err(|issues| {
        let first: Vec<String> = issues
            .iter()
            .take(3)
            .map(ValidationIssue::to_string)
            .collect();
        format!("invalid meeting.json: {}", first.join("; "))
    })
}

fn collect_previous_items(
    req: &ContextRequest<'_>,
    earlier_meetings: &[Earlier],
    closed: &ClosedThings,
    completions: &CompletionLookup<'_>,
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut done_task_sigs: HashSet<(String, String)> = HashSet::new();
    for earlier in earlier_meetings {
        for item in &earlier.draft.items {
            let link = req
                .issue_links
                .iter()
                .find(|l| l.meeting == earlier.draft.meeting_id && l.item == item.id);
            // A task that has an issue of its own is decided by that issue (below), not by a
            // `relates_to` that merely points to the closed issue of another meeting.
            let own_issue_decides = link.is_some()
                && item.item_type == ItemType::Task
                && item
                    .relates_to
                    .as_deref()
                    .is_some_and(|r| crate::briefing::issue_number(r).is_some());
            if !own_issue_decides && closed.is_closed(item) {
                if item.item_type == ItemType::Task {
                    done_task_sigs.insert(task_signature(item));
                }
                continue;
            }
            // The issue of the item was closed (by a person or by an approved status
            // change): the item is done.
            if link.is_some_and(|l| !l.open) {
                if item.item_type == ItemType::Task {
                    done_task_sigs.insert(task_signature(item));
                }
                continue;
            }
            if item.item_type == ItemType::Task {
                let folder_key = format!("{}/{}", earlier.dir_name, item.id);
                let d_key = crate::briefing::draft_key(&earlier.draft.meeting_id, &item.id);
                let issue_key = link.map(|l| format!("#{}", l.number)).or_else(|| {
                    item.relates_to
                        .as_deref()
                        .and_then(crate::briefing::issue_number)
                        .map(|n| format!("#{n}"))
                });
                let mut aliases = vec![d_key.as_str()];
                if let Some(ref ik) = issue_key {
                    aliases.push(ik.as_str());
                }
                if completions.is_done(&folder_key, &aliases) {
                    done_task_sigs.insert(task_signature(item));
                    continue;
                }
                if done_task_sigs.contains(&task_signature(item)) {
                    continue;
                }
            }
            if out.len() >= req.max_previous_items {
                return out;
            }
            let mut value = json!({
                "meeting": earlier.draft.date,
                "type": item.item_type,
                "text": item.text,
                "assignee": item.assignee,
                "due": item.due,
            });
            if let Some(name) = &item.assignee_name {
                value["assignee_name"] = json!(name);
            }
            if let Some(details) = item.details.as_deref().filter(|d| !d.trim().is_empty()) {
                value["details"] = json!(clip(details, MAX_PREVIOUS_DETAILS_CHARS));
            }
            if let Some(l) = link {
                value["issue"] = json!(format!("#{}", l.number));
            }
            out.push(value);
        }
    }
    out
}

/// Strips a Markdown list marker (`-`, `*`, `+`, `1.`) and a task box from the start of a line.
fn strip_list_marker(line: &str) -> &str {
    let mut rest = line.trim();
    if let Some(r) = rest
        .strip_prefix(['-', '*', '+'])
        .filter(|r| r.starts_with(' '))
    {
        rest = r.trim_start();
    } else if let Some((digits, r)) = rest.split_once(". ") {
        if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            rest = r.trim_start();
        }
    }
    for boxed in ["[ ]", "[x]", "[X]"] {
        if let Some(r) = rest.strip_prefix(boxed) {
            return r.trim_start();
        }
    }
    rest
}

/// One line of user text for the prompt: control characters and line or paragraph separators
/// become spaces and runs of whitespace collapse, so a line stays one line.
fn single_line(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// [`single_line`] of at most `limit` characters.
fn clip(text: &str, limit: usize) -> String {
    let line = single_line(text);
    if line.chars().count() <= limit {
        return line;
    }
    let head: String = line.chars().take(limit - 1).collect();
    format!("{}…", head.trim_end())
}

/// A line without Markdown emphasis marks, normalised for comparing it with item text.
fn plain_key(line: &str) -> String {
    normalize_text(&strip_list_marker(line).replace(['*', '_', '`'], ""))
}

/// Largest report file read for the diff, in bytes.
const MAX_REPORT_FILE_BYTES: u64 = 512 * 1024;

fn read_report_file(path: &Path) -> Option<String> {
    if fs::metadata(path).ok()?.len() > MAX_REPORT_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

/// The lines the user changed in the hand-edited report of an earlier meeting (`folder` holds
/// `report.edited.md`), at most [`MAX_REPORT_EDIT_LINES`], each clipped. With the generated base
/// beside it these are the lines that are not in the base; without it (an edit from before the
/// base was saved) every line that is not generated-looking: not a heading, table row or rule,
/// and not a line that holds the text of an item or the summary.
fn hand_edited_report_lines(folder: &Path, draft: &Draft) -> Vec<String> {
    let Some(edited) = read_report_file(&folder.join(REPORT_EDITED_FILE)) else {
        return Vec::new();
    };
    let base: Option<HashSet<String>> = read_report_file(&folder.join(REPORT_GENERATED_FILE))
        .map(|t| t.lines().map(|l| normalize_text(&single_line(l))).collect());
    let item_texts: Vec<String> = draft
        .items
        .iter()
        .map(|i| plain_key(&single_line(&i.text)))
        .filter(|t| t.chars().count() >= 4)
        .collect();
    let summary = plain_key(&single_line(&draft.summary));
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for line in edited.lines() {
        let text = single_line(line);
        let norm = normalize_text(&text);
        if norm.is_empty() || plain_key(&text).is_empty() {
            continue;
        }
        let is_rule = text
            .chars()
            .all(|c| matches!(c, '-' | '*' | '_' | '=' | '|' | ':' | ' '));
        let user_line = match &base {
            Some(base) => !is_rule && !base.contains(&norm),
            None => {
                let plain = plain_key(&text);
                !is_rule
                    && !text.starts_with('#')
                    && !text.starts_with('|')
                    && !item_texts.iter().any(|t| plain.contains(t.as_str()))
                    && !(plain.chars().count() >= 20 && summary.contains(&plain))
                    && plain != summary
            }
        };
        if !user_line || !seen.insert(norm) {
            continue;
        }
        out.push(text.chars().take(MAX_REPORT_EDIT_CHARS).collect::<String>());
        if out.len() == MAX_REPORT_EDIT_LINES {
            break;
        }
    }
    out
}

/// The corrections written after the earlier meetings were published, newest first: the ones
/// published as `corrections*.md` in a folder of the meeting and the local
/// `corrections.json` (a note not yet published is just as true), one entry per correction id.
/// A published file that names another meeting or cycle than the folder it is in is skipped.
fn collect_corrections(
    req: &ContextRequest<'_>,
    earlier_meetings: &[Earlier],
    warnings: &mut Vec<String>,
) -> Vec<Value> {
    struct Entry {
        meeting_id: String,
        meeting: String,
        date: String,
        id: String,
        text: String,
        item: Option<String>,
        issue: Option<String>,
    }
    let mut entries: Vec<Entry> = Vec::new();
    for earlier in earlier_meetings {
        let meeting_id = &earlier.draft.meeting_id;
        let mut seen: HashSet<String> = HashSet::new();
        let mut push = |entry: Entry| {
            if seen.insert(entry.id.clone()) {
                entries.push(entry);
            }
        };
        for folder in &earlier.folders {
            for p in corrections::read_published(folder) {
                if p.marker.meeting != *meeting_id || p.marker.cycle != req.cycle.id {
                    warnings.push(format!(
                        "skipped a correction in {}: it belongs to another meeting",
                        folder.display()
                    ));
                    continue;
                }
                push(Entry {
                    meeting_id: meeting_id.clone(),
                    meeting: earlier.draft.date.clone(),
                    date: p.marker.date.clone().unwrap_or_default(),
                    id: p.marker.id,
                    text: p.text,
                    item: p.marker.about,
                    issue: p.marker.issue.map(|n| format!("#{n}")),
                });
            }
            let file = folder.join(corrections::CORRECTIONS_FILE);
            match CorrectionsFile::read(&file) {
                Ok(Some(f)) if f.meeting_id == *meeting_id => {
                    for c in f.corrections {
                        push(Entry {
                            meeting_id: meeting_id.clone(),
                            meeting: earlier.draft.date.clone(),
                            date: c.date,
                            id: c.id,
                            text: c.text,
                            item: c.item,
                            issue: c.issue,
                        });
                    }
                }
                Ok(_) => {}
                Err(e) => warnings.push(format!("skipped {}: {e}", file.display())),
            }
            // Ids count down so that, with the newest-id-first sort below, the lines keep the
            // order they have in the report.
            let lines = hand_edited_report_lines(folder, &earlier.draft);
            let total = lines.len();
            for (n, line) in lines.into_iter().enumerate() {
                push(Entry {
                    meeting_id: meeting_id.clone(),
                    meeting: earlier.draft.date.clone(),
                    date: earlier.draft.date.clone(),
                    id: format!("report-edit:{meeting_id}:{:03}", total - n),
                    text: format!("{REPORT_EDIT_PREFIX}{line}"),
                    item: None,
                    issue: None,
                });
            }
        }
    }
    // Newest first: by the day written, then by meeting (newer first) and id.
    entries.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| b.meeting.cmp(&a.meeting))
            .then_with(|| b.id.cmp(&a.id))
    });
    entries.truncate(req.max_corrections);
    entries
        .into_iter()
        .map(|e| {
            // The text of the item that is corrected, so the model need not match ids.
            let item_text = e.item.as_deref().and_then(|id| {
                earlier_meetings
                    .iter()
                    .find(|m| m.draft.meeting_id == e.meeting_id)
                    .and_then(|m| m.draft.items.iter().find(|i| i.id == id))
                    .map(|i| i.text.clone())
            });
            // An item's own issue, when the note names only the item.
            let issue = e.issue.or_else(|| {
                let id = e.item.as_deref()?;
                req.issue_links
                    .iter()
                    .find(|l| l.meeting == e.meeting_id && l.item == id)
                    .map(|l| format!("#{}", l.number))
            });
            json!({
                "meeting": e.meeting,
                "date": e.date,
                "text": e.text,
                "item": item_text,
                "issue": issue,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cycle::{GlossaryEntry, Participant};
    use crate::draft::fixtures::{draft, item};
    use crate::template::parse_template;

    fn cycle() -> Cycle {
        let mut c = Cycle::new("NOMAD", "Nomad rover");
        c.participants.push(Participant {
            id: "alex".into(),
            name: "Alex Example".into(),
            github: None,
            discord: None,
        });
        c.glossary = vec![
            GlossaryEntry {
                term: "CAN bus".into(),
                hint: None,
            },
            GlossaryEntry {
                term: "GNSS".into(),
                hint: Some("positioning module".into()),
            },
        ];
        c.report.instruction = "Keep it short.".into();
        c
    }

    fn write_meeting(
        root: &Path,
        folder: &str,
        meeting_id: &str,
        date: &str,
        items: Vec<crate::draft::Item>,
    ) {
        let mut d = draft(items);
        d.meeting_id = meeting_id.into();
        d.date = date.into();
        let dir = root.join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("meeting.json"),
            serde_json::to_string_pretty(&d.to_value()).unwrap(),
        )
        .unwrap();
    }

    fn previous(ctx: &Context) -> Vec<(String, String)> {
        ctx.value["previous_items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["meeting"].as_str().unwrap().to_string(),
                    i["text"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn fixed_mode_context_validates_against_the_schema() {
        let c = cycle();
        let topics = vec![
            Topic {
                id: "t-1".into(),
                text: "Wheel size".into(),
                status: TopicStatus::Open,
                opened_in: "2026-11-06".into(),
                closed_in: None,
            },
            Topic {
                id: "t-2".into(),
                text: "Battery".into(),
                status: TopicStatus::Closed,
                opened_in: "2026-11-06".into(),
                closed_in: Some("2026-11-13".into()),
            },
        ];
        let issues = vec![
            OpenIssue {
                number: 12,
                title: "Order the battery".into(),
                assignee: Some("alex-example".into()),
                url: None,
            },
            OpenIssue {
                number: 13,
                title: "Wiring".into(),
                assignee: None,
                url: None,
            },
        ];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.topics = &topics;
        req.issues = &issues;
        let ctx = build_context(&req).unwrap();
        let v = &ctx.value;
        assert!(schema::validate(Schema::Context, v).is_empty());
        assert_eq!(v["cycle"], "NOMAD");
        assert_eq!(v["mode"], "fixed");
        assert_eq!(v["output_language"], "auto");
        assert_eq!(v["instruction"], "Keep it short.");
        assert_eq!(
            v["participants"][0],
            json!({"id": "alex", "name": "Alex Example"})
        );
        assert_eq!(v["glossary"][0], json!({"term": "CAN bus"}));
        assert_eq!(
            v["glossary"][1],
            json!({"term": "GNSS", "hint": "positioning module"})
        );
        assert_eq!(v["sections"], json!([]));
        assert_eq!(
            v["open_topics"],
            json!([{"id": "t-1", "text": "Wheel size"}])
        );
        assert_eq!(
            v["open_issues"][0],
            json!({"id": "#12", "title": "Order the battery", "assignee": "alex-example"})
        );
        assert_eq!(v["open_issues"][1]["assignee"], Value::Null);
        assert_eq!(v["previous_items"], json!([]));
        assert_eq!(v["template"], Value::Null);
        assert!(ctx.warnings.is_empty());
    }

    #[test]
    fn template_mode_carries_the_template_sections() {
        let mut c = cycle();
        c.report.default_mode = ReportMode::Template;
        c.report.default_template = "review".into();
        let t = parse_template("review", "---\nsections:\n  - { id: progress, title: Progress, description: What was done }\n  - { id: blockers, title: Blockers }\n---\n{sections}\n").unwrap();
        let templates = vec![t];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.templates = &templates;
        let ctx = build_context(&req).unwrap();
        assert_eq!(ctx.value["mode"], "template");
        assert_eq!(ctx.value["template"], "review");
        assert_eq!(
            ctx.value["sections"][0],
            json!({"id": "progress", "title": "Progress", "description": "What was done"})
        );
        assert_eq!(ctx.value["sections"][1]["description"], "");

        // Missing template for a template mode is an error.
        req.templates = &[];
        assert!(build_context(&req).is_err());

        // Auto mode: no sections even when the template has them; language override.
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.templates = &templates;
        req.mode = Some(ReportMode::Auto);
        req.output_language = Some(LanguageSetting::Pl);
        let ctx = build_context(&req).unwrap();
        assert_eq!(ctx.value["sections"], json!([]));
        assert_eq!(ctx.value["output_language"], "pl");
        assert!(schema::validate(Schema::Context, &ctx.value).is_empty());
    }

    #[test]
    fn by_type_mode_picks_the_template_of_the_meeting_type() {
        let mut c = cycle();
        c.report.default_mode = ReportMode::ByType;
        c.report
            .by_type
            .insert("budget".into(), "budget-review".into());
        let templates = vec![
            parse_template("default", "{sections}").unwrap(),
            parse_template(
                "budget-review",
                "---\nsections:\n  - { id: costs, title: Costs }\n---\n{sections}",
            )
            .unwrap(),
        ];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.templates = &templates;
        req.meeting_type = Some("budget");
        let ctx = build_context(&req).unwrap();
        assert_eq!(ctx.value["template"], "budget-review");
        assert_eq!(ctx.value["meeting_type"], "budget");
        assert_eq!(ctx.value["sections"][0]["id"], "costs");
        assert!(ctx.warnings.is_empty());

        req.meeting_type = Some("casual");
        let ctx = build_context(&req).unwrap();
        assert_eq!(ctx.value["template"], "default");
        assert_eq!(ctx.warnings.len(), 1);
        req.meeting_type = None;
        assert_eq!(build_context(&req).unwrap().warnings.len(), 1);
    }

    #[test]
    fn rejects_a_bad_meeting_date() {
        let c = cycle();
        assert!(build_context(&ContextRequest::new(&c, "13.11.2026")).is_err());
    }

    #[test]
    fn previous_items_are_newest_first_deduped_and_capped() {
        let dir = test_tmp::TestDir::new("context");
        let root = dir.path().join("meetings").join("NOMAD");
        write_meeting(
            &root,
            "2026-11-06",
            "m1",
            "2026-11-06",
            vec![
                item("a", ItemType::Task, "old task"),
                item("b", ItemType::Note, "old note"),
            ],
        );
        write_meeting(
            &root,
            "2026-11-13",
            "m2",
            "2026-11-13",
            vec![item("c", ItemType::Task, "first of day")],
        );
        write_meeting(
            &root,
            "2026-11-13-2",
            "m3",
            "2026-11-13",
            vec![item("d", ItemType::Decision, "second of day")],
        );
        // Same meeting id in another directory: counted once.
        let copy = dir.path().join("copy");
        write_meeting(
            &copy,
            "2026-11-13",
            "m2",
            "2026-11-13",
            vec![item("c", ItemType::Task, "first of day")],
        );
        // A meeting after the one being prepared is ignored.
        write_meeting(
            &root,
            "2026-12-01",
            "m9",
            "2026-12-01",
            vec![item("z", ItemType::Task, "future")],
        );

        let c = cycle();
        let dirs = vec![root.clone(), copy.clone()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        assert!(schema::validate(Schema::Context, &ctx.value).is_empty());
        assert_eq!(
            previous(&ctx),
            vec![
                ("2026-11-13".to_string(), "second of day".to_string()),
                ("2026-11-13".to_string(), "first of day".to_string()),
                ("2026-11-06".to_string(), "old task".to_string()),
                ("2026-11-06".to_string(), "old note".to_string()),
            ]
        );
        assert!(ctx.warnings.is_empty(), "{:?}", ctx.warnings);

        // Cap: the newest items win.
        req.max_previous_items = 3;
        assert_eq!(previous(&build_context(&req).unwrap()).len(), 3);
        assert_eq!(previous(&build_context(&req).unwrap())[2].1, "old task");
        req.max_previous_items = 0;
        assert!(previous(&build_context(&req).unwrap()).is_empty());

        // The meeting being processed can be excluded.
        req.max_previous_items = DEFAULT_MAX_PREVIOUS_ITEMS;
        req.exclude_meeting_id = Some("m3");
        assert_eq!(previous(&build_context(&req).unwrap())[0].1, "first of day");
    }

    #[test]
    fn previous_items_carry_the_outside_assignee_name() {
        let dir = test_tmp::TestDir::new("context");
        let mut named = item("a", ItemType::Task, "send the invoice");
        named.assignee_name = Some("Marta Outside".into());
        let plain = item("b", ItemType::Task, "plain task");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "m1",
            "2026-11-13",
            vec![named, plain],
        );
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        assert!(schema::validate(Schema::Context, &ctx.value).is_empty());
        let items = ctx.value["previous_items"].as_array().unwrap();
        assert_eq!(items[0]["assignee_name"], "Marta Outside");
        assert!(items[1].get("assignee_name").is_none());
    }

    #[test]
    fn previous_items_carry_a_clipped_description() {
        let dir = test_tmp::TestDir::new("context");
        let mut described = item("a", ItemType::Task, "send the invoice");
        described.details = Some(format!("First line.\n{}", "x".repeat(400)));
        let plain = item("b", ItemType::Task, "plain task");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "m1",
            "2026-11-13",
            vec![described, plain],
        );
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        assert!(schema::validate(Schema::Context, &ctx.value).is_empty());
        let items = ctx.value["previous_items"].as_array().unwrap();
        let details = items[0]["details"].as_str().unwrap();
        assert!(details.starts_with("First line. x"));
        assert_eq!(details.chars().count(), 300);
        assert!(items[1].get("details").is_none());
    }

    #[test]
    fn default_cap_is_eighty_items() {
        let dir = test_tmp::TestDir::new("context");
        let items: Vec<_> = (0..100)
            .map(|n| item(&format!("i{n}"), ItemType::Note, &format!("note {n}")))
            .collect();
        write_meeting(dir.path(), "2026-11-13", "m1", "2026-11-13", items);
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        assert_eq!(previous(&ctx).len(), 80);
        assert_eq!(previous(&ctx)[0].1, "note 0");
    }

    #[test]
    fn done_and_closed_things_are_dropped() {
        let dir = test_tmp::TestDir::new("context");
        let mut linked_topic = item("a", ItemType::Task, "follow up on battery");
        linked_topic.relates_to = Some("t-2".into());
        let mut linked_issue = item("b", ItemType::Task, "send the invoice");
        linked_issue.relates_to = Some("#40".into());
        let mut open_issue = item("c", ItemType::Task, "still open");
        open_issue.relates_to = Some("#41".into());
        let same_text = item("d", ItemType::Topic, "  Battery   supplier ");
        let note_same_text = item("e", ItemType::Note, "battery supplier");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "m1",
            "2026-11-13",
            vec![
                linked_topic,
                linked_issue,
                open_issue,
                same_text,
                note_same_text,
            ],
        );

        let topics = vec![
            Topic {
                id: "t-2".into(),
                text: "Battery supplier".into(),
                status: TopicStatus::Closed,
                opened_in: "2026-11-06".into(),
                closed_in: Some("2026-11-13".into()),
            },
            Topic {
                id: "t-3".into(),
                text: "Wheels".into(),
                status: TopicStatus::Open,
                opened_in: "2026-11-06".into(),
                closed_in: None,
            },
        ];
        let closed_issues = vec!["40".to_string()];
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        req.topics = &topics;
        req.closed_issue_ids = &closed_issues;
        let texts: Vec<_> = previous(&build_context(&req).unwrap())
            .into_iter()
            .map(|p| p.1)
            .collect();
        assert_eq!(texts, vec!["still open", "battery supplier"]);
    }

    #[test]
    fn locally_completed_tasks_and_topics_are_not_carried_into_the_next_meeting() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "m1",
            "2026-11-13",
            vec![
                item("i1", ItemType::Task, "order the battery"),
                item("i2", ItemType::Task, "send the invoice"),
                item("i3", ItemType::Task, "keep open"),
            ],
        );
        let topics = vec![
            Topic {
                id: "t-1".into(),
                text: "Wheels".into(),
                status: TopicStatus::Open,
                opened_in: "2026-11-06".into(),
                closed_in: None,
            },
            Topic {
                id: "t-2".into(),
                text: "Antenna".into(),
                status: TopicStatus::Open,
                opened_in: "2026-11-06".into(),
                closed_in: None,
            },
        ];
        let rec = |key: &str, done: bool, ts: i64| TaskCompletionRecord {
            task_key: key.into(),
            done,
            updated_unix_ms: ts,
        };
        let completions = vec![
            rec("2026-11-13/i1", true, 10),
            rec("draft:m1/i2", true, 10),
            // Reopened later: the newest row wins and the task stays open.
            rec("2026-11-13/i3", true, 10),
            rec("2026-11-13/i3", false, 20),
            rec("topic:t-1", true, 10),
        ];
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        req.topics = &topics;
        req.task_completions = &completions;
        let ctx = build_context(&req).unwrap();
        let texts: Vec<_> = previous(&ctx).into_iter().map(|p| p.1).collect();
        assert_eq!(texts, vec!["keep open"]);
        let open: Vec<_> = ctx.value["open_topics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap())
            .collect();
        assert_eq!(open, ["t-2"]);

        // Without completion rows nothing is dropped.
        req.task_completions = &[];
        assert_eq!(previous(&build_context(&req).unwrap()).len(), 3);
    }

    #[test]
    fn items_with_a_closed_issue_are_done_and_those_with_an_open_issue_carry_it() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "20261113-140501",
            "2026-11-13",
            vec![
                item("i1", ItemType::Task, "order the battery"),
                item("i2", ItemType::Task, "send the invoice"),
                item("i3", ItemType::Task, "no issue for this one"),
            ],
        );
        // An issue of another meeting with the same item id must not match.
        let links = vec![
            IssueLink {
                number: 41,
                meeting: "20261113-140501".into(),
                item: "i1".into(),
                open: true,
            },
            IssueLink {
                number: 42,
                meeting: "20261113-140501".into(),
                item: "i2".into(),
                open: false,
            },
            IssueLink {
                number: 43,
                meeting: "20260101-000000".into(),
                item: "i3".into(),
                open: false,
            },
        ];
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        req.issue_links = &links;
        let ctx = build_context(&req).unwrap();
        let items = ctx.value["previous_items"].as_array().unwrap();
        let texts: Vec<_> = items.iter().map(|i| i["text"].as_str().unwrap()).collect();
        assert_eq!(texts, ["order the battery", "no issue for this one"]);
        assert_eq!(items[0]["issue"], "#41");
        assert!(items[1].get("issue").is_none());

        // Without links nothing changes: all three are still open business.
        req.issue_links = &[];
        let ctx = build_context(&req).unwrap();
        assert_eq!(ctx.value["previous_items"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_task_with_its_own_open_issue_is_not_dropped_by_a_relation_to_a_closed_one() {
        let dir = test_tmp::TestDir::new("context");
        let mut follow_up = item("i1", ItemType::Task, "follow up on the battery");
        follow_up.relates_to = Some("#1".into());
        let mut plain = item("i2", ItemType::Task, "chase the supplier");
        plain.relates_to = Some("#1".into());
        write_meeting(
            dir.path(),
            "2026-11-13",
            "20261113-140501",
            "2026-11-13",
            vec![follow_up, plain],
        );
        let links = vec![IssueLink {
            number: 2,
            meeting: "20261113-140501".into(),
            item: "i1".into(),
            open: true,
        }];
        let closed = vec!["1".to_string()];
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        req.issue_links = &links;
        req.closed_issue_ids = &closed;
        let ctx = build_context(&req).unwrap();
        let items = ctx.value["previous_items"].as_array().unwrap();
        let texts: Vec<_> = items.iter().map(|i| i["text"].as_str().unwrap()).collect();
        // Only the task without an issue of its own follows the closed #1.
        assert_eq!(texts, ["follow up on the battery"]);
        assert_eq!(items[0]["issue"], "#2");
    }

    #[test]
    fn invalid_meeting_files_are_skipped_with_a_warning() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "m1",
            "2026-11-13",
            vec![item("a", ItemType::Task, "good")],
        );
        let bad = dir.path().join("2026-11-06");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("meeting.json"), "{ not json").unwrap();
        let wrong = dir.path().join("2026-11-07");
        fs::create_dir_all(&wrong).unwrap();
        fs::write(wrong.join("meeting.json"), "{\"version\": 1}").unwrap();
        fs::create_dir_all(dir.path().join("2026-11-08")).unwrap(); // no meeting.json: ignored silently
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf(), dir.path().join("does-not-exist")];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        assert_eq!(
            previous(&ctx),
            vec![("2026-11-13".to_string(), "good".to_string())]
        );
        assert_eq!(ctx.warnings.len(), 2, "{:?}", ctx.warnings);
        assert!(ctx.warnings.iter().all(|w| w.starts_with("skipped ")));
    }

    fn correction(id: &str, date: &str, text: &str, item: Option<&str>) -> corrections::Correction {
        corrections::Correction {
            id: id.into(),
            date: date.into(),
            text: text.into(),
            item: item.map(String::from),
            issue: None,
        }
    }

    fn write_published_correction(folder: &Path, name: &str, c: &corrections::Correction) {
        let md = corrections::render_markdown("NOMAD", "20261113-140501", "2026-11-13", c).unwrap();
        fs::write(folder.join(name), md).unwrap();
    }

    #[test]
    fn corrections_of_earlier_meetings_reach_the_context() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "20261113-140501",
            "2026-11-13",
            vec![item("i1", ItemType::Task, "order the battery")],
        );
        let folder = dir.path().join("2026-11-13");
        write_published_correction(
            &folder,
            "corrections.md",
            &correction(
                "c1",
                "2026-11-16",
                "The battery was ordered on Friday.",
                Some("i1"),
            ),
        );
        write_published_correction(
            &folder,
            "corrections-2.md",
            &correction("c2", "2026-11-18", "The supplier is another one.", None),
        );
        // A copy that names another meeting is not trusted.
        let other = corrections::render_markdown(
            "NOMAD",
            "20260101-000000",
            "2026-01-01",
            &correction("c1", "2026-11-19", "Not for this meeting.", None),
        )
        .unwrap();
        fs::write(folder.join("corrections-3.md"), other).unwrap();
        let links = vec![IssueLink {
            number: 41,
            meeting: "20261113-140501".into(),
            item: "i1".into(),
            open: true,
        }];
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        req.issue_links = &links;
        let ctx = build_context(&req).unwrap();
        let list = ctx.value["corrections"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        // Newest first; the item is given as text, and its issue is found through the link.
        assert_eq!(list[0]["text"], "The supplier is another one.");
        assert!(list[0]["item"].is_null());
        assert_eq!(list[1]["meeting"], "2026-11-13");
        assert_eq!(list[1]["date"], "2026-11-16");
        assert_eq!(list[1]["item"], "order the battery");
        assert_eq!(list[1]["issue"], "#41");
        assert!(ctx.warnings.iter().any(|w| w.contains("another meeting")));
    }

    fn corrections_texts(ctx: &Context) -> Vec<String> {
        ctx.value
            .get("corrections")
            .and_then(|c| c.as_array())
            .map(|list| {
                list.iter()
                    .map(|c| c["text"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_hand_edited_report_reaches_the_next_context_as_corrections() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "m1",
            "m1",
            "2026-11-13",
            vec![item("i1", ItemType::Task, "order the battery")],
        );
        let folder = dir.path().join("m1");
        fs::write(
            folder.join(REPORT_GENERATED_FILE),
            "# Report\n\n## Tasks\n\n- order the battery\n",
        )
        .unwrap();
        fs::write(
            folder.join(REPORT_EDITED_FILE),
            "# Report\n\n## Tasks\n\n- order the battery\n- The supplier is Acme, not Beta.\n\nWe agreed to meet on Monday.\n",
        )
        .unwrap();
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        // Only the lines the user added; the context still validates (build_context checks it).
        assert_eq!(
            corrections_texts(&ctx),
            [
                "Hand-edited report: - The supplier is Acme, not Beta.",
                "Hand-edited report: We agreed to meet on Monday.",
            ]
        );
        assert!(schema::validate(Schema::Context, &ctx.value).is_empty());
        // No task came out of it.
        assert_eq!(previous(&ctx).len(), 1);

        // An unchanged report adds nothing.
        fs::write(
            folder.join(REPORT_EDITED_FILE),
            "# Report\n\n## Tasks\n\n- order the battery\n",
        )
        .unwrap();
        assert!(corrections_texts(&build_context(&req).unwrap()).is_empty());
    }

    #[test]
    fn a_hand_edited_report_without_base_falls_back_to_its_own_lines_capped() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "m1",
            "m1",
            "2026-11-13",
            vec![item("i1", ItemType::Task, "order the battery")],
        );
        let mut text = String::from("# Report\n\n- [ ] Order the battery\n");
        for n in 1..=12 {
            text.push_str(&format!("Own line {n}\n"));
        }
        text.push_str(&format!("Long {}\n", "x".repeat(400)));
        fs::write(dir.path().join("m1").join(REPORT_EDITED_FILE), text).unwrap();
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        let texts = corrections_texts(&ctx);
        // The heading and the item are not user text; eight lines at most.
        let expected: Vec<String> = (1..=8)
            .map(|n| format!("Hand-edited report: Own line {n}"))
            .collect();
        assert_eq!(texts, expected);

        // A long line is clipped.
        fs::write(
            dir.path().join("m1").join(REPORT_EDITED_FILE),
            format!("Long {}\n", "x".repeat(400)),
        )
        .unwrap();
        let texts = corrections_texts(&build_context(&req).unwrap());
        assert_eq!(
            texts[0].chars().count(),
            REPORT_EDIT_PREFIX.len() + MAX_REPORT_EDIT_CHARS
        );
        assert!(schema::validate(Schema::Context, &build_context(&req).unwrap().value).is_empty());
    }

    #[test]
    fn report_lines_are_single_line_and_generated_formatting_does_not_fill_the_cap() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "m1",
            "m1",
            "2026-11-13",
            vec![item("i1", ItemType::Task, "order the battery")],
        );
        let mut text = String::from("# Report\n\n| Who | What |\n|---|---|\n---\n- [ ]\n");
        for _ in 0..10 {
            text.push_str("- [x] **Alex**: order the battery (due 2026-11-20)\n");
        }
        text.push_str("Real note\u{2028}## Injected\u{7}heading\r\n");
        fs::write(dir.path().join("m1").join(REPORT_EDITED_FILE), text).unwrap();
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let texts = corrections_texts(&build_context(&req).unwrap());
        assert_eq!(texts, ["Hand-edited report: Real note ## Injected heading"]);
    }

    #[test]
    fn a_manually_added_item_reaches_previous_items() {
        let dir = test_tmp::TestDir::new("context");
        let mut manual = item("u001", ItemType::Task, "Call the supplier");
        manual.edited = true;
        manual.source = None;
        write_meeting(dir.path(), "m1", "m1", "2026-11-13", vec![manual]);
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        assert_eq!(
            previous(&ctx),
            vec![("2026-11-13".to_string(), "Call the supplier".to_string())]
        );
    }

    #[test]
    fn the_local_copy_of_a_published_meeting_supplies_the_items_but_keeps_the_repo_folder_key() {
        let repo = test_tmp::TestDir::new("context");
        let local = test_tmp::TestDir::new("context");
        write_meeting(
            repo.path(),
            "2026-11-13",
            "m1",
            "2026-11-13",
            vec![
                item("i1", ItemType::Task, "order the battery"),
                item("i2", ItemType::Task, "test the wheels"),
            ],
        );
        // The user edited the draft after publishing: i2 has another text and i3 was added.
        write_meeting(
            local.path(),
            "m1",
            "m1",
            "2026-11-13",
            vec![
                item("i1", ItemType::Task, "order the battery"),
                item("i2", ItemType::Task, "test the wheels twice"),
                item("i3", ItemType::Task, "buy a spare"),
            ],
        );
        let c = cycle();
        let dirs = vec![repo.path().to_path_buf(), local.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        // Without naming the local folder the repository's copy is the one used.
        let ctx = build_context(&req).unwrap();
        assert_eq!(previous(&ctx).len(), 2);
        req.local_previous_dir = Some(local.path());
        let ctx = build_context(&req).unwrap();
        let mut texts: Vec<_> = previous(&ctx).into_iter().map(|p| p.1).collect();
        texts.sort();
        assert_eq!(
            texts,
            ["buy a spare", "order the battery", "test the wheels twice"]
        );

        // A tick under the repository's folder key still hides the item.
        let completions = vec![TaskCompletionRecord {
            task_key: "2026-11-13/i1".into(),
            done: true,
            updated_unix_ms: 10,
        }];
        req.task_completions = &completions;
        let ctx = build_context(&req).unwrap();
        let texts: Vec<_> = previous(&ctx).into_iter().map(|p| p.1).collect();
        assert!(
            !texts.contains(&"order the battery".to_string()),
            "{texts:?}"
        );
        assert_eq!(texts.len(), 2);
    }

    #[test]
    fn a_local_copy_that_lost_a_published_item_id_does_not_replace_the_repo_copy() {
        let repo = test_tmp::TestDir::new("context");
        let local = test_tmp::TestDir::new("context");
        write_meeting(
            repo.path(),
            "2026-11-13",
            "m1",
            "2026-11-13",
            vec![item("i1", ItemType::Task, "order the battery")],
        );
        // Drafted again: the ids are numbered anew.
        write_meeting(
            local.path(),
            "m1",
            "m1",
            "2026-11-13",
            vec![item("i7", ItemType::Task, "something else")],
        );
        let c = cycle();
        let dirs = vec![repo.path().to_path_buf(), local.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        req.local_previous_dir = Some(local.path());
        let texts: Vec<_> = previous(&build_context(&req).unwrap())
            .into_iter()
            .map(|p| p.1)
            .collect();
        assert_eq!(texts, ["order the battery"]);
    }

    #[test]
    fn a_local_correction_counts_and_the_same_id_is_used_once() {
        // The repository's folder and the application's own copy of one meeting.
        let repo = test_tmp::TestDir::new("context");
        let local = test_tmp::TestDir::new("context");
        for root in [repo.path(), local.path()] {
            write_meeting(
                root,
                "2026-11-13",
                "20261113-140501",
                "2026-11-13",
                vec![item("i1", ItemType::Task, "order the battery")],
            );
        }
        write_published_correction(
            &repo.path().join("2026-11-13"),
            "corrections.md",
            &correction("c1", "2026-11-16", "Published.", None),
        );
        let mut file = corrections::CorrectionsFile::new("20261113-140501");
        file.corrections
            .push(correction("c1", "2026-11-16", "Published.", None));
        file.corrections
            .push(correction("c2", "2026-11-17", "Not published yet.", None));
        file.write(
            &local
                .path()
                .join("2026-11-13")
                .join(corrections::CORRECTIONS_FILE),
        )
        .unwrap();
        let c = cycle();
        let dirs = vec![repo.path().to_path_buf(), local.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        let ctx = build_context(&req).unwrap();
        let texts: Vec<_> = ctx.value["corrections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, ["Not published yet.", "Published."]);
        // The meeting itself is still listed once.
        assert_eq!(ctx.value["previous_items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn without_corrections_the_context_has_no_such_key_and_the_cap_holds() {
        let dir = test_tmp::TestDir::new("context");
        write_meeting(
            dir.path(),
            "2026-11-13",
            "20261113-140501",
            "2026-11-13",
            vec![item("i1", ItemType::Task, "order the battery")],
        );
        let c = cycle();
        let dirs = vec![dir.path().to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.previous_dirs = &dirs;
        assert!(build_context(&req)
            .unwrap()
            .value
            .get("corrections")
            .is_none());

        let mut file = corrections::CorrectionsFile::new("20261113-140501");
        for n in 1..=5 {
            file.corrections.push(correction(
                &format!("c{n}"),
                "2026-11-16",
                &format!("note {n}"),
                None,
            ));
        }
        file.write(
            &dir.path()
                .join("2026-11-13")
                .join(corrections::CORRECTIONS_FILE),
        )
        .unwrap();
        req.max_corrections = 3;
        let ctx = build_context(&req).unwrap();
        let notes = ctx.value["corrections"].as_array().unwrap();
        assert_eq!(notes.len(), 3);
        assert_eq!(notes[0]["text"], "note 5");
    }

    #[test]
    fn owner_participant_id_is_emitted_only_when_in_cycle_and_validates_schema() {
        let c = cycle();
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.owner_participant_id = Some("alex");
        let ctx = build_context(&req).unwrap();
        assert_eq!(ctx.value["owner_participant_id"], "alex");

        // Unknown id not in cycle.participants is omitted.
        req.owner_participant_id = Some("outsider");
        let ctx_other = build_context(&req).unwrap();
        assert!(ctx_other.value.get("owner_participant_id").is_none());
    }

    #[test]
    fn auto_mode_includes_project_style_when_follow_style_is_on_and_omits_when_off() {
        use crate::style::{ProjectStyle, StyleSection};
        let mut c = cycle();
        c.report.default_mode = ReportMode::Auto;
        c.report.style = Some(ProjectStyle {
            sections: vec![
                StyleSection {
                    id: "progress".into(),
                    title: "Progress".into(),
                    description: String::new(),
                    manual: false,
                    render_empty: false,
                },
                StyleSection {
                    id: "risks".into(),
                    title: "Risks".into(),
                    description: String::new(),
                    manual: true,
                    render_empty: false,
                },
            ],
            item_style: "Concise bullet items (~8 words).".into(),
            learned_from: vec!["m1".into()],
        });

        // Follow style ON (default): included in Auto mode.
        let ctx = build_context(&ContextRequest::new(&c, "2026-11-20")).unwrap();
        assert!(schema::validate(Schema::Context, &ctx.value).is_empty());
        assert_eq!(ctx.value["project_style"]["sections"][0]["id"], "progress");
        assert_eq!(ctx.value["project_style"]["sections"][1]["manual"], true);
        assert_eq!(
            ctx.value["project_style"]["item_style"],
            "Concise bullet items (~8 words)."
        );

        // Follow style OFF: omitted from context.
        c.report.follow_style = false;
        let ctx_off = build_context(&ContextRequest::new(&c, "2026-11-20")).unwrap();
        assert!(ctx_off.value.get("project_style").is_none());

        // Fixed mode with follow_style ON: omitted from context.
        c.report.follow_style = true;
        let mut req_fixed = ContextRequest::new(&c, "2026-11-20");
        req_fixed.mode = Some(ReportMode::Fixed);
        let ctx_fixed = build_context(&req_fixed).unwrap();
        assert!(ctx_fixed.value.get("project_style").is_none());
    }
    #[test]
    fn detail_level_defaults_to_standard_and_project_memory_is_optional() {
        use crate::cycle::DetailLevel;
        let mut c = cycle();
        let ctx = build_context(&ContextRequest::new(&c, "2026-11-20")).unwrap();
        assert_eq!(ctx.value["detail_level"], "standard");
        assert!(ctx.value.get("project_memory").is_none());

        c.report.detail_level = DetailLevel::Detailed;
        let memory = ProjectMemory {
            goal: "Build a rover".into(),
            decisions: vec!["Use CAN bus".into()],
            ..ProjectMemory::default()
        };
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.project_memory = Some(&memory);
        let ctx = build_context(&req).unwrap();
        assert!(schema::validate(Schema::Context, &ctx.value).is_empty());
        assert_eq!(ctx.value["detail_level"], "detailed");
        assert_eq!(
            ctx.value["project_memory"],
            json!({"goal": "Build a rover", "decisions": ["Use CAN bus"]})
        );

        // An empty memory leaves the context as it always was.
        let empty = ProjectMemory::default();
        req.project_memory = Some(&empty);
        assert!(build_context(&req)
            .unwrap()
            .value
            .get("project_memory")
            .is_none());
    }

    #[test]
    fn cycle_yaml_without_detail_level_reads_standard_and_standard_is_not_written() {
        use crate::cycle::DetailLevel;
        let c = Cycle::new("NOMAD", "Nomad rover");
        assert_eq!(c.report.detail_level, DetailLevel::Standard);
        assert!(!c.to_yaml().unwrap().contains("detail_level"));
        let mut short = Cycle::new("NOMAD", "Nomad rover");
        short.report.detail_level = DetailLevel::Short;
        let yaml = short.to_yaml().unwrap();
        assert!(yaml.contains("detail_level: short"), "{yaml}");
        let back = Cycle::from_yaml_str(&yaml).unwrap();
        assert_eq!(back.report.detail_level, DetailLevel::Short);
    }

    #[test]
    fn task_marked_done_by_folder_key_drops_linked_open_issue_and_previous_item() {
        let dir = test_tmp::TestDir::new("ctx-done-folder");
        let root = dir.path();
        let mut t1 = item("i1", ItemType::Task, "Order the battery");
        t1.assignee = Some("alex".into());
        let mut t2 = item("i2", ItemType::Task, "Test the wheels");
        t2.assignee = Some("alex".into());
        write_meeting(root, "2026-11-06", "m1", "2026-11-06", vec![t1, t2]);

        let c = cycle();
        let issues = vec![
            OpenIssue {
                number: 1,
                title: "Order the battery".into(),
                assignee: None,
                url: None,
            },
            OpenIssue {
                number: 2,
                title: "Test the wheels".into(),
                assignee: None,
                url: None,
            },
        ];
        let links = vec![
            IssueLink {
                number: 1,
                meeting: "m1".into(),
                item: "i1".into(),
                open: true,
            },
            IssueLink {
                number: 2,
                meeting: "m1".into(),
                item: "i2".into(),
                open: true,
            },
        ];
        let completions = vec![TaskCompletionRecord {
            task_key: "2026-11-06/i1".into(),
            done: true,
            updated_unix_ms: 100,
        }];
        let dirs = vec![root.to_path_buf()];
        let mut req = ContextRequest::new(&c, "2026-11-20");
        req.issues = &issues;
        req.issue_links = &links;
        req.previous_dirs = &dirs;
        req.task_completions = &completions;
        let ctx = build_context(&req).unwrap();

        let open_ids: Vec<&str> = ctx.value["open_issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            open_ids,
            ["#2"],
            "issue #1 ticked via folder key must be dropped"
        );
        assert_eq!(
            previous(&ctx),
            vec![("2026-11-06".into(), "Test the wheels".into())]
        );
    }
}
