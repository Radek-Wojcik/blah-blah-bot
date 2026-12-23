//! The briefing source of Stage 5: the tasks of a cycle as the read-back of its GitHub issues
//! has them, kept together with the task items of the meetings and the topics of the clone.
//!
//! Open and done issues come from [`tasks_of`] (the issue cache next to the clone). A task item
//! of a meeting that was made an issue is the same task as the issue: it is found by the number
//! it points to (`relates_to`) or by the marker link of the cache (meeting and item), and shown
//! once. When the repository is not linked to GitHub or its issues were never read,
//! [`CycleStoreSource`] answers instead.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use cycle_store::issues::{IssueCache, IssueLink, OpenIssue};
use cycle_store::time::format_utc_date;
use cycle_store::{
    meeting_tasks, merge_tasks_with_closed, Draft, MergedTasks, TaskItem, TaskOrigin, Topic,
};
use publishers::http::HttpClient;

use super::{oldest, BriefingSource, CycleStoreSource, SourceRefresh, TaskFeed, TopicFeed};
use crate::cycles::{self, Located};
use crate::ipc::IpcResult;
use crate::issue_sync::refresh_cycle_issues;
use crate::publishing::{tasks_of, CycleTasksDto};
use crate::secrets::SecretStore;
use crate::settings::CycleRepoSetting;

/// The default source of the briefing. The network and the credential store are parameters, so
/// that tests use a fake GitHub and an in-memory store.
pub struct PublishingSource {
    fallback: CycleStoreSource,
    secrets: Arc<dyn SecretStore + Send + Sync>,
    client: Box<dyn Fn() -> HttpClient + Send + Sync>,
}

impl PublishingSource {
    pub fn new(
        repos: impl Fn() -> Vec<CycleRepoSetting> + Send + Sync + 'static,
        secrets: Arc<dyn SecretStore + Send + Sync>,
        client: impl Fn() -> HttpClient + Send + Sync + 'static,
    ) -> Self {
        Self {
            fallback: CycleStoreSource::new(repos),
            secrets,
            client: Box::new(client),
        }
    }
}

/// The folder of each meeting of `dir`, by meeting id (the id a marker link carries).
fn folders_by_meeting_id(dir: &Path) -> HashMap<String, String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashMap::new();
    };
    let mut found = HashMap::new();
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path().join("meeting.json")) else {
            continue;
        };
        if let Ok(draft) = Draft::from_json_str(&text) {
            let folder = entry.file_name().to_string_lossy().into_owned();
            found.entry(draft.meeting_id).or_insert(folder);
        }
    }
    found
}

