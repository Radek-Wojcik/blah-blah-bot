//! The briefing: what a team still has to do before the next meeting of a cycle.
//!
//! Everything here is pure except [`meeting_tasks`], which reads the `meeting.json` files of
//! the cycle. The rules:
//!
//! * [`merge_tasks`] puts the open issues and the task items of earlier meetings into one
//!   list: a meeting task that points to an issue (`relates_to` of `#12` or `12`) is shown
//!   once, as the issue; a meeting task that points to an issue that is no longer open, or to
//!   a closed topic, is done; the same task repeated in a later meeting is shown once.
//! * [`group_tasks`] groups open tasks by person (a GitHub login is mapped to the cycle's
//!   participant), puts the tasks nobody owns into their own group, sorts each group by due
//!   date and marks the overdue ones against a date that the caller passes in.
//! * [`open_topics`] keeps the open topics.
//!
//! Where the tasks come from is the concern of the caller (see `BriefingSource` in the
//! application): this module only needs [`TaskItem`]s.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::cycle::Participant;
use crate::draft::{Decision, Draft, ItemType, ProposedStatus};
use crate::error::ValidationIssue;
use crate::issues::OpenIssue;
use crate::time::is_iso_date;
use crate::topics::{Topic, TopicStatus};

/// Where a task was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOrigin {
    /// A GitHub issue of the repository.
    Issue,
    /// A task item of a meeting that is not in the repository yet: the local `work/draft.json`.
    Draft,
    /// A task item of a `meeting.json`.
    Meeting,
}

/// A task as a source reports it, before grouping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskItem {
    /// `#12` for an issue, `<meeting folder>/<item id>` for a meeting item,
    /// `draft:<meeting id>/<item id>` for an item of an unpublished draft.
    pub id: String,
    /// Other keys the same task is known by (the draft key of a meeting item, the keys of a
    /// meeting item an issue absorbed), so that a tick made under one of them is not lost.
    pub aliases: Vec<String>,
    pub text: String,
    pub origin: TaskOrigin,
    /// GitHub login of the assignee of an issue.
    pub github: Option<String>,
    /// Participant id of the assignee of a meeting item.
    pub participant: Option<String>,
    /// Spoken name of a named person not in `cycle.yaml`.
    pub assignee_name: Option<String>,
    /// `YYYY-MM-DD`; anything else is treated as no due date.
    pub due: Option<String>,
    /// The issue number: of an issue, or the one a meeting item points to.
    pub issue: Option<u64>,
    /// What a meeting item relates to (an issue or a topic id), as written.
    pub relates_to: Option<String>,
    pub url: Option<String>,
    /// The meeting folder of a meeting item.
    pub meeting: Option<String>,
}

impl TaskItem {
    pub fn from_issue(issue: &OpenIssue) -> Self {
        Self {
            id: issue.id(),
            aliases: Vec::new(),
            text: issue.title.clone(),
            origin: TaskOrigin::Issue,
            github: issue.assignee.clone(),
            participant: None,
            assignee_name: None,
            due: None,
            issue: Some(issue.number),
            relates_to: None,
            url: issue.url.clone(),
            meeting: None,
        }
    }
}

