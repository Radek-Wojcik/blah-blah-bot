//! The briefing screen: open tasks by person and open topics of a cycle, before a meeting.
//!
//! Where the tasks come from is behind the [`BriefingSource`] trait. The default is
//! [`PublishingSource`] (module `publishing_source`): the open and the done issues as Stage 5
//! reads them back from GitHub (`publishing::tasks_of`, from the cache
//! `.git/bbb-issues-<ID>.json`), the task items of the `meeting.json` files of earlier meetings
//! and `topics.yaml`. [`CycleStoreSource`] is what it falls back to when the repository is not
//! linked to GitHub or its issues were never read: the cached open issues, the meeting tasks
//! and the topics, all read from the local clone. Nothing else depends on the source, because
//! the grouping, the overdue marks and the screen work on [`TaskFeed`] and [`TopicFeed`] only.
//!
//! The command `get_briefing(cycleId, refresh)` returns the whole screen as one value. With
//! `refresh`, a cloned repository is pulled first (the same `git pull --rebase` as before the
//! extraction, see ADR 0017: never a stash, nothing is pulled while cycle files have
//! uncommitted edits, a failure leaves the clone untouched) and the source may refresh its own
//! cache of issues (a failure keeps the cache and is reported as the state of its date). The UI
//! asks once without `refresh`, so that the last known state shows at once, and once with it.

mod publishing_source;
pub use publishing_source::PublishingSource;

use cycle_store::schema::is_identifier;
use cycle_store::time::{format_utc_date, now_unix_ms};
use cycle_store::{
    covered_topic_ids, draft_tasks, draft_topics, group_tasks, meeting_ids_in, meeting_tasks,
    merge_tasks, merge_tasks_with_closed, open_topics, same_task_key, topic_key, Draft, GroupKind,
    IssueCache, PullOutcome, TaskEntry, TaskGroup, TaskItem, TaskOrigin, Topic, TopicStatus,
};
use serde::Serialize;
use std::collections::HashSet;
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, State};

use crate::cycle_commands::EVENT_CYCLES;
use crate::cycles::{self, TopicDto};
use crate::ipc::{IpcError, IpcResult};
use crate::settings::{CycleRepoSetting, RepoKind};
use crate::state::AppState;

// ----- the source ------------------------------------------------------------------------

/// The tasks of a cycle as a source knows them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskFeed {
    /// Tasks still to do, with duplicates already merged (a meeting task that points to an
    /// issue appears once).
    pub open: Vec<TaskItem>,
    /// Tasks known to be done; the screen lists them apart.
    pub done: Vec<TaskItem>,
    /// `YYYY-MM-DD` of the oldest data the feed is made of; `None` for data that has no age,
    /// such as the working tree of a repository without a remote.
    pub as_of: Option<String>,
    /// The data is a local copy that may be behind the remote: the last update failed, or the
    /// issues come from a cache file.
    pub from_cache: bool,
    /// Problems with parts of the data, for example a `meeting.json` that was skipped.
    pub warnings: Vec<String>,
}

/// The open topics of a cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TopicFeed {
    pub open: Vec<Topic>,
    /// As for [`TaskFeed::as_of`].
    pub as_of: Option<String>,
}

/// What a source did when it was asked to bring its data up to date.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceRefresh {
    /// Why the update failed; the data stays what it was, with its date.
    pub error: Option<String>,
}

/// Where the briefing gets tasks and topics from. `tasks` and `topics` only read; they never
/// write and never pull (the command pulls the clone before it asks).
pub trait BriefingSource: Send + Sync {
    fn tasks(&self, cycle_id: &str) -> IpcResult<TaskFeed>;
    fn topics(&self, cycle_id: &str) -> IpcResult<TopicFeed>;

    /// Brings what the source keeps of its own (a cache of issues) up to date; called only
    /// when the briefing is asked to refresh. `None`: nothing to update for this cycle (the
    /// default). A failure is part of the answer, never an error.
    fn refresh(&self, _located: &cycles::Located, _cycle_id: &str) -> Option<SourceRefresh> {
        None
    }
}

/// The source of Stage 6: the cycle repository on this machine.
pub struct CycleStoreSource {
    repos: Box<dyn Fn() -> Vec<CycleRepoSetting> + Send + Sync>,
}

impl CycleStoreSource {
    pub fn new(repos: impl Fn() -> Vec<CycleRepoSetting> + Send + Sync + 'static) -> Self {
        Self {
            repos: Box::new(repos),
        }
    }

    fn locate(&self, cycle_id: &str) -> IpcResult<cycles::Located> {
        cycles::locate(&(self.repos)(), cycle_id)?.ok_or_else(|| {
            IpcError::new(
                "not_found",
                format!("the project {cycle_id} is not in any registered repository"),
            )
        })
    }
}

/// The older of two optional `YYYY-MM-DD` dates (`None` means no date and does not count).
fn oldest(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

impl BriefingSource for CycleStoreSource {
    fn tasks(&self, cycle_id: &str) -> IpcResult<TaskFeed> {
        let located = self.locate(cycle_id)?;
        let repo = &located.repo;
        let mut warnings = Vec::new();

        let meetings = match located
            .entry
            .cycle
            .as_ref()
            .and_then(|c| c.targets.github.as_ref())
        {
            Some(g) => repo.meetings_dir_at(&g.path, cycle_id)?,
            None => repo.meetings_dir(cycle_id)?,
        };
        let (mut meeting, skipped) = meeting_tasks(&meetings);
        warnings.extend(skipped);
        let topics = repo.load_topics(cycle_id).unwrap_or_else(|e| {
            warnings.push(format!("topics.yaml could not be read: {e}"));
            Vec::new()
        });
        let cache = IssueCache::load(&repo.issue_cache_path(cycle_id)?);
        // A cache that was never filled says nothing about which issues are closed.
        let issues_known = cache.fetched_unix_ms.is_some();
        let closed_set: HashSet<u64> = cache.closed.iter().copied().collect();
        // A cache without a read of closed issues (an old file) keeps the older rule: whatever is
        // not open is done, until the next refresh.
        let closed_known = cache.closed_is_known();
        if issues_known && closed_known {
            let open_set: HashSet<u64> = cache.issues.iter().map(|i| i.number).collect();
            for task in &mut meeting {
                // The task's own marker link wins over a `relates_to` reference.
                let own = cache.links.iter().find(|l| {
                    task.aliases
                        .contains(&cycle_store::draft_key(&l.meeting, &l.item))
                });
                if let Some(l) = own {
                    task.issue =
                        (!l.open || open_set.contains(&l.number) || closed_set.contains(&l.number))
                            .then_some(l.number);
                    continue;
                }
                // Without a link of its own, a reference to an issue another meeting made (open
                // or closed) is only a relation, and one to an issue not known to be closed
                // proves nothing: the task stays open.
                if let Some(n) = task.issue {
                    let owned_by_other = cache.links.iter().any(|l| l.number == n);
                    if owned_by_other || (!open_set.contains(&n) && !closed_set.contains(&n)) {
                        task.issue = None;
                    }
                }
            }
        }
        let merged = if closed_known {
            merge_tasks_with_closed(
                &cache.issues,
                issues_known.then_some(&closed_set),
                meeting,
                &topics,
            )
        } else {
            merge_tasks(&cache.issues, issues_known, meeting, &topics)
        };

        let dto = cycles::repo_dto(&located.setting);
        Ok(TaskFeed {
            open: merged.open,
            done: merged.done,
            as_of: oldest(dto.state_as_of, cache.fetched_unix_ms.map(format_utc_date)),
            from_cache: dto.offline || issues_known,
            warnings,
        })
    }

    fn topics(&self, cycle_id: &str) -> IpcResult<TopicFeed> {
        let located = self.locate(cycle_id)?;
        let topics = located.repo.load_topics(cycle_id)?;
        Ok(TopicFeed {
            open: open_topics(&topics),
            as_of: cycles::repo_dto(&located.setting).state_as_of,
        })
    }
}

// ----- the screen ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefingTask {
    pub id: String,
    pub text: String,
    /// `YYYY-MM-DD`.
    pub due: Option<String>,
    /// The due date is before `today`.
    pub overdue: bool,
    /// `issue`, `meeting` or `draft` (a task of a meeting that is not published yet).
    pub source: &'static str,
    pub issue: Option<u64>,
    pub url: Option<String>,
    /// The folder of the meeting a task was raised in.
    pub meeting: Option<String>,
    /// Date (`YYYY-MM-DD`) of the meeting whose approved status proposal closed this task.
    pub closed_by_meeting: Option<String>,
    /// Other keys a local tick of this task may be stored under (the draft key of a task that
    /// was published since); left out when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    /// Done before the newest processed meeting of the project: still done (the state is kept),
    /// but not listed as recently done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
}