/// Puts the read-back of the issues and the task items of the meetings together.
///
/// * An open issue is a task. A meeting task that is the same task (it points to the issue, or
///   the cache links the issue to its item) is not listed again and lends its due date to the
///   issue, which carries none.
/// * A closed issue is done: with the text of the meeting task when there is one, with the
///   title the read-back found otherwise.
/// * Meeting tasks without an issue stay as they are (open, or done through a closed topic).
///
/// `folders` maps a meeting id to the folder of its meeting.
fn merge(
    dto: &CycleTasksDto,
    links: &[IssueLink],
    folders: &HashMap<String, String>,
    mut meeting: Vec<TaskItem>,
    topics: &[Topic],
) -> MergedTasks {
    let issues: Vec<OpenIssue> = dto
        .open
        .iter()
        .map(|t| OpenIssue {
            number: t.number,
            title: t.title.clone(),
            assignee: t.assignee.clone(),
            url: t.url.clone(),
        })
        .collect();
    let open: HashSet<u64> = issues.iter().map(|i| i.number).collect();
    let closed: HashSet<u64> = dto.done.iter().map(|d| d.number).collect();

    // The issue an item was made into, by its marker. A link that says "open" for an issue the
    // list does not hold (beyond the pages that were read) proves nothing: the task stays open.
    // A new meeting task whose `relates_to` merely references a closed issue from another meeting
    // (or an issue not known to be closed) must stay open rather than inheriting that closed state.
    for task in &mut meeting {
        let folder_and_item = task.meeting.as_deref().and_then(|folder| {
            let item = task
                .id
                .strip_prefix(folder)
                .and_then(|rest| rest.strip_prefix('/'))?;
            Some((folder, item))
        });
        let Some((folder, item)) = folder_and_item else {
            // Not a meeting task of a known folder: keep only a reference that is not known to be stale.
            if let Some(n) = task.issue {
                if !open.contains(&n) && !closed.contains(&n) {
                    task.issue = None;
                }
            }
            continue;
        };
        // The task's own marker link always wins over a `relates_to` reference.
        let own = links.iter().find(|l| {
            l.item == item && folders.get(&l.meeting).map(String::as_str) == Some(folder)
        });
        if let Some(l) = own {
            task.issue = (!l.open || open.contains(&l.number) || closed.contains(&l.number))
                .then_some(l.number);
            continue;
        }
        // No own link: a reference to an issue another meeting made (open or closed) is only a
        // relation. It must neither absorb this task into that issue nor close it.
        if let Some(n) = task.issue {
            let owned_by_other = links.iter().any(|l| l.number == n);
            if owned_by_other || (!open.contains(&n) && !closed.contains(&n)) {
                task.issue = None;
            }
        }
    }

    let mut merged = merge_tasks_with_closed(&issues, Some(&closed), meeting, topics);
    let covered: HashSet<u64> = merged.done.iter().filter_map(|t| t.issue).collect();
    for closed in dto.done.iter().filter(|d| !covered.contains(&d.number)) {
        // Carry draft and folder aliases from matching marker links so ticks recorded under
        // those keys still match the synthesized closed issue.
        let mut aliases = Vec::new();
        for link in links.iter().filter(|l| l.number == closed.number) {
            let dk = cycle_store::draft_key(&link.meeting, &link.item);
            if !aliases.contains(&dk) {
                aliases.push(dk);
            }
            if let Some(folder) = folders.get(&link.meeting) {
                let fk = format!("{folder}/{}", link.item);
                if !aliases.contains(&fk) {
                    aliases.push(fk);
                }
            }
        }
        let meeting_folder = closed
            .meeting
            .as_ref()
            .or_else(|| {
                links
                    .iter()
                    .find(|l| l.number == closed.number)
                    .map(|l| &l.meeting)
            })
            .and_then(|id| folders.get(id).cloned());
        merged.done.push(TaskItem {
            id: format!("#{}", closed.number),
            aliases,
            text: closed.title.clone(),
            origin: TaskOrigin::Issue,
            github: closed.assignee.clone(),
            participant: None,
            assignee_name: None,
            due: None,
            issue: Some(closed.number),
            relates_to: None,
            url: closed.url.clone(),
            meeting: meeting_folder,
        });
    }
    merged
}

impl BriefingSource for PublishingSource {
    fn tasks(&self, cycle_id: &str) -> IpcResult<TaskFeed> {
        // The Inbox never reads GitHub, even when its repository is linked to one.
        if cycle_store::is_inbox(cycle_id) {
            return self.fallback.tasks(cycle_id);
        }
        let located = self.fallback.locate(cycle_id)?;
        let dto = tasks_of(&located, cycle_id)?;
        // Not on GitHub, or the issues were never read: the cycle files are all there is.
        let (Some(_), Some(issues_as_of)) = (&dto.repo, &dto.as_of) else {
            return self.fallback.tasks(cycle_id);
        };
        let repo = &located.repo;
        let meetings = match located
            .entry
            .cycle
            .as_ref()
            .and_then(|c| c.targets.github.as_ref())
        {
            Some(g) => repo.meetings_dir_at(&g.path, cycle_id)?,
            None => repo.meetings_dir(cycle_id)?,
        };
        let (meeting, mut warnings) = meeting_tasks(&meetings);
        let topics = repo.load_topics(cycle_id).unwrap_or_else(|e| {
            warnings.push(format!("topics.yaml could not be read: {e}"));
            Vec::new()
        });
        let cache = IssueCache::load(&repo.issue_cache_path(cycle_id)?);
        let folders = if cache.links.is_empty() {
            HashMap::new()
        } else {
            folders_by_meeting_id(&meetings)
        };
        let mut merged = merge(&dto, &cache.links, &folders, meeting, &topics);
        cache.apply_dues(&mut merged.open);
        cache.apply_dues(&mut merged.done);
        let state = cycles::repo_dto(&located.setting);
        Ok(TaskFeed {
            open: merged.open,
            done: merged.done,
            as_of: oldest(state.state_as_of, Some(issues_as_of.clone())),
            // The issues come from the cache; a successful refresh just before says otherwise
            // (the briefing knows that, see `SourceRefresh`).
            from_cache: true,
            warnings,
        })
    }