/// The issue number in a `relates_to` value: `#12` or `12`.
pub fn issue_number(reference: &str) -> Option<u64> {
    let digits = reference.trim().trim_start_matches('#');
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The key of a task item of an unpublished draft in the local ticks.
pub fn draft_key(meeting_id: &str, item_id: &str) -> String {
    format!("draft:{meeting_id}/{item_id}")
}

/// The key of a discussion topic in the local completions table (`task_completions`).
pub fn topic_key(topic_id: &str) -> String {
    format!("topic:{topic_id}")
}

/// Returns the ids of open `topics` that were covered in `draft` (the next meeting):
///
/// * a non-rejected status proposal targeting the topic with `status == Done`, or
/// * at least one non-`Topic` item (`Decision`, `Task`, `Note`, `Idea`, `Budget`) whose
///   `relates_to` points to the topic, provided no `Topic` item in `draft` re-raises it.
///
/// Topics opened by `draft` itself (`<meeting_id>-...`) are never closed by that same draft.
/// When nothing matches (or the model omitted links), returns an empty list (deterministic
/// fallback = unchanged).
pub fn covered_topic_ids(topics: &[Topic], draft: &Draft) -> Vec<String> {
    let own_prefix = format!("{}-", draft.meeting_id);
    let mut covered = Vec::new();
    for topic in topics.iter().filter(|t| t.status == TopicStatus::Open) {
        if topic.id.starts_with(&own_prefix) {
            continue;
        }
        let proposed_done = draft.status_proposals.iter().any(|p| {
            p.status == ProposedStatus::Done
                && p.decision != Decision::Rejected
                && p.target.trim().eq_ignore_ascii_case(&topic.id)
        });
        let reraise = draft.items.iter().any(|i| {
            i.item_type == ItemType::Topic
                && i.relates_to
                    .as_deref()
                    .is_some_and(|r| r.trim().eq_ignore_ascii_case(&topic.id))
        });
        let discussed = !reraise
            && draft.items.iter().any(|i| {
                i.item_type != ItemType::Topic
                    && i.relates_to
                        .as_deref()
                        .is_some_and(|r| r.trim().eq_ignore_ascii_case(&topic.id))
            });
        if (proposed_done || discussed) && !covered.iter().any(|id| id == &topic.id) {
            covered.push(topic.id.clone());
        }
    }
    covered
}

fn normalize_text(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Reads the task items of every `<folder>/meeting.json` under `dir` (typically
/// `meetings/<ID>`), newest meeting first. A file that cannot be read or does not validate is
/// skipped and described in the second value; it never stops the briefing.
pub fn meeting_tasks(dir: &Path) -> (Vec<TaskItem>, Vec<String>) {
    let mut warnings = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return (Vec::new(), warnings);
    };
    let mut drafts: Vec<(String, Draft)> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut folders: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    folders.sort();
    for folder in folders {
        let file = folder.join("meeting.json");
        if !file.is_file() {
            continue;
        }
        let name = folder
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let parsed = fs::read_to_string(&file)
            .map_err(|e| format!("cannot read: {e}"))
            .and_then(|text| {
                Draft::from_json_str(&text).map_err(|issues| {
                    let first: Vec<String> = issues
                        .iter()
                        .take(3)
                        .map(ValidationIssue::to_string)
                        .collect();
                    format!("invalid: {}", first.join("; "))
                })
            });
        match parsed {
            Ok(draft) => {
                if seen_ids.insert(draft.meeting_id.clone()) {
                    drafts.push((name, draft));
                }
            }
            Err(message) => warnings.push(format!("skipped {name}/meeting.json: {message}")),
        }
    }
    drafts.sort_by(|a, b| b.1.date.cmp(&a.1.date).then_with(|| b.0.cmp(&a.0)));
    let mut tasks = Vec::new();
    for (folder, draft) in drafts {
        for item in draft.items.iter().filter(|i| i.item_type == ItemType::Task) {
            tasks.push(TaskItem {
                id: format!("{folder}/{}", item.id),
                aliases: vec![draft_key(&draft.meeting_id, &item.id)],
                text: item.text.clone(),
                origin: TaskOrigin::Meeting,
                github: None,
                participant: item.assignee.clone(),
                assignee_name: item.assignee_name.clone(),
                due: item.due.clone().filter(|d| is_iso_date(d)),
                issue: item.relates_to.as_deref().and_then(issue_number),
                relates_to: item.relates_to.clone(),
                url: None,
                meeting: Some(folder.clone()),
            });
        }
    }
    (tasks, warnings)
}

/// What makes two task items the same task: the normalised text and the owner.
pub fn same_task_key(task: &TaskItem) -> (String, String) {
    let owner = task
        .participant
        .clone()
        .filter(|p| !p.is_empty())
        .or_else(|| {
            task.assignee_name
                .as_deref()
                .map(normalize_text)
                .filter(|n| !n.is_empty())
        })
        .unwrap_or_default();
    (normalize_text(&task.text), owner)
}

/// The meeting id read from a `meeting.json`, by file, kept until the file changes (its
/// modification time and size), so a screen with hundreds of meetings does not parse them all
/// on every refresh.
type IdCache = HashMap<PathBuf, (SystemTime, u64, Option<String>)>;

fn id_cache() -> &'static Mutex<IdCache> {
    static CACHE: OnceLock<Mutex<IdCache>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn meeting_id_of(file: &Path) -> Option<String> {
    let meta = fs::metadata(file).ok()?;
    let stamp = (meta.modified().ok(), meta.len());
    if let (Some(modified), Ok(cache)) = (stamp.0, id_cache().lock()) {
        if let Some((at, len, id)) = cache.get(file) {
            if *at == modified && *len == stamp.1 {
                return id.clone();
            }
        }
    }
    let id = fs::read_to_string(file)
        .ok()
        .and_then(|text| Draft::from_json_str(&text).ok())
        .map(|d| d.meeting_id);
    if let (Some(modified), Ok(mut cache)) = (stamp.0, id_cache().lock()) {
        cache.insert(file.to_path_buf(), (modified, stamp.1, id.clone()));
    }
    id
}

/// The meeting ids of every `<folder>/meeting.json` under `dir` that reads and validates.
pub fn meeting_ids_in(dir: &Path) -> HashSet<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .filter_map(|e| meeting_id_of(&e.path().join("meeting.json")))
        .collect()
}

/// The drafts whose meeting is not in the repository, one per meeting id, newest first.
fn unpublished<'a>(local: &'a [Draft], repo_ids: &HashSet<String>) -> Vec<&'a Draft> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut drafts: Vec<&Draft> = local
        .iter()
        .filter(|d| !repo_ids.contains(&d.meeting_id) && seen.insert(d.meeting_id.as_str()))
        .collect();
    drafts.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| b.meeting_id.cmp(&a.meeting_id))
    });
    drafts
}

/// The task items of local drafts whose meeting is not in the repository (`repo_ids`), newest
/// meeting first. The id is `draft:<meeting id>/<item id>`; the repository always wins, so a
/// meeting that was published is read from its `meeting.json` and no longer from here.
pub fn draft_tasks(local: &[Draft], repo_ids: &HashSet<String>) -> Vec<TaskItem> {
    let mut tasks = Vec::new();
    for draft in unpublished(local, repo_ids) {
        for item in draft.items.iter().filter(|i| i.item_type == ItemType::Task) {
            tasks.push(TaskItem {
                id: draft_key(&draft.meeting_id, &item.id),
                aliases: Vec::new(),
                text: item.text.clone(),
                origin: TaskOrigin::Draft,
                github: None,
                participant: item.assignee.clone(),
                assignee_name: item.assignee_name.clone(),
                due: item.due.clone().filter(|d| is_iso_date(d)),
                issue: item.relates_to.as_deref().and_then(issue_number),
                relates_to: item.relates_to.clone(),
                url: None,
                meeting: Some(draft.date.clone()),
            });
        }
    }
    tasks
}