impl From<&TaskEntry> for BriefingTask {
    fn from(t: &TaskEntry) -> Self {
        Self {
            id: t.id.clone(),
            text: t.text.clone(),
            due: t.due.clone(),
            overdue: t.overdue,
            source: match t.origin {
                TaskOrigin::Issue => "issue",
                TaskOrigin::Meeting => "meeting",
                TaskOrigin::Draft => "draft",
            },
            issue: t.issue,
            url: t.url.clone(),
            meeting: t.meeting.clone(),
            closed_by_meeting: None,
            keys: t.aliases.clone(),
            archived: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefingGroup {
    /// `participant`, `other` or `unassigned`.
    pub kind: &'static str,
    pub participant_id: Option<String>,
    pub name: String,
    pub github: Option<String>,
    pub overdue_count: usize,
    pub tasks: Vec<BriefingTask>,
}

impl From<&TaskGroup> for BriefingGroup {
    fn from(g: &TaskGroup) -> Self {
        Self {
            kind: match g.kind {
                GroupKind::Participant => "participant",
                GroupKind::Other => "other",
                GroupKind::Unassigned => "unassigned",
            },
            participant_id: g.participant_id.clone(),
            name: g.name.clone(),
            github: g.github.clone(),
            overdue_count: g.overdue_count(),
            tasks: g.tasks.iter().map(BriefingTask::from).collect(),
        }
    }
}

/// Everything the briefing screen shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Briefing {
    pub cycle_id: String,
    pub cycle_name: String,
    /// The day overdue is counted against, `YYYY-MM-DD` (UTC).
    pub today: String,
    pub groups: Vec<BriefingGroup>,
    pub open_count: usize,
    pub overdue_count: usize,
    pub done: Vec<BriefingTask>,
    pub topics: Vec<TopicDto>,
    /// The repository has a remote the state can be behind.
    pub has_remote: bool,
    /// `YYYY-MM-DD` of the data shown: the last successful pull, or the age of the issue
    /// cache, whichever is older. `None` for a local repository without issues.
    pub state_as_of: Option<String>,
    /// The last attempt to update the clone or to read the issues failed: what is shown is the
    /// state of `stateAsOf`.
    pub offline: bool,
    /// The data may be behind the remote (see `TaskFeed::from_cache`).
    pub from_cache: bool,
    /// What this call did to the clone: `updated`, `upToDate`, `failed` or `skippedDirty`
    /// (cycle files have uncommitted edits). `None` without `refresh` and for a repository
    /// that is not a clone.
    pub pull: Option<&'static str>,
    /// Why the last update failed.
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

fn pull_name(outcome: &PullOutcome) -> &'static str {
    match outcome {
        PullOutcome::Updated => "updated",
        PullOutcome::UpToDate => "upToDate",
        PullOutcome::NoRemote => "upToDate",
        PullOutcome::Failed(_) => "failed",
        PullOutcome::SkippedDirty => "skippedDirty",
    }
}

/// The local drafts a briefing may add: already read (`Loaded`), or the files of the meetings
/// of the project (`Files`), which are read only when the repository does not have the meeting.
#[derive(Clone, Copy)]
pub enum LocalDrafts<'a> {
    #[cfg_attr(not(test), allow(dead_code))]
    Loaded(&'a [Draft]),
    Files(&'a [LocalDraftFile]),
}

impl LocalDrafts<'_> {
    fn is_empty(&self) -> bool {
        match self {
            Self::Loaded(d) => d.is_empty(),
            Self::Files(f) => f.is_empty(),
        }
    }
}

/// Builds the screen of `cycle_id` without local drafts (see [`build_briefing_scoped`]). With
/// `refresh` a cloned repository is pulled first; a failure is part of the result, not an
/// error. `now_ms` is the moment of the briefing (its UTC date is the day overdue is counted
/// against).
#[cfg(test)]
pub fn build_briefing(
    source: &dyn BriefingSource,
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    refresh: bool,
    now_ms: u64,
) -> IpcResult<Briefing> {
    build_briefing_with(
        source,
        repos,
        cycle_id,
        refresh,
        now_ms,
        LocalDrafts::Loaded(&[]),
    )
}

/// The drafts of `local` that belong to this screen: a meeting the repository already has is
/// not read at all (its `meeting.json` is the truth), and a draft of another project (the
/// meeting was moved) or one whose id is not the meeting's is left out.
fn drafts_to_show(
    local: LocalDrafts<'_>,
    cycle_id: &str,
    repo_ids: &HashSet<String>,
    warnings: &mut Vec<String>,
) -> Vec<Draft> {
    match local {
        LocalDrafts::Loaded(drafts) => drafts
            .iter()
            .filter(|d| d.cycle == cycle_id)
            .cloned()
            .collect(),
        LocalDrafts::Files(files) => {
            let mut drafts = Vec::new();
            for f in files {
                if repo_ids.contains(&f.meeting_id) || !f.file.is_file() {
                    continue;
                }
                let parsed = std::fs::read_to_string(&f.file)
                    .map_err(|e| format!("cannot read: {e}"))
                    .and_then(|text| {
                        Draft::from_json_str(&text).map_err(|issues| {
                            let first: Vec<String> =
                                issues.iter().take(3).map(|i| i.to_string()).collect();
                            format!("invalid: {}", first.join("; "))
                        })
                    });
                match parsed {
                    Ok(d) if d.meeting_id != f.meeting_id => warnings.push(format!(
                        "skipped the local draft of {}: it belongs to the meeting {}",
                        f.dir, d.meeting_id
                    )),
                    Ok(mut d) if d.cycle == cycle_id => {
                        if f.skip_tasks {
                            // "Don't create tasks": same non-destructive filter as the draft
                            // view, so the tasks never reach the briefing.
                            queue::draft::filter_tasks_from_draft(&mut d);
                        }
                        drafts.push(d);
                    }
                    Ok(_) => {}
                    Err(why) => {
                        warnings.push(format!("skipped the local draft of {}: {why}", f.dir))
                    }
                }
            }
            drafts
        }
    }
}

/// Adds what the local drafts know to what the source found: the tasks and the topics of the
/// meetings that are not in the repository yet. The repository wins: a meeting whose
/// `meeting.json` is there is read from the source only, and a task that the source already
/// lists (the same issue, or the same text and owner among the open tasks) is not listed
/// again. A done task of the source hides only its own issue: the same words may be a new task.
fn add_local(
    located: &cycles::Located,
    cycle_id: &str,
    local: LocalDrafts<'_>,
    tasks: &mut TaskFeed,
    topics: &mut TopicFeed,
    warnings: &mut Vec<String>,
) {
    let meetings = match located
        .entry
        .cycle
        .as_ref()
        .and_then(|c| c.targets.github.as_ref())
    {
        Some(g) => located.repo.meetings_dir_at(&g.path, cycle_id),
        None => located.repo.meetings_dir(cycle_id),
    };
    let repo_ids = meetings.map(|d| meeting_ids_in(&d)).unwrap_or_default();
    let local = drafts_to_show(local, cycle_id, &repo_ids, warnings);
    let mut all_topics = located.repo.load_topics(cycle_id).unwrap_or_default();
    let local_topics = draft_topics(&local, &repo_ids, &all_topics);
    all_topics.extend(local_topics.iter().cloned());

    let merged = merge_tasks(&[], false, draft_tasks(&local, &repo_ids), &all_topics);
    let listed: HashSet<(String, String)> = tasks.open.iter().map(same_task_key).collect();
    let issues: HashSet<u64> = tasks
        .open
        .iter()
        .chain(&tasks.done)
        .filter_map(|t| t.issue)
        .collect();
    let fresh = |t: &TaskItem| {
        !listed.contains(&same_task_key(t)) && !t.issue.is_some_and(|n| issues.contains(&n))
    };
    tasks.open.extend(merged.open.into_iter().filter(fresh));
    tasks.done.extend(merged.done.into_iter().filter(fresh));
    topics.open.extend(open_topics(&local_topics));
}

/// Whose tasks a briefing lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskScope<'a> {
    /// Everybody's.
    All,
    /// Only the tasks assigned to this participant of the project (the app owner, "me");
    /// `None` when the owner is not a participant of the project, which lists nothing.
    Owner(Option<&'a str>),
}

/// Keeps only the groups of the owner. Counts are recomputed by the caller.
fn only_owner(groups: Vec<TaskGroup>, owner: Option<&str>) -> Vec<TaskGroup> {
    groups
        .into_iter()
        .filter(|g| {
            g.kind == GroupKind::Participant
                && owner.is_some_and(|o| g.participant_id.as_deref() == Some(o))
        })
        .collect()
}

/// [`build_briefing`] with the drafts of the project's meetings that are on this computer
/// (`local`, see [`local_draft_files`]); they fill in what the repository does not have yet.
#[cfg(test)]
pub fn build_briefing_with(
    source: &dyn BriefingSource,
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    refresh: bool,
    now_ms: u64,
    local: LocalDrafts<'_>,
) -> IpcResult<Briefing> {
    build_briefing_scoped(
        source,
        repos,
        cycle_id,
        refresh,
        now_ms,
        local,
        TaskScope::All,
    )
}

/// `build_briefing_with` for a chosen [`TaskScope`]. The Inbox project never lists topics
/// ("What to discuss next" is not for one-off meetings).
pub fn build_briefing_scoped(
    source: &dyn BriefingSource,
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    refresh: bool,
    now_ms: u64,
    local: LocalDrafts<'_>,
    scope: TaskScope<'_>,
) -> IpcResult<Briefing> {
    let located = cycles::locate(repos, cycle_id)?.ok_or_else(|| {
        IpcError::new(
            "not_found",
            format!("the project {cycle_id} is not in any registered repository"),
        )
    })?;
    let has_git_remote =
        located.setting.kind == RepoKind::Clone || located.setting.remote.is_some();
    let mut warnings = Vec::new();
    let mut pull = None;
    let mut pull_error = None;
    if refresh && has_git_remote {
        let pulled = located.repo.pull_rebase();
        cycles::invalidate_cycle_names_cache();
        match pulled {
            Ok(report) => {
                if let PullOutcome::Failed(why) = &report.outcome {
                    pull_error = Some(why.clone());
                }
                pull = Some(pull_name(&report.outcome));
                warnings.extend(report.warnings);
            }
            Err(e) => {
                pull = Some("failed");
                pull_error = Some(e.to_string());
            }
        }
    }

    // The pull may have changed the files: the cycle is read afresh.
    let located = cycles::locate(repos, cycle_id)?
        .ok_or_else(|| IpcError::new("not_found", format!("the project {cycle_id} is gone")))?;
    let (name, people) = match &located.entry.cycle {
        Some(c) => (c.name.clone(), c.participants.clone()),
        None => (cycle_id.to_string(), Vec::new()),
    };
    if let Some(first) = located.entry.issues.first() {
        warnings.push(format!(
            "the project has problems, so people may be missing from the groups: {first}"
        ));
    }

    let refreshed = if refresh {
        source.refresh(&located, cycle_id)
    } else {
        None
    };
    let issues_error = refreshed.as_ref().and_then(|r| r.error.clone());
    let issues_fresh = refreshed.as_ref().is_some_and(|r| r.error.is_none());
    let mut tasks = source.tasks(cycle_id)?;
    let mut topics = source.topics(cycle_id)?;
    warnings.extend(tasks.warnings.iter().cloned());
    if !local.is_empty() {
        add_local(
            &located,
            cycle_id,
            local,
            &mut tasks,
            &mut topics,
            &mut warnings,
        );
    }

    let today = format_utc_date(now_ms);
    let mut groups = group_tasks(&tasks.open, &people, &today);
    let mut done_groups = group_tasks(&tasks.done, &people, &today);
    if let TaskScope::Owner(owner) = scope {
        groups = only_owner(groups, owner);
        done_groups = only_owner(done_groups, owner);
        if owner.is_none() {
            warnings.push(format!(
                "set yourself as the owner in Speakers to see your tasks in {}",
                cycle_store::INBOX_NAME
            ));
        }
    }
    if cycle_store::is_inbox(cycle_id) {
        topics.open.clear();
    }
    let repo = cycles::repo_dto(&located.setting);
    Ok(Briefing {
        cycle_id: cycle_id.to_string(),
        cycle_name: name,
        today,
        open_count: groups.iter().map(|g| g.tasks.len()).sum(),
        overdue_count: groups.iter().map(TaskGroup::overdue_count).sum(),
        groups: groups.iter().map(BriefingGroup::from).collect(),
        done: done_groups
            .iter()
            .flat_map(|g| g.tasks.iter().map(BriefingTask::from))
            .collect(),
        topics: topics.open.iter().map(TopicDto::from).collect(),
        has_remote: has_git_remote || refreshed.is_some(),
        state_as_of: oldest(tasks.as_of, topics.as_of),
        offline: repo.offline || issues_error.is_some(),
        // Issues that were just read are not behind the remote, unless the clone could not be
        // updated; issues that could not be read are.
        from_cache: (tasks.from_cache && !(issues_fresh && !repo.offline))
            || issues_error.is_some(),
        pull,
        error: pull_error.or(repo.last_error).or(issues_error),
        warnings,
    })
}

/// Applies local `task_completions` records to a built briefing: moves ticked open tasks into
/// `done` and attaches `closed_by_meeting` where present. A done task whose deciding row is older
/// than `boundary_ms` (see `latest_processed_start_ms`) is marked `archived`; tasks without a row
/// have no known date and are never archived.
pub fn apply_task_completions(
    briefing: &mut Briefing,
    completions: &[store::TaskCompletion],
    boundary_ms: Option<i64>,
) {
    if completions.is_empty() {
        return;
    }
    // Every row counts, ticked or not: unticking a task under the id it has now must win over
    // an older tick under another key it is known by (its draft key).
    let by_key: std::collections::HashMap<&str, &store::TaskCompletion> = completions
        .iter()
        .map(|c| (c.task_key.as_str(), c))
        .collect();

    // A task is ticked under its id or under any other key it is known by; the newest row of
    // those keys decides (on equal timestamps the task's current id beats an alias), and a row
    // with `done == false` leaves the task open.
    let tick = |task: &BriefingTask| {
        std::iter::once(task.id.as_str())
            .chain(task.keys.iter().map(String::as_str))
            .filter_map(|k| by_key.get(k).copied())
            .max_by_key(|c| (c.updated_unix_ms, c.task_key == task.id))
            .filter(|c| c.done)
    };

    let is_archived =
        |c: &store::TaskCompletion| boundary_ms.is_some_and(|b| c.updated_unix_ms < b);

    for task in &mut briefing.done {
        if let Some(c) = tick(task) {
            if task.closed_by_meeting.is_none() {
                task.closed_by_meeting = c.closed_by_meeting.clone();
            }
            task.archived = is_archived(c);
        }
    }

    for group in &mut briefing.groups {
        let mut remaining = Vec::with_capacity(group.tasks.len());
        for mut task in std::mem::take(&mut group.tasks) {
            if let Some(c) = tick(&task) {
                task.closed_by_meeting = c.closed_by_meeting.clone();
                task.archived = is_archived(c);
                briefing.done.push(task);
            } else {
                remaining.push(task);
            }
        }
        group.tasks = remaining;
        group.overdue_count = group.tasks.iter().filter(|t| t.overdue).count();
    }
    briefing.groups.retain(|g| !g.tasks.is_empty());
    briefing.open_count = briefing.groups.iter().map(|g| g.tasks.len()).sum();
    briefing.overdue_count = briefing.groups.iter().map(|g| g.overdue_count).sum();

    // Filter out topics marked addressed (manually via `topic:<id>` or via an approved status
    // proposal under `<id>`), using the same newest-timestamp rule.
    briefing.topics.retain(|t| {
        let primary = topic_key(&t.id);
        let done = [primary.as_str(), t.id.as_str()]
            .into_iter()
            .filter_map(|k| by_key.get(k).copied())
            .max_by_key(|c| (c.updated_unix_ms, c.task_key == primary))
            .is_some_and(|c| c.done);
        !done
    });
}

/// Marks a "What to discuss next" topic as addressed (`addressed = true`) or reopens it
/// (`addressed = false`) in local `task_completions`. Addressed topics stay closed across
/// refreshes and are omitted from the next meeting's open-topic context.
#[tauri::command]
pub fn set_topic_addressed(
    app: AppHandle,
    state: State<'_, AppState>,
    cycle_id: String,
    topic_id: String,
    addressed: bool,
) -> IpcResult<()> {
    let now = now_unix_ms() as i64;
    let key = topic_key(&topic_id);
    state.with_store(|s| s.set_task_done(&cycle_id, &key, addressed, None, now))?;
    if let Err(e) = app.emit(EVENT_CYCLES, ()) {
        tracing::warn!(error = %e, "could not emit the projects change");
    }
    Ok(())
}

/// Post-processing step after `reduce` finishes: closes open "What to discuss next" topics
/// that were covered in the newly produced meeting draft. Deterministic fallback: any missing
/// file, invalid draft, or unmatched topic is left unchanged.
pub fn auto_close_covered_topics(
    state: &AppState,
    meeting_id: &str,
) -> Result<Vec<String>, String> {
    let recordings_root = state.recordings_root().map_err(|e| e.message)?;
    let repos = state.cycle_repos();
    let now = now_unix_ms() as i64;
    state
        .with_store(|store| {
            auto_close_covered_topics_with(store, &repos, &recordings_root, meeting_id, now)
        })
        .map_err(|e| e.message)
}

/// Pure-store version of [`auto_close_covered_topics`] for unit tests.
pub fn auto_close_covered_topics_with(
    store: &store::Store,
    repos: &[CycleRepoSetting],
    recordings_root: &std::path::Path,
    meeting_id: &str,
    now_unix_ms: i64,
) -> store::Result<Vec<String>> {
    let Some(details) = store.get_meeting(meeting_id)? else {
        return Ok(Vec::new());
    };
    let draft_path = recordings_root
        .join(&details.meeting.dir)
        .join("work")
        .join(queue::draft::DRAFT_FILE);
    let Ok(raw) = std::fs::read_to_string(&draft_path) else {
        return Ok(Vec::new());
    };
    let Ok(draft) = Draft::from_json_str(&raw) else {
        return Ok(Vec::new());
    };
    if draft.cycle.trim().is_empty() {
        return Ok(Vec::new());
    }
    let cycle_id = &draft.cycle;

    // Gather open topics from `topics.yaml` (if the repo is located) plus unpublished earlier
    // local drafts of the same project.
    let mut all_topics: Vec<Topic> = Vec::new();
    let mut repo_ids: HashSet<String> = HashSet::new();
    if let Ok(Some(located)) = cycles::locate(repos, cycle_id) {
        if let Ok(repo_topics) = located.repo.load_topics(cycle_id) {
            all_topics.extend(repo_topics);
        }
        let meetings_dir = match located
            .entry
            .cycle
            .as_ref()
            .and_then(|c| c.targets.github.as_ref())
        {
            Some(g) => located.repo.meetings_dir_at(&g.path, cycle_id),
            None => located.repo.meetings_dir(cycle_id),
        };
        if let Ok(dir) = meetings_dir {
            repo_ids = meeting_ids_in(&dir);
        }
    }

    let earlier_meetings = store.list_meetings_by_cycle(cycle_id)?;
    let mut earlier_drafts = Vec::new();
    for m in earlier_meetings {
        if m.id == meeting_id || m.state == store::MeetingState::Recording {
            continue;
        }
        if repo_ids.contains(&m.id) {
            continue;
        }
        let path = recordings_root
            .join(&m.dir)
            .join("work")
            .join(queue::draft::DRAFT_FILE);
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(d) = Draft::from_json_str(&text) {
                if d.cycle == *cycle_id {
                    earlier_drafts.push(d);
                }
            }
        }
    }
    all_topics.extend(draft_topics(&earlier_drafts, &repo_ids, &all_topics));

    // Skip topics already marked addressed in `task_completions`.
    let completions = store.list_task_completion_rows(cycle_id)?;
    let by_key: std::collections::HashMap<&str, &store::TaskCompletion> = completions
        .iter()
        .map(|c| (c.task_key.as_str(), c))
        .collect();
    let open: Vec<Topic> = all_topics
        .into_iter()
        .filter(|t| t.status == TopicStatus::Open)
        .filter(|t| {
            let primary = topic_key(&t.id);
            let done = [primary.as_str(), t.id.as_str()]
                .into_iter()
                .filter_map(|k| by_key.get(k).copied())
                .max_by_key(|c| (c.updated_unix_ms, c.task_key == primary))
                .is_some_and(|c| c.done);
            !done
        })
        .collect();

    let covered = covered_topic_ids(&open, &draft);
    for topic_id in &covered {
        store.set_task_done(
            cycle_id,
            &topic_key(topic_id),
            true,
            Some(&draft.date),
            now_unix_ms,
        )?;
    }
    Ok(covered)
}

/// Marks a task done (or open) in `task_completions` and, when the task is backed by a
/// GitHub issue on a linked project, queues a `SetIssueState` operation in the outbox so the
/// issue is closed (or reopened) on GitHub too.
#[tauri::command]
pub fn set_task_done(
    app: AppHandle,
    state: State<'_, AppState>,
    cycle_id: String,
    task_key: String,
    done: bool,
) -> IpcResult<()> {
    let now = now_unix_ms() as i64;
    state.with_store(|s| s.set_task_done(&cycle_id, &task_key, done, None, now))?;

    let sync_result = state
        .publishing()
        .sync_task_done(&cycle_id, &task_key, done);

    if let Err(e) = app.emit(EVENT_CYCLES, ()) {
        tracing::warn!(error = %e, "could not emit the projects change");
    }

    if let Err(e) = sync_result {
        tracing::warn!(
            cycle = %cycle_id,
            task = %task_key,
            error = %e.message,
            "could not queue GitHub issue state change"
        );
        return Err(IpcError::new(
            e.code,
            format!("Saved locally, but could not update GitHub: {}", e.message),
        ));
    }
    Ok(())
}

/// Event for the main window: show the briefing of the cycle in the payload.
pub const EVENT_OPEN: &str = "open-briefing";

// ----- local drafts ----------------------------------------------------------------------

/// The `work/draft.json` of a meeting of a project, as the store knows the meeting.
#[derive(Debug, Clone)]
pub struct LocalDraftFile {
    /// The meeting id in the store, which the draft carries as `meeting_id`.
    pub meeting_id: String,
    /// The meeting folder.
    pub dir: String,
    pub file: PathBuf,
    /// The meeting has "Don't create tasks" on: its draft tasks are not listed.
    pub skip_tasks: bool,
    /// When the meeting started (unix ms).
    pub started_unix_ms: i64,
}

/// The start of the newest processed meeting among `files` (one whose `work/draft.json` exists):
/// done tasks older than it are archived. `None` when no meeting was processed.
pub fn latest_processed_start_ms(files: &[LocalDraftFile]) -> Option<i64> {
    files
        .iter()
        .filter(|f| f.file.is_file())
        .map(|f| f.started_unix_ms)
        .max()
}

/// Fills `skip_tasks` of `files` from the store.
pub fn mark_skip_tasks(store: &store::Store, files: &mut [LocalDraftFile]) {
    for f in files {
        f.skip_tasks = store.meeting_skip_tasks(&f.meeting_id).unwrap_or(false);
    }
}

/// The draft files of the meetings of a project. A meeting that is still being recorded has no
/// draft to show and is left out; a meeting that was deleted is not in the store, so its draft
/// is never listed. Whether the file is there is left to the reader, which runs in the
/// background (`is_file` is a disk access).
pub fn local_draft_files(
    recordings_root: &std::path::Path,
    meetings: &[store::Meeting],
) -> Vec<LocalDraftFile> {
    meetings
        .iter()
        .filter(|m| m.state != store::MeetingState::Recording)
        .map(|m| LocalDraftFile {
            meeting_id: m.id.clone(),
            dir: m.dir.clone(),
            file: recordings_root
                .join(&m.dir)
                .join("work")
                .join(queue::draft::DRAFT_FILE),
            skip_tasks: false,
            started_unix_ms: m.started_unix_ms,
        })
        .collect()
}

// ----- the command -----------------------------------------------------------------------

/// The participant id, in `cycle.yaml`, of the app owner in `cycle_id`; `None` when there is
/// no owner or the owner is not a participant of the project.
fn inbox_owner(state: &AppState, repos: &[CycleRepoSetting], cycle_id: &str) -> Option<String> {
    let cycle = cycles::locate(repos, cycle_id)
        .ok()
        .flatten()
        .and_then(|l| l.entry.cycle)?;
    state
        .with_store_ipc(|store| {
            queue::context::resolve_owner_cycle_participant_id(store, cycle_id, &cycle)
                .map_err(|e| IpcError::new("internal", e.message))
        })
        .ok()
        .flatten()
}

/// The briefing of a cycle. With `refresh` a cloned repository is pulled first, in the
/// background: the window stays usable meanwhile. Offline or after a failed pull the answer is
/// the state of the last successful pull, with its date.
#[tauri::command]
pub async fn get_briefing(
    app: AppHandle,
    state: State<'_, AppState>,
    cycle_id: String,
    refresh: bool,
) -> IpcResult<Briefing> {
    let repos = state.cycle_repos();
    let source = state.briefing().clone();
    let id = cycle_id.clone();
    // The paths are collected under the store lock (one query); the files are read without it.
    let draft_files = state
        .recordings_root()
        .ok()
        .and_then(|root| {
            state
                .with_store(|s| {
                    let meetings = s.list_meetings_by_cycle(&cycle_id)?;
                    let mut files = local_draft_files(&root, &meetings);
                    mark_skip_tasks(s, &mut files);
                    Ok::<_, store::StoreError>(files)
                })
                .ok()
        })
        .unwrap_or_default();
    // The Inbox lists only the tasks of the owner ("me").
    let owner = if cycle_store::is_inbox(&cycle_id) {
        Some(inbox_owner(&state, &repos, &cycle_id))
    } else {
        None
    };
    let (mut result, boundary_ms) = tauri::async_runtime::spawn_blocking(move || {
        let scope = match &owner {
            Some(o) => TaskScope::Owner(o.as_deref()),
            None => TaskScope::All,
        };
        // A meeting dated in the future (a wrong clock) must not archive what is ticked now.
        let boundary_ms = latest_processed_start_ms(&draft_files)
            .map(|b| b.min(i64::try_from(now_unix_ms()).unwrap_or(i64::MAX)));
        build_briefing_scoped(
            source.as_ref(),
            &repos,
            &id,
            refresh,
            now_unix_ms(),
            LocalDrafts::Files(&draft_files),
            scope,
        )
        .map(|b| (b, boundary_ms))
    })
    .await
    .map_err(|e| crate::ipc::background_task_error(&e))??;
    if let Ok(completions) = state.with_store(|s| s.list_task_completion_rows(&cycle_id)) {
        apply_task_completions(&mut result, &completions, boundary_ms);
    }
    if result.pull == Some("updated") {
        // New commits may have changed the participants.
        if let Err(e) = cycles::sync_cycle(&state.cycle_repos(), state.inner(), &cycle_id) {
            tracing::warn!(cycle = %cycle_id, error = %e, "participants not synced after the pull");
        }
        if let Err(e) = app.emit(EVENT_CYCLES, ()) {
            tracing::warn!(error = %e, "could not emit the projects change");
        }
    }
    Ok(result)
}

/// Brings the main window forward on the briefing of a cycle. The recorder window uses it:
/// it has no pages of its own.
#[tauri::command]
pub fn open_briefing(app: AppHandle, cycle_id: String) -> IpcResult<()> {
    if !is_identifier(&cycle_id) {
        return Err(IpcError::new("invalid", "this is not a project id"));
    }
    crate::show_main(&app);
    app.emit_to("main", EVENT_OPEN, cycle_id)
        .map_err(|e| IpcError::new("internal", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cycles::tests::Lab;
    use cycle_store::{Cycle, Participant, Repo, TopicStatus};
    use serde_json::json;
    use std::path::Path;

    /// 2026-11-13 12:00 UTC.
    const NOW_MS: u64 = 1_794_571_200_000;

    fn source_of(repos: Vec<CycleRepoSetting>) -> CycleStoreSource {
        CycleStoreSource::new(move || repos.clone())
    }

    fn briefing(repos: &[CycleRepoSetting], refresh: bool) -> Briefing {
        build_briefing(&source_of(repos.to_vec()), repos, "NOMAD", refresh, NOW_MS).unwrap()
    }

    fn person(id: &str, name: &str, github: Option<&str>) -> Participant {
        Participant {
            id: id.into(),
            name: name.into(),
            github: github.map(String::from),
            discord: None,
        }
    }

    /// A task item of a `meeting.json`: (id, text, assignee, due, relates_to).
    type Item<'a> = (
        &'a str,
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
    );

    fn write_meeting(repo: &Repo, folder: &str, items: &[Item<'_>]) {
        let items: Vec<_> = items
            .iter()
            .map(|(id, text, who, due, rel)| {
                json!({
                    "id": id, "type": "task", "text": text, "assignee": who, "due": due,
                    "certainty": {"assignee": "stated", "due": "stated"},
                    "section": null, "relates_to": rel, "source": null, "edited": false
                })
            })
            .collect();
        let doc = json!({
            "version": 1, "meeting_id": format!("m-{folder}"), "cycle": "NOMAD",
            "date": &folder[..10], "language": "en", "mode": "fixed", "template": null,
            "meeting_type": null, "sections": [], "summary": "", "items": items,
            "warnings": []
        });
        let dir = repo.meetings_dir("NOMAD").unwrap().join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meeting.json"), doc.to_string()).unwrap();
    }

    fn set_people(repo: &Repo) {
        let mut cycle = repo.load_cycle("NOMAD").unwrap();
        cycle.participants = vec![
            person("alex", "Alex Example", Some("alex-example")),
            person("sam", "Sam Sample", Some("sam-sample")),
        ];
        repo.save_cycle(&cycle).unwrap();
    }

    fn names(b: &Briefing) -> Vec<&str> {
        b.groups.iter().map(|g| g.name.as_str()).collect()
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
    fn a_local_repository_gives_tasks_by_person_and_open_topics() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        repo.save_topics(
            "NOMAD",
            &[
                topic("t-1", "Decide the rover wheel size", TopicStatus::Open),
                topic("t-2", "Order the battery", TopicStatus::Closed),
            ],
        )
        .unwrap();
        write_meeting(
            &repo,
            "2026-11-06",
            &[
                (
                    "i1",
                    "Design the mount",
                    Some("alex"),
                    Some("2026-11-10"),
                    None,
                ),
                ("i2", "Order the battery", Some("sam"), None, Some("t-2")),
                ("i3", "Check the wiring", None, None, None),
                (
                    "i4",
                    "Write the test plan",
                    Some("sam"),
                    Some("2026-11-20"),
                    Some("#12"),
                ),
            ],
        );
        // The cache of open issues: #12 is the test plan, #13 belongs to a login nobody knows.
        let cache = cycle_store::IssueCache {
            repo: "owner/rover".into(),
            label: "cycle:NOMAD".into(),
            fetched_unix_ms: Some(1_794_000_000_000),
            closed: Vec::new(),
            closed_known: true,
            links: Vec::new(),
            issues: vec![
                cycle_store::OpenIssue {
                    number: 12,
                    title: "Write the test plan".into(),
                    assignee: Some("SAM-SAMPLE".into()),
                    url: Some("https://example.invalid/issues/12".into()),
                },
                cycle_store::OpenIssue {
                    number: 13,
                    title: "Review the mount".into(),
                    assignee: Some("octo-guest".into()),
                    url: None,
                },
            ],
        };
        cache
            .save(&repo.issue_cache_path("NOMAD").unwrap())
            .unwrap();

        let b = briefing(lab.repos(), false);
        assert_eq!(b.today, "2026-11-13");
        assert_eq!(b.cycle_name, "Nomad rover");
        assert_eq!(
            names(&b),
            ["Alex Example", "Sam Sample", "@octo-guest", "Unassigned"]
        );
        // The test plan is one task, the issue, with the due date of the meeting.
        let sam = &b.groups[1];
        assert_eq!(sam.tasks.len(), 1, "{:?}", sam.tasks);
        assert_eq!(sam.tasks[0].id, "#12");
        assert_eq!(sam.tasks[0].source, "issue");
        assert_eq!(sam.tasks[0].due.as_deref(), Some("2026-11-20"));
        assert!(!sam.tasks[0].overdue);
        // The mount is overdue by a few days.
        assert!(b.groups[0].tasks[0].overdue);
        assert_eq!(b.groups[0].overdue_count, 1);
        assert_eq!((b.open_count, b.overdue_count), (4, 1));
        // The battery belongs to a closed topic, so it is done and not open.
        assert_eq!(b.done.len(), 1);
        assert_eq!(b.done[0].text, "Order the battery");
        // Only the open topic is listed.
        assert_eq!(b.topics.len(), 1);
        assert_eq!(b.topics[0].id, "t-1");

        // A local repository has no remote to be behind; the issue cache has an age.
        assert!(!b.has_remote && !b.offline && b.pull.is_none() && b.error.is_none());
        assert!(b.from_cache);
        assert_eq!(b.state_as_of.as_deref(), Some("2026-11-06"));

        // Asking to refresh a local repository pulls nothing.
        assert!(briefing(lab.repos(), true).pull.is_none());

        // The screen is camelCase JSON.
        let value = serde_json::to_value(&b).unwrap();
        assert_eq!(value["groups"][0]["overdueCount"], 1);
        assert_eq!(value["stateAsOf"], "2026-11-06");
    }

    #[test]
    fn without_issues_the_briefing_still_shows_the_tasks_of_the_reports() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, Some("#12"))],
        );
        // Issues were never read: a pointer to #12 proves nothing, the task stays open.
        let b = briefing(lab.repos(), false);
        assert_eq!(b.open_count, 1);
        assert!(b.done.is_empty());
        assert!(!b.from_cache);
        assert_eq!(b.state_as_of, None);
    }

    #[test]
    fn a_broken_meeting_file_is_a_warning_not_a_failure() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        let dir = repo.meetings_dir("NOMAD").unwrap().join("2026-11-06");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meeting.json"), "{ broken").unwrap();
        let b = briefing(lab.repos(), false);
        assert_eq!(b.open_count, 0);
        assert_eq!(b.warnings.len(), 1, "{:?}", b.warnings);
        assert!(b.warnings[0].contains("2026-11-06/meeting.json"));
    }

    #[test]
    fn an_unknown_cycle_is_not_found() {
        let lab = Lab::new();
        let e = build_briefing(
            &source_of(lab.repos().to_vec()),
            lab.repos(),
            "GHOST",
            false,
            NOW_MS,
        )
        .unwrap_err();
        assert_eq!(e.code, "not_found");
    }

    /// Runs git with a fixed identity, for fixtures that commit.
    fn git(dir: &Path, args: &[&str]) {
        let mut full = vec![
            "-C",
            dir.to_str().unwrap(),
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        let out = std::process::Command::new("git")
            .args(&full)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn commit_all(repo: &Repo, message: &str) {
        git(repo.root(), &["add", "-A"]);
        git(repo.root(), &["commit", "--quiet", "-m", message]);
    }

    /// An origin with the cycle NOMAD and one meeting, a clone of it and its settings.
    fn origin_and_clone(root: &Path) -> (Repo, Vec<CycleRepoSetting>, Repo) {
        let origin = Repo::init_local(root.join("origin")).unwrap();
        origin.create_cycle(&Cycle::new("NOMAD", "Nomad")).unwrap();
        set_people(&origin);
        write_meeting(
            &origin,
            "2026-11-06",
            &[(
                "i1",
                "Design the mount",
                Some("alex"),
                Some("2026-11-20"),
                None,
            )],
        );
        commit_all(&origin, "start");
        let dest = root.join("clone");
        let clone = Repo::clone(origin.root().to_str().unwrap(), &dest).unwrap();
        let settings = vec![CycleRepoSetting {
            id: "team".into(),
            path: dest.to_string_lossy().into_owned(),
            remote: Some(origin.root().to_string_lossy().into_owned()),
            kind: RepoKind::Clone,
            github_repo: None,
            github_api: None,
        }];
        (origin, settings, clone)
    }

    fn second_meeting(origin: &Repo) {
        write_meeting(
            origin,
            "2026-11-13",
            &[("i1", "Order the battery", Some("sam"), None, None)],
        );
        commit_all(origin, "second meeting");
    }

    #[test]
    fn refreshing_a_clone_pulls_new_tasks_and_a_plain_call_does_not() {
        let tmp = test_tmp::TestDir::new("briefing-app");
        let (origin, repos, _clone) = origin_and_clone(tmp.path());
        second_meeting(&origin);

        let before = briefing(&repos, false);
        assert_eq!(before.open_count, 1);
        assert!(before.pull.is_none() && before.has_remote);
        assert!(before.state_as_of.is_some(), "a clone knows its age");

        let after = briefing(&repos, true);
        assert_eq!(after.pull, Some("updated"));
        assert_eq!(after.open_count, 2);
        assert!(!after.offline && after.error.is_none());
        assert_eq!(names(&after), ["Alex Example", "Sam Sample"]);

        assert_eq!(briefing(&repos, true).pull, Some("upToDate"));
    }

    #[test]
    fn uncommitted_cycle_edits_stop_the_pull_and_nothing_is_lost() {
        let tmp = test_tmp::TestDir::new("briefing-app");
        let (origin, repos, clone) = origin_and_clone(tmp.path());
        second_meeting(&origin);
        // An edit made in the application and not committed.
        let mut mine = clone.load_cycle("NOMAD").unwrap();
        mine.name = "My name".into();
        clone.save_cycle(&mine).unwrap();

        let b = briefing(&repos, true);
        assert_eq!(b.pull, Some("skippedDirty"));
        assert_eq!(b.open_count, 1, "the new meeting was not pulled");
        assert_eq!(b.cycle_name, "My name");
        assert!(!b.offline, "not updating is not being offline");
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "My name");
        let stash = std::process::Command::new("git")
            .args(["-C", clone.root().to_str().unwrap(), "stash", "list"])
            .output()
            .unwrap();
        assert!(stash.stdout.is_empty(), "nothing was stashed");
    }

    #[test]
    fn a_clone_whose_remote_is_gone_shows_its_last_state_and_says_so() {
        let tmp = test_tmp::TestDir::new("briefing-app");
        let (origin, repos, _clone) = origin_and_clone(tmp.path());
        let origin_dir = origin.root().to_path_buf();
        drop(origin);
        std::fs::remove_dir_all(&origin_dir).unwrap();

        let b = briefing(&repos, true);
        assert_eq!(b.pull, Some("failed"));
        assert!(b.offline);
        assert!(b.error.is_some());
        // The tasks and the date of the last successful update are still there.
        assert_eq!(b.open_count, 1);
        assert_eq!(b.groups[0].tasks[0].text, "Design the mount");
        let as_of = b.state_as_of.clone().expect("the date of the clone");
        assert!(as_of.starts_with("20"), "{as_of}");

        // The failure is remembered: a later call without refresh says it too.
        let again = briefing(&repos, false);
        assert!(again.pull.is_none());
        assert!(again.offline && again.error.is_some());
        assert_eq!(again.state_as_of, Some(as_of));
        assert_eq!(again.open_count, 1);
    }

    /// A source that is not the cycle repository: the screen does not care where tasks come
    /// from (this is how `PublishingSource` plugs in).
    struct FixedSource;

    impl BriefingSource for FixedSource {
        fn tasks(&self, _cycle_id: &str) -> IpcResult<TaskFeed> {
            Ok(TaskFeed {
                open: vec![TaskItem {
                    id: "#1".into(),
                    aliases: Vec::new(),
                    text: "From another source".into(),
                    origin: TaskOrigin::Issue,
                    github: Some("alex-example".into()),
                    participant: None,
                    assignee_name: None,
                    due: Some("2026-11-01".into()),
                    issue: Some(1),
                    relates_to: None,
                    url: None,
                    meeting: None,
                }],
                done: Vec::new(),
                as_of: Some("2026-11-12".into()),
                from_cache: true,
                warnings: Vec::new(),
            })
        }

        fn topics(&self, _cycle_id: &str) -> IpcResult<TopicFeed> {
            Ok(TopicFeed::default())
        }
    }

    #[test]
    fn another_source_plugs_in_without_changes_to_the_screen() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let b = build_briefing(&FixedSource, lab.repos(), "NOMAD", false, NOW_MS).unwrap();
        assert_eq!(names(&b), ["Alex Example"]);
        assert_eq!(b.overdue_count, 1);
        assert_eq!(b.state_as_of.as_deref(), Some("2026-11-12"));
        assert!(b.from_cache);
    }

    /// Two open tasks (one per person), one done task of each and one open topic.
    struct TwoPeopleSource;

    impl BriefingSource for TwoPeopleSource {
        fn tasks(&self, _cycle_id: &str) -> IpcResult<TaskFeed> {
            let task = |id: &str, who: &str| TaskItem {
                id: id.into(),
                aliases: Vec::new(),
                text: format!("Task {id}"),
                origin: TaskOrigin::Issue,
                github: Some(who.into()),
                participant: None,
                assignee_name: None,
                due: None,
                issue: None,
                relates_to: None,
                url: None,
                meeting: None,
            };
            Ok(TaskFeed {
                open: vec![task("#1", "alex-example"), task("#2", "sam-sample")],
                done: vec![task("#3", "alex-example"), task("#4", "sam-sample")],
                ..TaskFeed::default()
            })
        }

        fn topics(&self, _cycle_id: &str) -> IpcResult<TopicFeed> {
            Ok(TopicFeed {
                open: vec![topic("t1", "Open question", TopicStatus::Open)],
                as_of: None,
            })
        }
    }

    #[test]
    fn the_inbox_lists_only_the_owners_tasks_and_no_topics() {
        let lab = Lab::new();
        lab.make_cycle("inbox");
        let repo = lab.repo();
        let mut cycle = repo.load_cycle("inbox").unwrap();
        cycle.participants = vec![
            person("alex", "Alex Example", Some("alex-example")),
            person("sam", "Sam Sample", Some("sam-sample")),
        ];
        repo.save_cycle(&cycle).unwrap();
        let build = |scope| {
            build_briefing_scoped(
                &TwoPeopleSource,
                lab.repos(),
                "inbox",
                false,
                NOW_MS,
                LocalDrafts::Loaded(&[]),
                scope,
            )
            .unwrap()
        };

        let mine = build(TaskScope::Owner(Some("alex")));
        assert_eq!(names(&mine), ["Alex Example"]);
        assert_eq!(mine.open_count, 1);
        let done: Vec<&str> = mine.done.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(done, ["#3"]);
        assert!(mine.topics.is_empty(), "the Inbox has no topics");
        assert!(mine.warnings.is_empty());

        // Without an owner nothing is listed and the user is told why.
        let nobody = build(TaskScope::Owner(None));
        assert_eq!(nobody.open_count, 0);
        assert!(nobody.done.is_empty());
        assert!(nobody.warnings.iter().any(|w| w.contains("owner")));

        // Another project keeps everything, topics included.
        lab.make_cycle("NOMAD");
        let all = build_briefing(&TwoPeopleSource, lab.repos(), "NOMAD", false, NOW_MS).unwrap();
        assert_eq!(all.topics.len(), 1);
    }

    #[test]
    fn apply_task_completions_moves_done_tasks_and_sets_closed_by_meeting() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let mut b = build_briefing(&FixedSource, lab.repos(), "NOMAD", false, NOW_MS).unwrap();
        assert_eq!(b.open_count, 1);
        assert_eq!(b.done.len(), 0);
        let task_id = b.groups[0].tasks[0].id.clone();

        apply_task_completions(
            &mut b,
            &[store::TaskCompletion {
                cycle_id: "NOMAD".into(),
                task_key: task_id.clone(),
                done: true,
                closed_by_meeting: Some("2026-11-12".into()),
                updated_unix_ms: 1000,
            }],
            None,
        );
        assert_eq!(b.open_count, 0);
        assert_eq!(b.overdue_count, 0);
        assert!(b.groups.is_empty());
        assert_eq!(b.done.len(), 1);
        assert_eq!(b.done[0].id, task_id);
        assert_eq!(b.done[0].closed_by_meeting.as_deref(), Some("2026-11-12"));
        // Without a processed meeting nothing is archived.
        assert!(!b.done[0].archived);
    }

    #[test]
    fn done_tasks_older_than_the_boundary_are_archived_but_entries_without_a_row_are_not() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let base = build_briefing(&FixedSource, lab.repos(), "NOMAD", false, NOW_MS).unwrap();
        let task_id = base.groups[0].tasks[0].id.clone();
        let row = |at: i64| store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: task_id.clone(),
            done: true,
            closed_by_meeting: None,
            updated_unix_ms: at,
        };

        let mut b = base.clone();
        apply_task_completions(&mut b, &[row(1000)], Some(2000));
        assert_eq!(b.done.len(), 1);
        assert!(b.done[0].archived);

        // Ticked at or after the boundary: still listed as recently done.
        let mut b = base.clone();
        apply_task_completions(&mut b, &[row(2000)], Some(2000));
        assert!(!b.done[0].archived);

        // An entry that is done without a local row has no date and is never archived.
        let mut b = base;
        let mut orphan = b.groups[0].tasks[0].clone();
        orphan.id = "#99".into();
        orphan.keys.clear();
        b.done.push(orphan);
        apply_task_completions(&mut b, &[row(1000)], Some(2000));
        let archived: Vec<(&str, bool)> =
            b.done.iter().map(|t| (t.id.as_str(), t.archived)).collect();
        assert!(archived.contains(&("#99", false)), "{archived:?}");
        assert!(archived.contains(&(task_id.as_str(), true)), "{archived:?}");
    }

    #[test]
    fn a_task_already_done_is_archived_by_its_row_and_a_later_retick_shows_it_again() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let base = build_briefing(&FixedSource, lab.repos(), "NOMAD", false, NOW_MS).unwrap();
        let mut done_task = base.groups[0].tasks[0].clone();
        let key = done_task.id.clone();
        done_task.keys = vec!["draft:m1/i001".into()];
        let row = |key: &str, done: bool, at: i64| store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: key.into(),
            done,
            closed_by_meeting: None,
            updated_unix_ms: at,
        };
        let archived_after = |rows: &[store::TaskCompletion]| {
            let mut b = base.clone();
            b.groups.clear();
            b.done = vec![done_task.clone()];
            apply_task_completions(&mut b, rows, Some(2000));
            b.done[0].archived
        };
        // A task that is in `done` already (closed by its row under an alias).
        assert!(archived_after(&[row("draft:m1/i001", true, 1000)]));
        // Done before the boundary, unticked, ticked again after it: listed as recent.
        assert!(!archived_after(&[
            row("draft:m1/i001", true, 1000),
            row(&key, false, 1500),
            row(&key, true, 2500),
        ]));
    }

    #[test]
    fn latest_processed_start_ignores_recording_and_unprocessed_meetings() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = |id: &str, state: store::MeetingState, started: i64, draft: bool| {
            if draft {
                let work = dir.path().join(id).join("work");
                std::fs::create_dir_all(&work).unwrap();
                std::fs::write(work.join(queue::draft::DRAFT_FILE), "{}").unwrap();
            }
            store::Meeting {
                id: id.into(),
                title: id.into(),
                started_unix_ms: started,
                duration_ms: None,
                state,
                dir: id.into(),
            }
        };
        let meetings = [
            meeting("old", store::MeetingState::Stopped, 100, true),
            meeting("rec", store::MeetingState::Recording, 900, true),
            meeting("unprocessed", store::MeetingState::Stopped, 800, false),
            meeting("new", store::MeetingState::Stopped, 300, true),
        ];
        let files = local_draft_files(dir.path(), &meetings);
        assert_eq!(latest_processed_start_ms(&files), Some(300));
        assert_eq!(latest_processed_start_ms(&files[..0]), None);
    }

    #[test]
    fn build_briefing_pulls_local_repo_with_remote_and_reports_has_remote() {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        let bare = lab.dir.path().join("bare.git");
        std::fs::create_dir_all(&bare).unwrap();
        let status = std::process::Command::new("git")
            .current_dir(&bare)
            .args(["init", "--bare", "--quiet"])
            .status()
            .unwrap();
        assert!(status.success());
        let bare_url = bare.to_string_lossy().to_string();
        lab.repo().set_remote("origin", &bare_url).unwrap();
        lab.settings.cycle_repos[0].remote = Some(bare_url);
        assert_eq!(lab.settings.cycle_repos[0].kind, RepoKind::Local);

        let b = build_briefing(&FixedSource, lab.repos(), "NOMAD", true, NOW_MS).unwrap();
        assert!(
            b.has_remote,
            "local repo with remote must report has_remote"
        );
        assert_eq!(b.pull, Some("upToDate"));
        assert!(
            !b.offline,
            "pull on empty remote should not mark offline: {b:?}"
        );
    }

    // ----- local drafts -----------------------------------------------------------------------

    use cycle_store::{Decision, ItemType, ProposedStatus};
    use publishers::testing::fixtures as fx;

    fn local_draft(
        meeting_id: &str,
        date: &str,
        items: Vec<cycle_store::draft::Item>,
        proposals: Vec<cycle_store::draft::StatusProposal>,
    ) -> Draft {
        let mut d = fx::draft(meeting_id, items, proposals);
        d.date = date.into();
        d
    }

    fn with_local(repos: &[CycleRepoSetting], local: &[Draft]) -> Briefing {
        build_briefing_with(
            &source_of(repos.to_vec()),
            repos,
            "NOMAD",
            false,
            NOW_MS,
            LocalDrafts::Loaded(local),
        )
        .unwrap()
    }

    fn all_tasks(b: &Briefing) -> Vec<&BriefingTask> {
        b.groups.iter().flat_map(|g| g.tasks.iter()).collect()
    }

    /// The drafts of two meetings that have not been published: tasks and a topic.
    fn unpublished_drafts() -> Vec<Draft> {
        vec![
            local_draft(
                "m-2026-11-06",
                "2026-11-06",
                vec![
                    fx::task("i1", "Design the mount", Some("alex"), None),
                    fx::item("i2", ItemType::Topic, "Battery supplier"),
                ],
                vec![],
            ),
            local_draft(
                "m-2026-11-13",
                "2026-11-13",
                vec![fx::task("i1", "Order the wheels", Some("sam"), None)],
                vec![],
            ),
        ]
    }

    #[test]
    fn done_before_rec2_stays_archived_after_reprocessing_rec2() {
        const T2: i64 = 1_800_000_000_000;
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let rec1 = local_draft(
            "m1",
            "2026-12-13",
            vec![
                fx::task("i001", "Task A", Some("alex"), None),
                fx::task("i002", "Task B", Some("sam"), None),
            ],
            vec![],
        );
        let rec2 = local_draft(
            "m2",
            "2026-12-14",
            vec![fx::task("i001", "Task C", Some("alex"), None)],
            vec![],
        );
        for (key, at) in [("draft:m1/i001", T2 - 1000), ("draft:m2/i001", T2 + 5000)] {
            lab.store
                .set_task_done("NOMAD", key, true, None, at)
                .unwrap();
        }
        let build = |drafts: &[Draft]| {
            let mut b = with_local(lab.repos(), drafts);
            let rows = lab.store.list_task_completion_rows("NOMAD").unwrap();
            apply_task_completions(&mut b, &rows, Some(T2));
            b
        };
        let done = |b: &Briefing| -> Vec<(String, bool)> {
            let mut d: Vec<_> = b.done.iter().map(|t| (t.id.clone(), t.archived)).collect();
            d.sort();
            d
        };
        let open = |b: &Briefing| -> Vec<String> {
            let mut o: Vec<_> = all_tasks(b).iter().map(|t| t.id.clone()).collect();
            o.sort();
            o
        };

        let b = build(&[rec1.clone(), rec2.clone()]);
        assert_eq!(
            done(&b),
            [
                ("draft:m1/i001".to_string(), true),
                ("draft:m2/i001".to_string(), false)
            ]
        );
        assert_eq!(open(&b), ["draft:m1/i002"]);
        assert_eq!(b.open_count, 1);

        // Reprocess rec 2: the items are numbered anew (C is i002, a new D is i001) and the
        // ticks follow their tasks.
        let rec2_again = local_draft(
            "m2",
            "2026-12-14",
            vec![
                fx::task("i001", "Task D", Some("sam"), None),
                fx::task("i002", "Task C", Some("alex"), None),
            ],
            vec![],
        );
        crate::draft_commands::remap_unpublished_draft_ticks(
            lab.repos(),
            Some(&rec2),
            &rec2_again,
            |c, p, m| {
                lab.store
                    .remap_task_completions(c, p, m)
                    .map_err(Into::into)
            },
        );
        let b = build(&[rec1, rec2_again]);
        assert_eq!(
            done(&b),
            [
                ("draft:m1/i001".to_string(), true),
                ("draft:m2/i002".to_string(), false)
            ]
        );
        assert_eq!(open(&b), ["draft:m1/i002", "draft:m2/i001"]);
        assert_eq!(b.open_count, 2);
    }

    #[test]
    fn a_local_project_shows_the_tasks_and_topics_of_unpublished_drafts() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        // Without drafts the briefing is empty, as before.
        let empty = with_local(lab.repos(), &[]);
        assert_eq!((empty.open_count, empty.topics.len()), (0, 0));

        let b = with_local(lab.repos(), &unpublished_drafts());
        assert_eq!(b.open_count, 2, "{:?}", b.groups);
        let tasks = all_tasks(&b);
        assert!(tasks.iter().all(|t| t.source == "draft"));
        let mut ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["draft:m-2026-11-06/i1", "draft:m-2026-11-13/i1"]);
        assert_eq!(b.topics.len(), 1);
        assert_eq!(b.topics[0].id, "m-2026-11-06-i2");
        assert_eq!(b.topics[0].text, "Battery supplier");
        // `keys` is left out of the JSON while there are none.
        let value = serde_json::to_value(tasks[0]).unwrap();
        assert!(value.get("keys").is_none(), "{value}");
    }

    #[test]
    fn a_published_meeting_is_read_from_the_repository_and_nothing_shows_twice() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        let drafts = unpublished_drafts();

        // Simulated publishing of the first meeting: its meeting.json and its topic land in the
        // repository, with the id the publisher gives the topic.
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, None)],
        );
        repo.save_topics(
            "NOMAD",
            &[Topic {
                id: "m-2026-11-06-i2".into(),
                text: "Battery supplier".into(),
                status: TopicStatus::Open,
                opened_in: "2026-11-06".into(),
                closed_in: None,
            }],
        )
        .unwrap();

        let b = with_local(lab.repos(), &drafts);
        let tasks = all_tasks(&b);
        let by_source: Vec<(&str, &str)> =
            tasks.iter().map(|t| (t.source, t.text.as_str())).collect();
        assert_eq!(b.open_count, 2, "{by_source:?}");
        assert!(by_source.contains(&("meeting", "Design the mount")));
        assert!(by_source.contains(&("draft", "Order the wheels")));
        let published = tasks.iter().find(|t| t.source == "meeting").unwrap();
        assert_eq!(published.id, "2026-11-06/i1");
        assert_eq!(published.keys, ["draft:m-2026-11-06/i1"]);
        assert_eq!(b.topics.len(), 1, "{:?}", b.topics);
        assert_eq!(b.topics[0].id, "m-2026-11-06-i2");
    }

    #[test]
    fn a_tick_made_on_a_draft_survives_publishing_and_the_issue() {
        let tick = store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: "draft:m-2026-11-06/i1".into(),
            done: true,
            closed_by_meeting: None,
            updated_unix_ms: 1,
        };
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        let drafts = unpublished_drafts();

        // Before publishing: the task is done under its draft key.
        let mut before = with_local(lab.repos(), &drafts);
        apply_task_completions(&mut before, std::slice::from_ref(&tick), None);
        assert_eq!(before.open_count, 1);
        assert_eq!(before.done.len(), 1);
        assert_eq!(before.done[0].id, "draft:m-2026-11-06/i1");

        // After publishing: the meeting task has another id but still carries the draft key.
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, None)],
        );
        let mut published = with_local(lab.repos(), &drafts);
        apply_task_completions(&mut published, std::slice::from_ref(&tick), None);
        assert_eq!(published.open_count, 1);
        assert_eq!(published.done.len(), 1);
        assert_eq!(published.done[0].id, "2026-11-06/i1");

        // After the issue exists: the issue takes the keys of the task it absorbed.
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, Some("#12"))],
        );
        cycle_store::IssueCache {
            repo: "owner/rover".into(),
            label: "cycle:NOMAD".into(),
            fetched_unix_ms: Some(1_794_000_000_000),
            closed: Vec::new(),
            closed_known: true,
            links: Vec::new(),
            issues: vec![cycle_store::OpenIssue {
                number: 12,
                title: "Design the mount".into(),
                assignee: None,
                url: None,
            }],
        }
        .save(&repo.issue_cache_path("NOMAD").unwrap())
        .unwrap();
        let mut issue = with_local(lab.repos(), &drafts);
        assert!(all_tasks(&issue).iter().any(|t| t.id == "#12"));
        apply_task_completions(&mut issue, &[tick], None);
        assert_eq!(issue.open_count, 1);
        assert_eq!(issue.done.len(), 1);
        assert_eq!(issue.done[0].id, "#12");
        assert!(issue.done[0]
            .keys
            .contains(&"draft:m-2026-11-06/i1".to_string()));
    }

    #[test]
    fn a_draft_task_of_a_closed_local_topic_is_done_and_the_closed_topic_is_not_listed() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let closing = fx::proposal("s1", "m-a-i1", ProposedStatus::Done, Decision::Approved);
        let mut linked = fx::task("i2", "Contact the supplier", Some("alex"), None);
        linked.relates_to = Some("m-a-i1".into());
        let drafts = vec![local_draft(
            "m-a",
            "2026-11-06",
            vec![fx::item("i1", ItemType::Topic, "Battery supplier"), linked],
            vec![closing],
        )];
        let b = with_local(lab.repos(), &drafts);
        assert!(b.topics.is_empty(), "{:?}", b.topics);
        assert_eq!(b.open_count, 0);
        assert_eq!(b.done.len(), 1);
        assert_eq!(b.done[0].id, "draft:m-a/i2");
    }

    fn untick(key: &str, at: i64) -> store::TaskCompletion {
        store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: key.into(),
            done: false,
            closed_by_meeting: None,
            updated_unix_ms: at,
        }
    }

    fn tick(key: &str, at: i64) -> store::TaskCompletion {
        store::TaskCompletion {
            done: true,
            ..untick(key, at)
        }
    }

    fn save_issue_12(repo: &Repo) {
        cycle_store::IssueCache {
            repo: "owner/rover".into(),
            label: "cycle:NOMAD".into(),
            fetched_unix_ms: Some(1_794_000_000_000),
            closed: Vec::new(),
            closed_known: true,
            links: Vec::new(),
            issues: vec![cycle_store::OpenIssue {
                number: 12,
                title: "Design the mount".into(),
                assignee: None,
                url: None,
            }],
        }
        .save(&repo.issue_cache_path("NOMAD").unwrap())
        .unwrap();
    }

    fn save_cache_for_relations(
        repo: &Repo,
        issues: Vec<cycle_store::OpenIssue>,
        closed: Vec<u64>,
        closed_known: bool,
        links: Vec<cycle_store::IssueLink>,
    ) {
        cycle_store::IssueCache {
            repo: "owner/rover".into(),
            label: "cycle:NOMAD".into(),
            fetched_unix_ms: Some(1_794_000_000_000),
            issues,
            closed,
            closed_known,
            links,
        }
        .save(&repo.issue_cache_path("NOMAD").unwrap())
        .unwrap();
    }

    fn open_issue(number: u64, title: &str) -> cycle_store::OpenIssue {
        cycle_store::OpenIssue {
            number,
            title: title.into(),
            assignee: None,
            url: None,
        }
    }

    #[test]
    fn an_old_cache_without_closed_issues_keeps_the_older_done_rule() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, Some("#12"))],
        );
        // Written before `closed` existed: no closed numbers, and #12 is not among the open ones.
        save_cache_for_relations(&repo, Vec::new(), Vec::new(), false, Vec::new());
        let old = briefing(lab.repos(), false);
        assert_eq!((old.open_count, old.done.len()), (0, 1), "{:?}", old.done);
        // The same cache after a fetch of all states that found no closed issues: #12 is unknown.
        save_cache_for_relations(&repo, Vec::new(), Vec::new(), true, Vec::new());
        let fresh = briefing(lab.repos(), false);
        assert_eq!((fresh.open_count, fresh.done.len()), (1, 0));
    }

    #[test]
    fn a_fresh_task_with_its_own_issue_is_not_closed_by_a_relation_to_a_closed_issue() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, None)],
        );
        write_meeting(
            &repo,
            "2026-11-13",
            &[("i1", "Mount follow-up", Some("alex"), None, Some("#1"))],
        );
        let links = vec![
            cycle_store::IssueLink {
                number: 1,
                meeting: "m-2026-11-06".into(),
                item: "i1".into(),
                open: false,
            },
            cycle_store::IssueLink {
                number: 2,
                meeting: "m-2026-11-13".into(),
                item: "i1".into(),
                open: true,
            },
        ];
        save_cache_for_relations(
            &repo,
            vec![open_issue(2, "Mount follow-up")],
            vec![1],
            true,
            links,
        );
        let b = briefing(lab.repos(), false);
        let open: Vec<&str> = all_tasks(&b).iter().map(|t| t.id.as_str()).collect();
        assert_eq!(open, ["#2"], "{open:?}");
        assert_eq!(b.done.len(), 1);
        assert_eq!(b.done[0].id, "2026-11-06/i1");
    }

    #[test]
    fn unticking_a_published_task_reopens_it_whatever_key_the_old_tick_has() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        let drafts = unpublished_drafts();

        // Published without an issue: ticked as a draft, unticked under the folder id.
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, None)],
        );
        let rows = [
            tick("draft:m-2026-11-06/i1", 10),
            untick("2026-11-06/i1", 20),
        ];
        let mut b = with_local(lab.repos(), &drafts);
        apply_task_completions(&mut b, &rows, None);
        assert_eq!((b.open_count, b.done.len()), (2, 0), "{:?}", b.done);

        // The newest row decides: ticked again later it is done.
        let rows = [
            tick("draft:m-2026-11-06/i1", 10),
            untick("2026-11-06/i1", 20),
            tick("2026-11-06/i1", 30),
        ];
        let mut b = with_local(lab.repos(), &drafts);
        apply_task_completions(&mut b, &rows, None);
        assert_eq!((b.open_count, b.done.len()), (1, 1));

        // Published as issue #12: unticked under `#12`, the issue is open.
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, Some("#12"))],
        );
        save_issue_12(&repo);
        let rows = [tick("draft:m-2026-11-06/i1", 10), untick("#12", 20)];
        let mut b = with_local(lab.repos(), &drafts);
        apply_task_completions(&mut b, &rows, None);
        assert!(b.done.is_empty(), "{:?}", b.done);
        assert!(all_tasks(&b).iter().any(|t| t.id == "#12"));
    }

    #[test]
    fn the_draft_of_a_meeting_moved_to_another_project_is_not_shown() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let mut moved = local_draft(
            "m-2026-11-06",
            "2026-11-06",
            vec![fx::task("i1", "Design the mount", Some("alex"), None)],
            vec![],
        );
        moved.cycle = "OTHER".into();
        let b = with_local(lab.repos(), &[moved]);
        assert_eq!(b.open_count, 0, "{:?}", b.groups);
    }

    #[test]
    fn a_new_task_is_not_hidden_by_a_done_task_with_the_same_words() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        // A published meeting has the task, and it is done (its topic was closed).
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, Some("t1"))],
        );
        repo.save_topics(
            "NOMAD",
            &[Topic {
                id: "t1".into(),
                text: "Mount".into(),
                status: TopicStatus::Closed,
                opened_in: "2026-11-01".into(),
                closed_in: Some("2026-11-06".into()),
            }],
        )
        .unwrap();
        let before = with_local(lab.repos(), &[]);
        assert_eq!((before.open_count, before.done.len()), (0, 1));

        // A later, unpublished meeting asks for the same again: it is a new task.
        let later = local_draft(
            "m-2026-11-20",
            "2026-11-20",
            vec![fx::task("i1", "Design the mount", Some("alex"), None)],
            vec![],
        );
        let b = with_local(lab.repos(), &[later]);
        assert_eq!(b.open_count, 1, "{:?}", b.groups);
        assert_eq!(all_tasks(&b)[0].id, "draft:m-2026-11-20/i1");
        assert_eq!(b.done.len(), 1);

        // The same task twice among the open ones is still listed once.
        let again = local_draft(
            "m-2026-11-27",
            "2026-11-27",
            vec![fx::task("i1", "Design the mount", Some("alex"), None)],
            vec![],
        );
        let b = with_local(
            lab.repos(),
            &[
                local_draft(
                    "m-2026-11-20",
                    "2026-11-20",
                    vec![fx::task("i1", "Design the mount", Some("alex"), None)],
                    vec![],
                ),
                again,
            ],
        );
        assert_eq!(b.open_count, 1, "{:?}", b.groups);
    }

    #[test]
    fn draft_files_are_read_only_when_needed_and_a_bad_one_is_a_warning() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        set_people(&repo);
        // `published` is in the repository already (folder 2026-11-06, meeting id m-2026-11-06).
        write_meeting(
            &repo,
            "2026-11-06",
            &[("i1", "Design the mount", Some("alex"), None, None)],
        );

        let dir = test_tmp::TestDir::new("briefing-drafts");
        let root = dir.path();
        let write = |meeting: &str, text: &str| {
            let work = root.join(meeting).join("work");
            std::fs::create_dir_all(&work).unwrap();
            std::fs::write(work.join("draft.json"), text).unwrap();
        };
        let json_of = |id: &str, task: &str| {
            serde_json::to_string(
                &local_draft(
                    id,
                    "2026-11-13",
                    vec![fx::task("i1", task, None, None)],
                    vec![],
                )
                .to_value(),
            )
            .unwrap()
        };
        write("good", &json_of("good", "Order the wheels"));
        write("broken", "{ nope");
        write("live", &json_of("live", "Never listed"));
        // The repository has this meeting: the file is not even read, so no warning.
        write("m-2026-11-06", "{ not read");
        // The file of another meeting under this folder.
        write("swapped", &json_of("somebody-else", "Wrong meeting"));
        std::fs::create_dir_all(root.join("nodraft")).unwrap();
        let meeting = |id: &str, state: store::MeetingState| store::Meeting {
            id: id.into(),
            title: id.into(),
            started_unix_ms: 1,
            duration_ms: None,
            state,
            dir: id.into(),
        };
        let meetings = [
            meeting("good", store::MeetingState::Stopped),
            meeting("broken", store::MeetingState::Stopped),
            meeting("live", store::MeetingState::Recording),
            meeting("m-2026-11-06", store::MeetingState::Stopped),
            meeting("swapped", store::MeetingState::Stopped),
            meeting("nodraft", store::MeetingState::Stopped),
        ];
        let files = local_draft_files(root, &meetings);
        let dirs: Vec<&str> = files.iter().map(|f| f.dir.as_str()).collect();
        assert_eq!(
            dirs,
            ["good", "broken", "m-2026-11-06", "swapped", "nodraft"],
            "a meeting in recording is left out; files are not looked for yet"
        );

        let repos = lab.repos();
        let b = build_briefing_with(
            &source_of(repos.to_vec()),
            repos,
            "NOMAD",
            false,
            NOW_MS,
            LocalDrafts::Files(&files),
        )
        .unwrap();
        let texts: Vec<&str> = all_tasks(&b).iter().map(|t| t.text.as_str()).collect();
        assert_eq!(b.open_count, 2, "{texts:?}");
        assert!(texts.contains(&"Design the mount"));
        assert!(texts.contains(&"Order the wheels"));
        let skipped: Vec<&String> = b
            .warnings
            .iter()
            .filter(|w| w.starts_with("skipped the local draft"))
            .collect();
        assert_eq!(skipped.len(), 2, "{:?}", b.warnings);
        assert!(skipped.iter().any(|w| w.contains("broken")));
        assert!(skipped.iter().any(|w| w.contains("swapped")));
    }

    #[test]
    fn skip_tasks_meetings_do_not_leak_tasks_into_the_briefing() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        set_people(&lab.repo());
        let dir = test_tmp::TestDir::new("briefing-skip-tasks");
        let root = dir.path();
        let json = serde_json::to_string(
            &local_draft(
                "quiet",
                "2026-11-13",
                vec![fx::task("i1", "Hidden task", None, None)],
                vec![],
            )
            .to_value(),
        )
        .unwrap();
        let work = root.join("quiet").join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("draft.json"), json).unwrap();
        let store = store::Store::open_in_memory().unwrap();
        let m = store::Meeting {
            id: "quiet".into(),
            title: "quiet".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: store::MeetingState::Stopped,
            dir: "quiet".into(),
        };
        store.create_meeting(&m).unwrap();
        let repos = lab.repos();
        let tasks_for = |files: &[LocalDraftFile]| {
            let b = build_briefing_with(
                &source_of(repos.to_vec()),
                repos,
                "NOMAD",
                false,
                NOW_MS,
                LocalDrafts::Files(files),
            )
            .unwrap();
            b.open_count
        };
        let mut files = local_draft_files(root, &[m]);
        mark_skip_tasks(&store, &mut files);
        assert_eq!(tasks_for(&files), 1, "tasks are listed without the flag");
        store.set_meeting_skip_tasks("quiet", true).unwrap();
        mark_skip_tasks(&store, &mut files);
        assert!(files[0].skip_tasks);
        assert_eq!(tasks_for(&files), 0, "NO TASKS meeting leaks no task");
    }

    fn topic_fixture(id: &str, text: &str) -> Topic {
        Topic {
            id: id.into(),
            text: text.into(),
            status: TopicStatus::Open,
            opened_in: "2026-11-06".into(),
            closed_in: None,
        }
    }

    #[test]
    fn addressed_topics_stay_closed_and_reopen_with_a_newer_row() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        repo.save_topics(
            "NOMAD",
            &[
                topic_fixture("t1", "Wheels"),
                topic_fixture("t2", "Antenna"),
            ],
        )
        .unwrap();
        let repos = lab.repos();
        let base =
            build_briefing(&source_of(repos.to_vec()), repos, "NOMAD", false, NOW_MS).unwrap();
        assert_eq!(base.topics.len(), 2);
        let row = |done: bool, ts: i64| store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: topic_key("t1"),
            done,
            closed_by_meeting: None,
            updated_unix_ms: ts,
        };
        let mut b = base.clone();
        apply_task_completions(&mut b, &[row(true, 10)], None);
        assert_eq!(
            b.topics.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["t2"]
        );
        let mut b = base;
        apply_task_completions(&mut b, &[row(true, 10), row(false, 20)], None);
        assert_eq!(b.topics.len(), 2);
    }

    #[test]
    fn covered_topics_are_closed_after_the_next_meeting_is_processed() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        repo.save_topics(
            "NOMAD",
            &[
                topic_fixture("t1", "Wheels"),
                topic_fixture("t2", "Antenna"),
            ],
        )
        .unwrap();
        let recordings = lab.dir.path().join("recordings");
        let write_draft = |id: &str, items: Vec<cycle_store::draft::Item>| {
            lab.store
                .create_meeting(&store::Meeting {
                    id: id.into(),
                    title: "Standup".into(),
                    started_unix_ms: 100,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            let work = recordings.join(id).join("work");
            std::fs::create_dir_all(&work).unwrap();
            let d = local_draft(id, "2026-11-20", items, vec![]);
            std::fs::write(
                work.join(queue::draft::DRAFT_FILE),
                serde_json::to_vec(&d.to_value()).unwrap(),
            )
            .unwrap();
        };
        let mut linked = fx::task("i1", "Order 20 cm wheels", Some("alex"), None);
        linked.relates_to = Some("t1".into());
        linked.item_type = cycle_store::draft::ItemType::Decision;
        write_draft("m-2026-11-20", vec![linked]);

        let closed = auto_close_covered_topics_with(
            &lab.store,
            lab.repos(),
            &recordings,
            "m-2026-11-20",
            500,
        )
        .unwrap();
        assert_eq!(closed, ["t1"]);
        let rows = lab.store.list_task_completion_rows("NOMAD").unwrap();
        assert!(rows.iter().any(|r| r.task_key == "topic:t1" && r.done));
        assert!(!rows.iter().any(|r| r.task_key == "topic:t2"));

        // Unknown meeting or missing draft file: unchanged.
        assert!(
            auto_close_covered_topics_with(&lab.store, lab.repos(), &recordings, "nope", 1)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn apply_task_completions_prefers_current_task_id_on_equal_timestamps() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        let published = repo.meetings_dir("NOMAD").unwrap().join("2026-11-06");
        std::fs::create_dir_all(&published).unwrap();
        let d = local_draft(
            "m-2026-11-06",
            "2026-11-06",
            vec![fx::task("i1", "Design the mount", Some("alex"), None)],
            vec![],
        );
        std::fs::write(
            published.join("meeting.json"),
            serde_json::to_vec(&d.to_value()).unwrap(),
        )
        .unwrap();

        let repos = lab.repos();
        let base =
            build_briefing(&source_of(repos.to_vec()), repos, "NOMAD", false, NOW_MS).unwrap();
        let task_id = "2026-11-06/i1";
        let alias = "draft:m-2026-11-06/i1";
        let row = |key: &str, done: bool| store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: key.into(),
            done,
            closed_by_meeting: None,
            updated_unix_ms: 500,
        };

        // Equal timestamps: task.id (open) beats alias (done), regardless of slice order.
        let mut b1 = base.clone();
        apply_task_completions(&mut b1, &[row(task_id, false), row(alias, true)], None);
        assert_eq!(b1.open_count, 1);
        assert!(b1.done.is_empty());

        let mut b2 = base.clone();
        apply_task_completions(&mut b2, &[row(alias, true), row(task_id, false)], None);
        assert_eq!(b2.open_count, 1);
        assert!(b2.done.is_empty());

        // Equal timestamps: task.id (done) beats alias (open), regardless of slice order.
        let mut b3 = base.clone();
        apply_task_completions(&mut b3, &[row(alias, false), row(task_id, true)], None);
        assert_eq!(b3.open_count, 0);
        assert_eq!(b3.done.len(), 1);
        assert_eq!(b3.done[0].id, task_id);

        let mut b4 = base;
        apply_task_completions(&mut b4, &[row(task_id, true), row(alias, false)], None);
        assert_eq!(b4.open_count, 0);
        assert_eq!(b4.done.len(), 1);
        assert_eq!(b4.done[0].id, task_id);
    }
}