    fn topics(&self, cycle_id: &str) -> IpcResult<TopicFeed> {
        self.fallback.topics(cycle_id)
    }

    fn refresh(&self, located: &Located, cycle_id: &str) -> Option<SourceRefresh> {
        if cycle_store::is_inbox(cycle_id) {
            return None;
        }
        let list = refresh_cycle_issues(
            self.secrets.as_ref(),
            &located.setting,
            &located.repo,
            cycle_id,
            (self.client)(),
        )?;
        if let Some(why) = &list.error {
            tracing::warn!(
                cycle = cycle_id,
                %why,
                as_of = ?list.as_of_unix_ms.map(format_utc_date),
                "issues not refreshed for the briefing, using the last known state"
            );
        }
        Some(SourceRefresh { error: list.error })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use publishers::github::{Github, IssueSpec, RepoRef};
    use publishers::testing::{FakeGithub, Visibility};
    use serde_json::json;

    use super::*;
    use crate::briefing::{build_briefing, Briefing};
    use crate::cycles::tests::Lab;
    use crate::publish_secrets::{set_github_repo, set_github_token};
    use crate::publishing::TaskDto;
    use crate::secrets::MemorySecrets;

    /// 2026-11-13 12:00 UTC.
    const NOW_MS: u64 = 1_794_571_200_000;
    const REPO: &str = "owner/rover";
    const TOKEN: &str = "ghp_MockTokenValue0123456789";
    const MEETING_ID: &str = "20261106-100000";

    fn task(number: u64, title: &str, assignee: Option<&str>) -> TaskDto {
        TaskDto {
            number,
            title: title.into(),
            assignee: assignee.map(String::from),
            url: Some(format!("https://example.invalid/issues/{number}")),
            meeting: None,
            archived: false,
        }
    }

    fn dto(open: Vec<TaskDto>, done: Vec<TaskDto>) -> CycleTasksDto {
        CycleTasksDto {
            cycle_id: "NOMAD".into(),
            repo: Some(REPO.into()),
            as_of: Some("2026-11-06".into()),
            open,
            done,
        }
    }

    fn meeting_item(folder: &str, item: &str, text: &str, relates: Option<&str>) -> TaskItem {
        TaskItem {
            id: format!("{folder}/{item}"),
            aliases: Vec::new(),
            text: text.into(),
            origin: TaskOrigin::Meeting,
            github: None,
            participant: Some("alex".into()),
            assignee_name: None,
            due: Some("2026-11-20".into()),
            issue: relates.and_then(cycle_store::issue_number),
            relates_to: relates.map(String::from),
            url: None,
            meeting: Some(folder.into()),
        }
    }

    fn link(number: u64, item: &str, open: bool) -> IssueLink {
        IssueLink {
            number,
            meeting: MEETING_ID.into(),
            item: item.into(),
            open,
        }
    }

    fn folders() -> HashMap<String, String> {
        HashMap::from([(MEETING_ID.to_string(), "2026-11-06".to_string())])
    }

    #[test]
    fn open_and_done_issues_become_tasks_with_login_link_and_meeting() {
        let mut closed = task(5, "Design the mount", None);
        closed.meeting = Some(MEETING_ID.into());
        let d = dto(
            vec![task(7, "Order the wheels", Some("sam-gh"))],
            vec![closed, task(6, "Issue #6", None)],
        );
        let m = merge(&d, &[], &folders(), Vec::new(), &[]);
        assert_eq!(m.open.len(), 1);
        let t = &m.open[0];
        assert_eq!(t.id, "#7");
        assert_eq!(t.origin, TaskOrigin::Issue);
        assert_eq!(t.github.as_deref(), Some("sam-gh"));
        assert_eq!(t.url.as_deref(), Some("https://example.invalid/issues/7"));
        let done: Vec<_> = m
            .done
            .iter()
            .map(|t| (t.id.as_str(), t.text.as_str()))
            .collect();
        assert_eq!(done, [("#5", "Design the mount"), ("#6", "Issue #6")]);
        // The meeting id of a done issue is shown as the folder of the meeting.
        assert_eq!(m.done[0].meeting.as_deref(), Some("2026-11-06"));
        assert_eq!(m.done[1].meeting, None);
    }

    #[test]
    fn a_meeting_task_that_became_an_issue_is_shown_once() {
        let d = dto(
            vec![
                task(7, "Order the wheels", None),
                task(8, "Check the wiring", None),
            ],
            vec![task(5, "Design the mount", None)],
        );
        let meeting = vec![
            // Points to the open issue by number.
            meeting_item("2026-11-06", "i1", "Order the wheels", Some("#7")),
            // Found by the marker link of its issue (no pointer in the file).
            meeting_item("2026-11-06", "i2", "Check the wiring", None),
            // The issue is closed: done, with the text of the meeting, and once.
            meeting_item("2026-11-06", "i3", "Design the mount", None),
            // No issue at all: stays an open meeting task.
            meeting_item("2026-11-06", "i4", "Write the test plan", None),
        ];
        let links = [link(8, "i2", true), link(5, "i3", false)];
        let m = merge(&d, &links, &folders(), meeting, &[]);

        let open: Vec<_> = m.open.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(open, ["#7", "#8", "2026-11-06/i4"], "{:?}", m.open);
        // The issues carry no due date: the meeting lends its own.
        assert_eq!(m.open[0].due.as_deref(), Some("2026-11-20"));
        assert_eq!(m.open[1].due.as_deref(), Some("2026-11-20"));
        assert_eq!(m.open[1].meeting.as_deref(), Some("2026-11-06"));
        let done: Vec<_> = m.done.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(done, ["2026-11-06/i3"], "closed #5 is not listed twice");
        assert_eq!(m.done[0].issue, Some(5));
    }

    #[test]
    fn an_issue_found_by_its_marker_link_keeps_the_keys_of_its_meeting_task() {
        let d = dto(vec![task(8, "Check the wiring", None)], Vec::new());
        let mut item = meeting_item("2026-11-06", "i2", "Check the wiring", None);
        item.aliases = vec![format!("draft:{MEETING_ID}/i2")];
        let m = merge(&d, &[link(8, "i2", true)], &folders(), vec![item], &[]);
        assert_eq!(m.open.len(), 1, "{:?}", m.open);
        let t = &m.open[0];
        assert_eq!(t.id, "#8");
        // A tick made on the draft, or on the folder id, still finds the issue.
        assert!(t.aliases.contains(&format!("draft:{MEETING_ID}/i2")));
        assert!(t.aliases.contains(&"2026-11-06/i2".to_string()));
    }

    #[test]
    fn a_link_of_another_meeting_or_an_unlisted_open_issue_does_not_close_a_task() {
        let d = dto(Vec::new(), Vec::new());
        let meeting = vec![
            meeting_item("2026-11-06", "i1", "Order the wheels", None),
            meeting_item("2026-11-13", "i1", "Check the wiring", None),
        ];
        // Same item id in two meetings: only the meeting of the link counts. And the issue of
        // the link is open but beyond the pages that were read, so it proves nothing.
        let links = [link(9, "i1", true)];
        let m = merge(&d, &links, &folders(), meeting, &[]);
        assert_eq!(m.open.len(), 2);
        assert!(m.done.is_empty());
    }

    // ----- the whole briefing against a fake GitHub ------------------------------------------

    fn client() -> HttpClient {
        HttpClient::with_timeouts(Duration::from_secs(2), Duration::from_secs(5))
    }

    fn source(store: Arc<MemorySecrets>, repos: Vec<CycleRepoSetting>) -> PublishingSource {
        PublishingSource::new(move || repos.clone(), store, client)
    }

    fn linked(gh: &FakeGithub) -> Lab {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        let id = lab.settings.cycle_repos[0].id.clone();
        set_github_repo(
            &mut lab.settings.cycle_repos,
            &id,
            Some(REPO),
            Some(&gh.api_base()),
        )
        .unwrap();
        let mut cycle = lab.repo().load_cycle("NOMAD").unwrap();
        cycle.participants = vec![cycle_store::Participant {
            id: "sam".into(),
            name: "Sam Sample".into(),
            github: Some("sam-sample".into()),
            discord: None,
        }];
        lab.repo().save_cycle(&cycle).unwrap();
        lab
    }

    /// One meeting with two task items, in a folder of the clone.
    fn write_meeting(lab: &Lab) {
        let items: Vec<_> = [("i1", "Write the test plan"), ("i2", "Order the battery")]
            .iter()
            .map(|(id, text)| {
                json!({
                    "id": id, "type": "task", "text": text, "assignee": "sam", "due": "2026-11-20",
                    "certainty": {"assignee": "stated", "due": "stated"},
                    "section": null, "relates_to": null, "source": null, "edited": false
                })
            })
            .collect();
        let doc = json!({
            "version": 1, "meeting_id": MEETING_ID, "cycle": "NOMAD", "date": "2026-11-06",
            "language": "en", "mode": "fixed", "template": null, "meeting_type": null,
            "sections": [], "summary": "", "items": items, "warnings": []
        });
        let dir = lab.repo().meetings_dir("NOMAD").unwrap().join("2026-11-06");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("meeting.json"), doc.to_string()).unwrap();
    }