/// The topics that local drafts add and `topics.yaml` does not have yet (open and closed:
/// an approved proposal closes one). A topic item without `relates_to` whose text is not in
/// `repo_topics` becomes `<meeting id>-<item id>`, the id publishing gives it, so nothing shows
/// twice after the meeting is published. Drafts of `repo_ids` are left out.
pub fn draft_topics(
    local: &[Draft],
    repo_ids: &HashSet<String>,
    repo_topics: &[Topic],
) -> Vec<Topic> {
    let mut known: HashSet<String> = repo_topics
        .iter()
        .map(|t| normalize_text(&t.text))
        .collect();
    let drafts = unpublished(local, repo_ids);
    let mut topics: Vec<Topic> = Vec::new();
    for draft in &drafts {
        for item in draft
            .items
            .iter()
            .filter(|i| i.item_type == ItemType::Topic && i.relates_to.is_none())
        {
            if !known.insert(normalize_text(&item.text)) {
                continue;
            }
            topics.push(Topic {
                id: format!("{}-{}", draft.meeting_id, item.id),
                text: item.text.clone(),
                status: TopicStatus::Open,
                opened_in: draft.date.clone(),
                closed_in: None,
            });
        }
    }
    for draft in &drafts {
        for p in draft
            .status_proposals
            .iter()
            // An automatic approval closes nothing before the user publishes it.
            .filter(|p| {
                p.decision == Decision::Approved
                    && !p.auto_approved
                    && p.status == ProposedStatus::Done
            })
        {
            if let Some(t) = topics
                .iter_mut()
                .find(|t| t.id == p.target && t.status == TopicStatus::Open)
            {
                t.status = TopicStatus::Closed;
                t.closed_in = Some(draft.date.clone());
            }
        }
    }
    topics
}

/// The open and the done tasks after [`merge_tasks`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergedTasks {
    pub open: Vec<TaskItem>,
    pub done: Vec<TaskItem>,
}

/// Puts open issues and the task items of earlier meetings (newest first) together.
///
/// * An open issue is a task. A meeting task that points to it is the same task: it is not
///   listed again, and it lends its due date and assignee to the issue when the issue has
///   none (a cached issue carries no due date).
/// * A meeting task that points to an issue that is not among the open ones is done, but only
///   when `issues_known` says the list of open issues was really read (an empty list that was
///   never fetched would otherwise close everything). Without it the task stays open.
/// * A meeting task that relates to a closed topic is done.
/// * A task that a later meeting repeated (same text, same assignee) is listed once, from the
///   newest meeting.
pub fn merge_tasks(
    issues: &[OpenIssue],
    issues_known: bool,
    meeting: Vec<TaskItem>,
    topics: &[Topic],
) -> MergedTasks {
    merge_tasks_inner(issues, issues_known, None, meeting, topics)
}

/// Like [`merge_tasks`], but uses the explicit set of `closed_issues` when deciding whether
/// a meeting task pointing to an issue not in `issues` is done. An issue that is neither in
/// `issues` nor in `closed_issues` (e.g. a newly created or uncached issue) stays open.
pub fn merge_tasks_with_closed(
    issues: &[OpenIssue],
    closed_issues: Option<&HashSet<u64>>,
    meeting: Vec<TaskItem>,
    topics: &[Topic],
) -> MergedTasks {
    merge_tasks_inner(
        issues,
        closed_issues.is_some(),
        closed_issues,
        meeting,
        topics,
    )
}

fn merge_tasks_inner(
    issues: &[OpenIssue],
    issues_known: bool,
    closed_issues: Option<&HashSet<u64>>,
    meeting: Vec<TaskItem>,
    topics: &[Topic],
) -> MergedTasks {
    let mut open: Vec<TaskItem> = issues.iter().map(TaskItem::from_issue).collect();
    let by_number: BTreeMap<u64, usize> = issues
        .iter()
        .enumerate()
        .map(|(i, issue)| (issue.number, i))
        .collect();
    let closed_topics: HashSet<&str> = topics
        .iter()
        .filter(|t| t.status == TopicStatus::Closed)
        .map(|t| t.id.as_str())
        .collect();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut done = Vec::new();
    for mut task in meeting {
        if !seen.insert(same_task_key(&task)) {
            continue;
        }
        if task
            .relates_to
            .as_deref()
            .is_some_and(|r| closed_topics.contains(r.trim()))
        {
            if let Some(n) = task.issue {
                let issue_key = format!("#{n}");
                if task.id != issue_key && !task.aliases.contains(&issue_key) {
                    task.aliases.push(issue_key);
                }
            }
            done.push(task);
            continue;
        }
        match task.issue {
            Some(n) => match by_number.get(&n) {
                Some(&at) => {
                    let issue = &mut open[at];
                    issue.aliases.push(task.id.clone());
                    issue.aliases.extend(task.aliases.iter().cloned());
                    if issue.due.is_none() {
                        issue.due = task.due;
                    }
                    if issue.github.is_none() && issue.participant.is_none() {
                        issue.participant = task.participant;
                        if issue.participant.is_none() {
                            issue.assignee_name = task.assignee_name;
                        }
                    }
                    if issue.meeting.is_none() {
                        issue.meeting = task.meeting;
                    }
                }
                None if closed_issues.map_or(issues_known, |c| c.contains(&n)) => {
                    // Keep the `#N` key in aliases so local ticks written under `#N` still match
                    // after the issue closes and the task is represented by its meeting item.
                    let issue_key = format!("#{n}");
                    if task.id != issue_key && !task.aliases.contains(&issue_key) {
                        task.aliases.push(issue_key);
                    }
                    done.push(task);
                }
                None => open.push(task),
            },
            None => open.push(task),
        }
    }
    MergedTasks { open, done }
}

/// How a group of tasks is headed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// A participant of the cycle.
    Participant,
    /// Somebody who is not a participant: a GitHub login that matches nobody, or the id of a
    /// participant who is no longer in `cycle.yaml`.
    Other,
    /// Tasks nobody owns.
    Unassigned,
}