    /// An issue made from an item of the meeting, as the publisher makes it.
    fn publish(api: &Github, item: &str, assignee: Option<&str>) -> u64 {
        api.publish_issue(
            &RepoRef::parse(REPO).unwrap(),
            &IssueSpec {
                cycle_id: "NOMAD".into(),
                meeting_id: MEETING_ID.into(),
                item_id: item.into(),
                title: format!("Task {item}"),
                assignee: assignee.map(String::from),
                assignees: Vec::new(),
                due: None,
                meeting_date: "2026-11-06".into(),
                report_url: None,
                transcript_url: None,
                transcript_anchor: None,
                time_ms: None,
                quote: None,
                details: None,
            },
            false,
        )
        .unwrap()
        .number
    }

    fn briefing(src: &PublishingSource, lab: &Lab, refresh: bool) -> Briefing {
        build_briefing(src, lab.repos(), "NOMAD", refresh, NOW_MS).unwrap()
    }

    #[test]
    fn refreshing_reads_the_issues_and_losing_the_network_keeps_the_state_with_its_date() {
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Private);
        gh.require_token(TOKEN);
        let lab = linked(&gh);
        write_meeting(&lab);
        let store = Arc::new(MemorySecrets::default());
        set_github_token(store.as_ref(), Some(&gh.api_base()), TOKEN).unwrap();
        let api = Github::with_client(client(), &gh.api_base(), TOKEN).unwrap();
        let open_issue = publish(&api, "i1", Some("sam-sample"));
        let closed_issue = publish(&api, "i2", None);
        gh.close_issue(REPO, closed_issue);
        gh.add_issue(REPO, "By hand", &[]);
        let src = source(store, lab.repos().to_vec());

        // Nothing was read yet: the briefing is the one of the cycle files, and says nothing
        // about closed issues.
        let before = briefing(&src, &lab, false);
        assert_eq!(before.open_count, 2, "both meeting tasks are open");
        assert!(before.done.is_empty() && !before.from_cache);

        // Refreshing reads the issues: the meeting task of the open issue is the issue, the
        // task of the closed one is done, and what was made by hand is there too.
        let fresh = briefing(&src, &lab, true);
        assert!(
            !fresh.from_cache && !fresh.offline && fresh.error.is_none(),
            "{fresh:?}"
        );
        assert!(fresh.has_remote, "the repository is on GitHub");
        assert_eq!(fresh.open_count, 2, "{:?}", fresh.groups);
        let sam = fresh
            .groups
            .iter()
            .find(|g| g.name == "Sam Sample")
            .unwrap();
        assert_eq!(sam.tasks.len(), 1, "{:?}", sam.tasks);
        assert_eq!(sam.tasks[0].id, format!("#{open_issue}"));
        assert_eq!(sam.tasks[0].source, "issue");
        assert_eq!(sam.tasks[0].due.as_deref(), Some("2026-11-20"));
        assert_eq!(sam.tasks[0].meeting.as_deref(), Some("2026-11-06"));
        assert!(fresh
            .groups
            .iter()
            .any(|g| g.tasks.iter().any(|t| t.text == "By hand")));
        assert_eq!(fresh.done.len(), 1);
        assert_eq!(fresh.done[0].text, "Order the battery");
        assert_eq!(fresh.done[0].issue, Some(closed_issue));
        assert!(fresh.state_as_of.is_some());