/// A task ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEntry {
    pub id: String,
    /// The other keys of the task (see [`TaskItem::aliases`]).
    pub aliases: Vec<String>,
    pub text: String,
    pub due: Option<String>,
    /// The due date is before the day the briefing was made for.
    pub overdue: bool,
    pub origin: TaskOrigin,
    pub issue: Option<u64>,
    pub url: Option<String>,
    pub meeting: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskGroup {
    pub kind: GroupKind,
    /// The participant id of a [`GroupKind::Participant`] group.
    pub participant_id: Option<String>,
    /// The participant's name, `@login` or the unknown id, or `Unassigned`.
    pub name: String,
    pub github: Option<String>,
    /// Sorted by due date, tasks without one last.
    pub tasks: Vec<TaskEntry>,
}

impl TaskGroup {
    pub fn overdue_count(&self) -> usize {
        self.tasks.iter().filter(|t| t.overdue).count()
    }
}

/// Where a task belongs: a participant of the cycle, somebody else or nobody.
enum Owner {
    Person(usize),
    Other(String),
    Nobody,
}

fn owner_of(task: &TaskItem, people: &[Participant]) -> Owner {
    // The GitHub login is what the team sees on the issue, so it comes first.
    if let Some(login) = task.github.as_deref().filter(|l| !l.is_empty()) {
        if let Some(at) = people.iter().position(|p| {
            p.github
                .as_deref()
                .is_some_and(|g| g.eq_ignore_ascii_case(login))
        }) {
            return Owner::Person(at);
        }
    }
    if let Some(id) = task.participant.as_deref().filter(|i| !i.is_empty()) {
        if let Some(at) = people.iter().position(|p| p.id == id) {
            return Owner::Person(at);
        }
    }
    match (
        task.github.as_deref(),
        task.participant.as_deref(),
        task.assignee_name.as_deref(),
    ) {
        (Some(login), _, _) if !login.is_empty() => Owner::Other(format!("@{login}")),
        (_, Some(id), _) if !id.is_empty() => Owner::Other(id.to_string()),
        (_, _, Some(name)) if !name.is_empty() => Owner::Other(name.to_string()),
        _ => Owner::Nobody,
    }
}

fn by_due(a: &TaskEntry, b: &TaskEntry) -> std::cmp::Ordering {
    // `YYYY-MM-DD` sorts as a date; no due date goes last.
    let due = match (&a.due, &b.due) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    };
    due.then_with(|| a.text.to_lowercase().cmp(&b.text.to_lowercase()))
        .then_with(|| a.id.cmp(&b.id))
}

/// Groups open tasks by person.
///
/// The groups come in this order: the cycle's participants in the order of `cycle.yaml`, other
/// people by name, then the unassigned tasks; a group without tasks is left out. `today` is
/// `YYYY-MM-DD`; a task whose due date is before it is overdue (a task due today is not). A
/// `today` that is not a date marks nothing overdue.
pub fn group_tasks(tasks: &[TaskItem], people: &[Participant], today: &str) -> Vec<TaskGroup> {
    let today_ok = is_iso_date(today);
    let entry = |t: &TaskItem| {
        let due = t.due.clone().filter(|d| is_iso_date(d));
        TaskEntry {
            id: t.id.clone(),
            aliases: t.aliases.clone(),
            text: t.text.clone(),
            overdue: today_ok && due.as_deref().is_some_and(|d| d < today),
            due,
            origin: t.origin,
            issue: t.issue,
            url: t.url.clone(),
            meeting: t.meeting.clone(),
        }
    };
    let mut of_person: Vec<Vec<TaskEntry>> = vec![Vec::new(); people.len()];
    let mut others: BTreeMap<String, Vec<TaskEntry>> = BTreeMap::new();
    let mut nobody: Vec<TaskEntry> = Vec::new();
    for task in tasks {
        match owner_of(task, people) {
            Owner::Person(at) => of_person[at].push(entry(task)),
            Owner::Other(name) => others.entry(name).or_default().push(entry(task)),
            Owner::Nobody => nobody.push(entry(task)),
        }
    }
    let mut groups = Vec::new();
    for (person, mut list) in people.iter().zip(of_person) {
        if list.is_empty() {
            continue;
        }
        list.sort_by(by_due);
        groups.push(TaskGroup {
            kind: GroupKind::Participant,
            participant_id: Some(person.id.clone()),
            name: person.name.clone(),
            github: person.github.clone(),
            tasks: list,
        });
    }
    for (name, mut list) in others {
        list.sort_by(by_due);
        groups.push(TaskGroup {
            kind: GroupKind::Other,
            participant_id: None,
            github: name.strip_prefix('@').map(String::from),
            name,
            tasks: list,
        });
    }
    if !nobody.is_empty() {
        nobody.sort_by(by_due);
        groups.push(TaskGroup {
            kind: GroupKind::Unassigned,
            participant_id: None,
            name: "Unassigned".to_string(),
            github: None,
            tasks: nobody,
        });
    }
    groups
}