        // Without refresh the same cache answers and says it is a cache.
        let plain = briefing(&src, &lab, false);
        assert!(plain.from_cache && !plain.offline && plain.error.is_none());
        assert_eq!((plain.open_count, plain.done.len()), (2, 1));

        // The network is gone: the last state shows, with its date and the reason, and
        // without the token.
        gh.go_offline();
        let stale = briefing(&src, &lab, true);
        assert!(stale.from_cache && stale.offline, "{stale:?}");
        let why = stale.error.clone().expect("the reason");
        assert!(!why.is_empty() && !why.contains(TOKEN), "{why}");
        assert_eq!((stale.open_count, stale.done.len()), (2, 1));
        assert_eq!(stale.state_as_of, fresh.state_as_of);
        assert!(stale.pull.is_none(), "a local repository is not pulled");

        // And back: the next refresh is fresh again.
        gh.go_online();
        let back = briefing(&src, &lab, true);
        assert!(!back.from_cache && !back.offline && back.error.is_none());
    }

    #[test]
    fn the_due_date_of_an_issue_wins_over_an_outdated_meeting_json() {
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Private);
        gh.require_token(TOKEN);
        let lab = linked(&gh);
        // The meeting says 2026-11-20: a file edited by hand is not overwritten by later
        // updates, which still move the `Due:` line of the issue.
        write_meeting(&lab);
        let store = Arc::new(MemorySecrets::default());
        set_github_token(store.as_ref(), Some(&gh.api_base()), TOKEN).unwrap();
        for (item, title) in [("i1", "Task i1"), ("i2", "Task i2")] {
            let body = format!(
                "Due: 2027-01-06\n\nDue: 2027-02-01\r\n\r\n> Due: 2028-01-01\n\n\
                 <!-- bbb:v1 cycle=NOMAD meeting={MEETING_ID} item={item} -->\n"
            );
            gh.add_issue_with_body(REPO, title, &body, &[]);
        }
        gh.close_issue(REPO, 2);
        let src = source(store, lab.repos().to_vec());

        let b = briefing(&src, &lab, true);
        let open: Vec<_> = b.groups.iter().flat_map(|g| &g.tasks).collect();
        assert_eq!(open.len(), 1, "{open:?}");
        assert_eq!(open[0].issue, Some(1));
        assert_eq!(open[0].due.as_deref(), Some("2027-02-01"));
        assert_eq!(b.done.len(), 1);
        assert_eq!(b.done[0].due.as_deref(), Some("2027-02-01"));
    }

    #[test]
    fn a_repository_without_github_or_without_read_issues_uses_the_cycle_files() {
        // Not linked to GitHub: the old source answers, refresh or not.
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        write_meeting(&lab);
        let store = Arc::new(MemorySecrets::default());
        let src = source(store.clone(), lab.repos().to_vec());
        for refresh in [false, true] {
            let b = briefing(&src, &lab, refresh);
            assert_eq!(b.open_count, 2);
            assert!(!b.from_cache && !b.offline && b.error.is_none());
            assert!(!b.has_remote);
        }

        // Linked, but the network is down and nothing was ever cached: the cycle files, with
        // the reason, and no invented "closed" state.
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Public);
        let lab = linked(&gh);
        write_meeting(&lab);
        gh.go_offline();
        let src = source(store, lab.repos().to_vec());
        let b = briefing(&src, &lab, true);
        assert_eq!(b.open_count, 2);
        assert!(b.done.is_empty());
        assert!(b.offline && b.from_cache && b.error.is_some(), "{b:?}");
    }

    #[test]
    fn the_topics_come_from_the_cycle_store() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.repo()
            .save_topics(
                "NOMAD",
                &[Topic {
                    id: "t-1".into(),
                    text: "Decide the wheel size".into(),
                    status: cycle_store::TopicStatus::Open,
                    opened_in: "2026-11-06".into(),
                    closed_in: None,
                }],
            )
            .unwrap();
        let src = source(Arc::new(MemorySecrets::default()), lab.repos().to_vec());
        let b = briefing(&src, &lab, false);
        assert_eq!(b.topics.len(), 1);
        assert_eq!(b.topics[0].id, "t-1");
    }

    #[test]
    fn new_meeting_task_relating_to_closed_issue_from_earlier_meeting_stays_open() {
        let d = dto(Vec::new(), vec![task(1, "Old task", None)]);
        let links = [link(1, "i1", false)];
        let mut f = folders();
        f.insert("20261210-120000".into(), "2026-12-10-2".into());
        let meeting = vec![
            meeting_item("2026-12-10-2", "i1", "Fresh follow-up task", Some("#1")),
            meeting_item("2026-11-06", "i1", "Old task", None),
        ];
        let m = merge(&d, &links, &f, meeting, &[]);
        let open_ids: Vec<&str> = m.open.iter().map(|t| t.id.as_str()).collect();
        let done_ids: Vec<&str> = m.done.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            open_ids,
            ["2026-12-10-2/i1"],
            "fresh task must remain open, not inherit closed #1"
        );
        assert_eq!(done_ids, ["2026-11-06/i1"]);
    }

    fn two_meeting_folders() -> HashMap<String, String> {
        let mut f = folders();
        f.insert("20261210-120000".into(), "2026-12-10-2".into());
        f
    }

    fn second_meeting_link(number: u64, item: &str, open: bool) -> IssueLink {
        IssueLink {
            number,
            meeting: "20261210-120000".into(),
            item: item.into(),
            open,
        }
    }

    #[test]
    fn a_task_with_its_own_issue_and_a_relation_to_a_closed_one_is_listed_once() {
        // #1 (meeting 1) is closed; the fresh task of meeting 2 relates to it and has its own #2.
        let d = dto(
            vec![task(2, "Follow-up", None)],
            vec![task(1, "Old task", None)],
        );
        let links = [link(1, "i1", false), second_meeting_link(2, "i1", true)];
        let meeting = vec![
            meeting_item("2026-12-10-2", "i1", "Follow-up", Some("#1")),
            meeting_item("2026-11-06", "i1", "Old task", None),
        ];
        let m = merge(&d, &links, &two_meeting_folders(), meeting, &[]);
        let open_ids: Vec<&str> = m.open.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            open_ids,
            ["#2"],
            "no standalone duplicate of the fresh task"
        );
        assert_eq!(m.done.len(), 1);
        assert_eq!(m.done[0].issue, Some(1));
        assert!(m.open[0].aliases.contains(&"2026-12-10-2/i1".to_string()));
    }

    #[test]
    fn a_relation_to_an_open_issue_of_another_meeting_does_not_absorb_the_task() {
        let d = dto(vec![task(1, "Old task", None)], Vec::new());
        let links = [link(1, "i1", true)];
        let meeting = vec![
            meeting_item("2026-12-10-2", "i1", "Fresh task", Some("#1")),
            meeting_item("2026-11-06", "i1", "Old task", None),
        ];
        let m = merge(&d, &links, &two_meeting_folders(), meeting, &[]);
        let open: Vec<&str> = m.open.iter().map(|t| t.id.as_str()).collect();
        assert!(open.contains(&"2026-12-10-2/i1"), "{open:?}");
        let issue = m.open.iter().find(|t| t.id == "#1").expect("issue #1");
        assert!(
            !issue.aliases.contains(&"2026-12-10-2/i1".to_string()),
            "marking the fresh task done must not close #1"
        );
    }

    #[test]
    fn closed_github_issue_ticked_under_issue_key_is_archived_after_next_meeting() {
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Private);
        gh.require_token(TOKEN);
        let lab = linked(&gh);
        write_meeting(&lab);
        let secrets = Arc::new(MemorySecrets::default());
        set_github_token(secrets.as_ref(), Some(&gh.api_base()), TOKEN).unwrap();
        let api = Github::with_client(client(), &gh.api_base(), TOKEN).unwrap();
        let _open_issue = publish(&api, "i1", Some("sam-sample"));
        let closed_issue = publish(&api, "i2", None);
        gh.close_issue(REPO, closed_issue);
        let src = source(secrets, lab.repos().to_vec());

        // User ticked the issue locally under `#<number>` before the next meeting started.
        const T_CLOSE: i64 = 1_794_000_000_000;
        const T_REC2: i64 = 1_794_500_000_000;
        lab.store
            .set_task_done("NOMAD", &format!("#{closed_issue}"), true, None, T_CLOSE)
            .unwrap();

        let mut b = briefing(&src, &lab, true);
        assert_eq!(b.open_count, 1);
        assert_eq!(b.done.len(), 1);
        assert_eq!(b.done[0].id, "2026-11-06/i2");
        assert_eq!(b.done[0].issue, Some(closed_issue));
        assert!(
            b.done[0].keys.contains(&format!("#{closed_issue}")),
            "closed meeting task should carry #N key: {:?}",
            b.done[0].keys
        );

        let rows = lab.store.list_task_completion_rows("NOMAD").unwrap();
        crate::briefing::apply_task_completions(&mut b, &rows, Some(T_REC2));
        assert!(
            b.done[0].archived,
            "tick stored under #N before T_REC2 must archive the closed meeting task"
        );
    }

    #[test]
    fn synthesized_closed_issue_carries_draft_and_folder_aliases_from_links() {
        let d = dto(Vec::new(), vec![task(5, "Design the mount", None)]);
        let links = [link(5, "i3", false)];
        let m = merge(&d, &links, &folders(), Vec::new(), &[]);
        assert_eq!(m.done.len(), 1);
        assert_eq!(m.done[0].id, "#5");
        assert!(
            m.done[0]
                .aliases
                .contains(&format!("draft:{MEETING_ID}/i3")),
            "{:?}",
            m.done[0].aliases
        );
        assert!(
            m.done[0].aliases.contains(&"2026-11-06/i3".to_string()),
            "{:?}",
            m.done[0].aliases
        );
        assert_eq!(m.done[0].meeting.as_deref(), Some("2026-11-06"));
    }
}