/// The open topics, in the order of the file.
pub fn open_topics(topics: &[Topic]) -> Vec<Topic> {
    topics
        .iter()
        .filter(|t| t.status == TopicStatus::Open)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draft::fixtures::{draft, item};
    use crate::draft::Item;

    fn person(id: &str, name: &str, github: Option<&str>) -> Participant {
        Participant {
            id: id.into(),
            name: name.into(),
            github: github.map(String::from),
            discord: None,
        }
    }

    fn people() -> Vec<Participant> {
        vec![
            person("alex", "Alex Example", Some("alex-example")),
            person("sam", "Sam Sample", Some("Sam-Sample")),
            person("kasia", "Kasia Demo", None),
        ]
    }

    fn issue(n: u64, title: &str, assignee: Option<&str>) -> OpenIssue {
        OpenIssue {
            number: n,
            title: title.into(),
            assignee: assignee.map(String::from),
            url: Some(format!("https://example.invalid/issues/{n}")),
        }
    }

    fn task(id: &str, text: &str, who: Option<&str>, due: Option<&str>) -> TaskItem {
        TaskItem {
            id: id.into(),
            aliases: Vec::new(),
            text: text.into(),
            origin: TaskOrigin::Meeting,
            github: None,
            participant: who.map(String::from),
            assignee_name: None,
            due: due.map(String::from),
            issue: None,
            relates_to: None,
            url: None,
            meeting: Some("2026-11-13".into()),
        }
    }

    fn topic(id: &str, text: &str, status: TopicStatus) -> Topic {
        Topic {
            id: id.into(),
            text: text.into(),
            status,
            opened_in: "2026-11-06".into(),
            closed_in: (status == TopicStatus::Closed).then(|| "2026-11-13".to_string()),
        }
    }

    #[test]
    fn covered_topics_follow_links_and_status_proposals() {
        let topics = vec![
            topic("t-1", "Wheels", TopicStatus::Open),
            topic("t-2", "Antenna", TopicStatus::Open),
            topic("t-3", "Battery", TopicStatus::Open),
            topic("t-4", "Untouched", TopicStatus::Open),
            topic("t-5", "Old", TopicStatus::Closed),
            topic("m9-t1", "Own topic", TopicStatus::Open),
        ];
        let mut discussed = item("i1", ItemType::Decision, "Use 20 cm wheels");
        discussed.relates_to = Some("t-1".into());
        let mut reraised = item("i2", ItemType::Topic, "Antenna still unclear");
        reraised.relates_to = Some("t-2".into());
        let mut reraised_note = item("i3", ItemType::Note, "Antenna was mentioned");
        reraised_note.relates_to = Some("t-2".into());
        let mut own = item("i4", ItemType::Note, "about own topic");
        own.relates_to = Some("m9-t1".into());
        let mut d = draft(vec![discussed, reraised, reraised_note, own]);
        d.meeting_id = "m9".into();
        d.status_proposals.push(crate::draft::StatusProposal {
            id: "s1".into(),
            target: "T-3".into(),
            status: ProposedStatus::Done,
            reason: "agreed".into(),
            comment: None,
            source: None,
            decision: Decision::Proposed,
            confidence: None,
            auto_approved: false,
            edited: false,
        });
        assert_eq!(covered_topic_ids(&topics, &d), ["t-1", "t-3"]);

        // A rejected proposal and no links: unchanged.
        d.status_proposals[0].decision = Decision::Rejected;
        d.items.clear();
        assert!(covered_topic_ids(&topics, &d).is_empty());
    }

    fn ids(group: &TaskGroup) -> Vec<&str> {
        group.tasks.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn the_same_task_for_different_outside_assignees_is_kept_twice() {
        let mut a = task("m1/1", "Send the invoice", None, None);
        a.assignee_name = Some("Marta Outside".into());
        let mut b = task("m1/2", "Send the invoice", None, None);
        b.assignee_name = Some("Piotr Outside".into());
        let mut again = task("m0/1", "send  the invoice", None, None);
        again.assignee_name = Some("marta outside".into());
        let merged = merge_tasks(&[], true, vec![a, b, again], &[]);
        assert_eq!(merged.open.len(), 2);
    }

    #[test]
    fn a_meeting_task_lends_its_outside_assignee_to_an_unassigned_issue() {
        let mut t = task("m1/1", "Wiring", None, None);
        t.assignee_name = Some("Marta Outside".into());
        t.issue = Some(5);
        let merged = merge_tasks(&[issue(5, "Wiring", None)], true, vec![t], &[]);
        assert_eq!(merged.open.len(), 1);
        assert_eq!(
            merged.open[0].assignee_name.as_deref(),
            Some("Marta Outside")
        );
    }

    #[test]
    fn tasks_are_grouped_by_person_in_the_order_of_the_cycle() {
        let tasks = vec![
            task("a", "Order parts", Some("sam"), None),
            task("b", "Design the mount", Some("alex"), None),
            task("c", "Write the report", Some("sam"), None),
        ];
        let groups = group_tasks(&tasks, &people(), "2026-11-13");
        let names: Vec<&str> = groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Alex Example", "Sam Sample"]);
        assert!(groups.iter().all(|g| g.kind == GroupKind::Participant));
        assert_eq!(groups[1].participant_id.as_deref(), Some("sam"));
        assert_eq!(ids(&groups[1]), ["a", "c"]);
    }

    #[test]
    fn a_github_login_maps_to_the_participant_ignoring_case() {
        let mut from_issue = task("#7", "Wiring", None, None);
        from_issue.github = Some("SAM-sample".into());
        let mut other_case = task("#8", "Battery", None, None);
        other_case.github = Some("ALEX-EXAMPLE".into());
        let groups = group_tasks(&[from_issue, other_case], &people(), "2026-11-13");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "Alex Example");
        assert_eq!(groups[1].name, "Sam Sample");
        assert_eq!(groups[1].github.as_deref(), Some("Sam-Sample"));
    }

    #[test]
    fn an_unknown_login_gets_a_group_of_its_own() {
        let mut stranger = task("#9", "Review the wiring", None, None);
        stranger.github = Some("octo-guest".into());
        let gone = task("m/1", "Old task", Some("peter"), None);
        let mut also = task("#10", "Another", None, None);
        also.github = Some("octo-guest".into());
        let groups = group_tasks(
            &[stranger, gone, also, task("x", "Mine", Some("kasia"), None)],
            &people(),
            "2026-11-13",
        );
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].name, "Kasia Demo");
        let others: Vec<(&str, GroupKind)> = groups[1..]
            .iter()
            .map(|g| (g.name.as_str(), g.kind))
            .collect();
        // Other people are listed by name; a participant id that left the cycle counts too.
        assert_eq!(
            others,
            [
                ("@octo-guest", GroupKind::Other),
                ("peter", GroupKind::Other)
            ]
        );
        assert_eq!(groups[1].github.as_deref(), Some("octo-guest"));
        assert_eq!(ids(&groups[1]), ["#10", "#9"]);
        assert_eq!(groups[2].github, None);
    }

    #[test]
    fn a_login_that_matches_nobody_falls_back_to_the_participant_id() {
        let mut t = task("m/1", "Both", Some("alex"), None);
        t.github = Some("renamed-account".into());
        let groups = group_tasks(&[t], &people(), "2026-11-13");
        assert_eq!(groups[0].name, "Alex Example");
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn unassigned_tasks_come_last() {
        let tasks = vec![
            task("n", "Nobody's task", None, Some("2026-11-01")),
            task("a", "Alex's task", Some("alex"), None),
        ];
        let groups = group_tasks(&tasks, &people(), "2026-11-13");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].kind, GroupKind::Unassigned);
        assert_eq!(groups[1].name, "Unassigned");
        assert!(groups[1].participant_id.is_none());
        // An empty login or id is no owner either.
        let mut blank = task("b", "Blank", Some(""), None);
        blank.github = Some(String::new());
        let groups = group_tasks(&[blank], &people(), "2026-11-13");
        assert_eq!(groups[0].kind, GroupKind::Unassigned);
    }

    #[test]
    fn tasks_are_sorted_by_due_date_and_marked_overdue_by_the_date_passed_in() {
        let tasks = vec![
            task("none", "No date", Some("alex"), None),
            task("late", "Later", Some("alex"), Some("2026-12-01")),
            task("today", "Today", Some("alex"), Some("2026-11-13")),
            task("old", "Long ago", Some("alex"), Some("2026-10-30")),
            task("bad", "Not a date", Some("alex"), Some("next week")),
        ];
        let groups = group_tasks(&tasks, &people(), "2026-11-13");
        // Without a (valid) date the order falls back to the text: "No date", "Not a date".
        assert_eq!(ids(&groups[0]), ["old", "today", "late", "none", "bad"]);
        let overdue: Vec<&str> = groups[0]
            .tasks
            .iter()
            .filter(|t| t.overdue)
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(overdue, ["old"], "due today is not overdue");
        assert_eq!(groups[0].overdue_count(), 1);
        assert_eq!(groups[0].tasks[4].due, None, "an invalid date is no date");

        // The same tasks a week later: three are overdue. The date comes from the caller.
        let later = group_tasks(&tasks, &people(), "2026-11-20");
        assert_eq!(later[0].overdue_count(), 2);
        // A bad date marks nothing.
        let none = group_tasks(&tasks, &people(), "soon");
        assert_eq!(none[0].overdue_count(), 0);
    }

    #[test]
    fn ties_in_the_due_date_are_broken_by_text() {
        let tasks = vec![
            task("2", "b task", Some("alex"), Some("2026-11-20")),
            task("1", "A task", Some("alex"), Some("2026-11-20")),
        ];
        let groups = group_tasks(&tasks, &people(), "2026-11-13");
        assert_eq!(ids(&groups[0]), ["1", "2"]);
    }

    fn pointing(id: &str, text: &str, issue: u64, due: Option<&str>) -> TaskItem {
        let mut t = task(id, text, Some("alex"), due);
        t.issue = Some(issue);
        t.relates_to = Some(format!("#{issue}"));
        t
    }

    #[test]
    fn a_meeting_task_that_points_to_an_issue_is_shown_once() {
        let issues = [issue(12, "Order the battery", Some("sam-sample"))];
        let merged = merge_tasks(
            &issues,
            true,
            vec![pointing(
                "m/1",
                "Order the battery today",
                12,
                Some("2026-11-20"),
            )],
            &[],
        );
        assert_eq!(merged.open.len(), 1, "{:?}", merged.open);
        let shown = &merged.open[0];
        assert_eq!(shown.id, "#12");
        assert_eq!(shown.text, "Order the battery", "the issue is the source");
        assert_eq!(
            shown.due.as_deref(),
            Some("2026-11-20"),
            "the due date comes along"
        );
        assert_eq!(shown.github.as_deref(), Some("sam-sample"));
        assert_eq!(
            shown.participant, None,
            "an assigned issue keeps its assignee"
        );
        assert!(merged.done.is_empty());

        // An issue without an assignee takes the meeting's.
        let merged = merge_tasks(
            &[issue(12, "Order the battery", None)],
            true,
            vec![pointing("m/1", "x", 12, None)],
            &[],
        );
        assert_eq!(merged.open[0].participant.as_deref(), Some("alex"));
        let groups = group_tasks(&merged.open, &people(), "2026-11-13");
        assert_eq!(groups[0].name, "Alex Example");
        assert_eq!(groups.iter().map(|g| g.tasks.len()).sum::<usize>(), 1);
    }

    #[test]
    fn the_pointer_may_be_written_with_or_without_the_hash() {
        assert_eq!(issue_number("#12"), Some(12));
        assert_eq!(issue_number(" 12 "), Some(12));
        assert_eq!(issue_number("t-1"), None);
        assert_eq!(issue_number("#"), None);
        assert_eq!(issue_number("12a"), None);
        assert_eq!(issue_number(""), None);
    }

    #[test]
    fn a_task_whose_issue_is_closed_is_done_but_only_when_the_issues_were_read() {
        let linked = pointing("m/1", "Order the battery", 12, None);
        let read = merge_tasks(&[issue(3, "Other", None)], true, vec![linked.clone()], &[]);
        assert_eq!(read.open.len(), 1);
        assert_eq!(read.open[0].id, "#3");
        assert_eq!(read.done.len(), 1);
        assert_eq!(read.done[0].id, "m/1");

        // Never fetched: an empty list says nothing, the task stays open.
        let unknown = merge_tasks(&[], false, vec![linked], &[]);
        assert_eq!(unknown.open.len(), 1);
        assert!(unknown.done.is_empty());
    }

    #[test]
    fn a_task_of_a_closed_topic_is_done_and_one_of_an_open_topic_is_not() {
        let mut closed = task("m/1", "Order the battery", Some("alex"), None);
        closed.relates_to = Some("t-2".into());
        let mut open = task("m/2", "Pick the wheels", Some("alex"), None);
        open.relates_to = Some("t-1".into());
        let topics = [
            topic("t-1", "Wheel size", TopicStatus::Open),
            topic("t-2", "Battery", TopicStatus::Closed),
        ];
        let merged = merge_tasks(&[], true, vec![closed, open], &topics);
        assert_eq!(merged.done.len(), 1);
        assert_eq!(merged.done[0].id, "m/1");
        assert_eq!(merged.open.len(), 1);
        assert_eq!(merged.open[0].id, "m/2");
    }

    #[test]
    fn a_task_repeated_in_a_later_meeting_is_shown_once_from_the_newest() {
        let newest = task(
            "2026-11-13/a",
            "  Design the  mount ",
            Some("alex"),
            Some("2026-11-27"),
        );
        let older = task(
            "2026-11-06/a",
            "design the mount",
            Some("alex"),
            Some("2026-11-13"),
        );
        let other_person = task("2026-11-06/b", "Design the mount", Some("sam"), None);
        let merged = merge_tasks(&[], true, vec![newest, older, other_person], &[]);
        let kept: Vec<&str> = merged.open.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(kept, ["2026-11-13/a", "2026-11-06/b"]);
    }

    #[test]
    fn only_open_topics_are_kept_in_the_order_of_the_file() {
        let topics = [
            topic("t-1", "Wheel size", TopicStatus::Open),
            topic("t-2", "Battery", TopicStatus::Closed),
            topic("t-3", "Antenna", TopicStatus::Open),
        ];
        let open = open_topics(&topics);
        let ids: Vec<&str> = open.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["t-1", "t-3"]);
        assert!(open_topics(&[topic("t", "x", TopicStatus::Closed)]).is_empty());
    }

    fn write_meeting(root: &Path, folder: &str, meeting_id: &str, date: &str, items: Vec<Item>) {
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

    #[test]
    fn meeting_files_give_their_tasks_newest_first_and_skip_broken_ones() {
        let dir = test_tmp::TestDir::new("briefing");
        let root = dir.path();
        let mut a = item("i1", ItemType::Task, "Design the mount");
        a.assignee = Some("alex".into());
        a.due = Some("2026-11-20".into());
        let note = item("i2", ItemType::Note, "Wheels are 20 cm");
        let mut linked = item("i3", ItemType::Task, "Order the battery");
        linked.relates_to = Some("#12".into());
        linked.due = Some("2026-13-45".into());
        write_meeting(root, "2026-11-06", "m-old", "2026-11-06", vec![linked]);
        write_meeting(root, "2026-11-13", "m-new", "2026-11-13", vec![a, note]);
        // The second meeting of a day sorts after the first.
        let second = item("i9", ItemType::Task, "Second meeting task");
        write_meeting(root, "2026-11-13-2", "m-new-2", "2026-11-13", vec![second]);
        fs::create_dir_all(root.join("2026-11-20")).unwrap();
        fs::write(root.join("2026-11-20").join("meeting.json"), "{ nope").unwrap();
        fs::create_dir_all(root.join("no-file")).unwrap();

        let (tasks, warnings) = meeting_tasks(root);
        let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["2026-11-13-2/i9", "2026-11-13/i1", "2026-11-06/i3"]);
        assert_eq!(tasks[1].participant.as_deref(), Some("alex"));
        assert_eq!(tasks[1].due.as_deref(), Some("2026-11-20"));
        assert_eq!(tasks[2].issue, Some(12));
        assert_eq!(
            tasks[2].due, None,
            "a due date that is not a date is dropped"
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("skipped 2026-11-20/meeting.json"));

        // A folder that does not exist is no tasks and no warning.
        let (none, w) = meeting_tasks(&root.join("absent"));
        assert!(none.is_empty() && w.is_empty());
    }

    fn local_draft(meeting_id: &str, date: &str, items: Vec<Item>) -> Draft {
        let mut d = draft(items);
        d.meeting_id = meeting_id.into();
        d.date = date.into();
        d
    }

    #[test]
    fn draft_tasks_have_draft_ids_skip_the_repository_and_drop_bad_due_dates() {
        let mut a = item("i1", ItemType::Task, "Design the mount");
        a.assignee = Some("alex".into());
        a.due = Some("2026-11-20".into());
        let mut b = item("i2", ItemType::Task, "Order the battery");
        b.due = Some("soon".into());
        let note = item("i3", ItemType::Note, "Wheels are 20 cm");
        let published = item("i1", ItemType::Task, "Already published");
        let local = vec![
            local_draft("m-old", "2026-11-06", vec![b]),
            local_draft("m-new", "2026-11-13", vec![a, note]),
            local_draft("m-pub", "2026-11-14", vec![published]),
        ];
        let repo_ids = HashSet::from(["m-pub".to_string()]);
        let tasks = draft_tasks(&local, &repo_ids);
        let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["draft:m-new/i1", "draft:m-old/i2"]);
        assert!(tasks.iter().all(|t| t.origin == TaskOrigin::Draft));
        assert_eq!(tasks[0].meeting.as_deref(), Some("2026-11-13"));
        assert_eq!(tasks[0].due.as_deref(), Some("2026-11-20"));
        assert_eq!(tasks[1].due, None);
    }

    #[test]
    fn draft_topics_use_the_publisher_id_dedupe_by_text_and_close_on_approval() {
        let mut closing = local_draft(
            "m-2",
            "2026-11-13",
            vec![item("i1", ItemType::Topic, "Battery supplier")],
        );
        let mut p = crate::draft::fixtures::proposal("s1", "m-1-i2", ProposedStatus::Done);
        p.decision = Decision::Approved;
        let mut unapproved = crate::draft::fixtures::proposal("s2", "m-1-i3", ProposedStatus::Done);
        unapproved.decision = Decision::Proposed;
        closing.status_proposals = vec![p, unapproved];
        let mut related = item("i4", ItemType::Topic, "Relates to something");
        related.relates_to = Some("t-1".into());
        let first = local_draft(
            "m-1",
            "2026-11-06",
            vec![
                item("i1", ItemType::Topic, "Wheel size"),
                item("i2", ItemType::Topic, "Antenna"),
                item("i3", ItemType::Topic, "Gearbox"),
                related,
            ],
        );
        let published = local_draft(
            "m-pub",
            "2026-11-14",
            vec![item("i1", ItemType::Topic, "Published topic")],
        );
        let repo_topics = [topic("t-9", "  wheel   SIZE ", TopicStatus::Closed)];
        let repo_ids = HashSet::from(["m-pub".to_string()]);
        let topics = draft_topics(&[first, closing, published], &repo_ids, &repo_topics);
        let got: Vec<(&str, TopicStatus)> =
            topics.iter().map(|t| (t.id.as_str(), t.status)).collect();
        assert_eq!(
            got,
            [
                ("m-2-i1", TopicStatus::Open),
                ("m-1-i2", TopicStatus::Closed),
                ("m-1-i3", TopicStatus::Open),
            ]
        );
        assert_eq!(topics[1].closed_in.as_deref(), Some("2026-11-13"));
        assert_eq!(topics[0].opened_in, "2026-11-13");
    }

    #[test]
    fn an_automatic_approval_does_not_close_a_draft_topic() {
        let first = local_draft(
            "m-1",
            "2026-11-06",
            vec![item("i1", ItemType::Topic, "Wheel size")],
        );
        let mut closing = local_draft("m-2", "2026-11-13", vec![]);
        let mut p = crate::draft::fixtures::proposal("s1", "m-1-i1", ProposedStatus::Done);
        p.decision = Decision::Approved;
        p.auto_approved = true;
        closing.status_proposals = vec![p];
        let topics = draft_topics(&[first, closing], &HashSet::new(), &[]);
        assert_eq!(topics[0].status, TopicStatus::Open);
    }

    #[test]
    fn an_issue_takes_the_keys_of_the_meeting_task_it_absorbs() {
        let mut t = pointing("2026-11-06/i1", "Order the battery", 12, None);
        t.aliases = vec!["draft:m-1/i1".into()];
        let merged = merge_tasks(&[issue(12, "Order the battery", None)], true, vec![t], &[]);
        assert_eq!(merged.open.len(), 1);
        assert_eq!(merged.open[0].id, "#12");
        assert_eq!(
            merged.open[0].aliases,
            ["2026-11-06/i1".to_string(), "draft:m-1/i1".to_string()]
        );
    }

    #[test]
    fn meeting_tasks_carry_their_draft_key_and_meeting_ids_are_listed() {
        let dir = test_tmp::TestDir::new("briefing-ids");
        let root = dir.path();
        write_meeting(
            root,
            "2026-11-06",
            "m-a",
            "2026-11-06",
            vec![item("i1", ItemType::Task, "Design the mount")],
        );
        fs::create_dir_all(root.join("broken")).unwrap();
        fs::write(root.join("broken").join("meeting.json"), "{ nope").unwrap();
        let (tasks, _) = meeting_tasks(root);
        assert_eq!(tasks[0].aliases, ["draft:m-a/i1".to_string()]);
        let ids = meeting_ids_in(root);
        assert_eq!(ids, HashSet::from(["m-a".to_string()]));
        assert!(meeting_ids_in(&root.join("absent")).is_empty());
    }

    #[test]
    fn merge_tasks_with_closed_keeps_uncached_issue_tasks_open() {
        let uncached = pointing("2026-12-10-2/i1", "New task referencing #1", 1, None);
        let closed_task = pointing("2026-11-06/i1", "Old closed task", 2, None);
        let closed_set = HashSet::from([2u64]);
        let merged =
            merge_tasks_with_closed(&[], Some(&closed_set), vec![uncached, closed_task], &[]);
        assert_eq!(merged.open.len(), 1);
        assert_eq!(merged.open[0].id, "2026-12-10-2/i1");
        assert_eq!(merged.done.len(), 1);
        assert_eq!(merged.done[0].id, "2026-11-06/i1");
        assert!(
            merged.done[0].aliases.contains(&"#2".to_string()),
            "closed meeting task must retain #N alias: {:?}",
            merged.done[0].aliases
        );
    }
}
