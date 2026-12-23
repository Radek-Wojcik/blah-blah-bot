//! The whole publishing loop on a demo-like cycle, against a bare Git remote, a fake GitHub
//! and a fake Discord webhook: approve status changes, publish to every target, check what
//! the remote, the issues and the channel hold, close an issue and see it done in the next
//! briefing. No real host, token, repository or webhook is involved.

use std::collections::BTreeMap;

use cycle_store::issues::MAX_PAGES;
use cycle_store::{
    apply_fetch, build_context, ContextRequest, Decision, Draft, ItemType, ProposedStatus,
    PublishMode, Repo, TopicStatus,
};
use publishers::flow;
use publishers::github::{Github, RepoRef};
use publishers::outbox::Env;
use publishers::rules::{PublishTarget, Trigger};
use publishers::testing::fixtures::{item, proposal, task};
use publishers::testing::lab::{git, lab_draft, Lab, LabOptions, MEETING, REPO, TOKEN};
use publishers::testing::server::{Fault, Reply};
use serde_json::Value;
use store::OpState;

const BOTH: [PublishTarget; 2] = [PublishTarget::Github, PublishTarget::Discord];

fn anchors() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("i1".to_string(), "t-00-12-25".to_string()),
        ("s1".to_string(), "t-00-15-00".to_string()),
    ])
}

/// The meeting of the demo: two tasks, a decision, a new topic and a note, and three status
/// changes the model proposed, decided by the user.
fn demo_draft(lab: &Lab) -> (Draft, u64, u64) {
    let finished = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let untouched = lab.github.add_issue(REPO, "Order the antenna", &[]);
    let mut approved = proposal(
        "s1",
        &format!("#{finished}"),
        ProposedStatus::Done,
        Decision::Approved,
    );
    approved.comment = Some("The camera is mounted, tested on Friday.".into());
    let rejected = proposal(
        "s2",
        &format!("#{untouched}"),
        ProposedStatus::Done,
        Decision::Rejected,
    );
    let topic = proposal("s3", "t-2", ProposedStatus::Done, Decision::Approved);
    let mut d = lab_draft(
        vec![
            task("i1", "Design the mount", Some("alex"), Some("2026-11-20")),
            task("i2", "Order the wheels", Some("sam"), None),
            item("i3", ItemType::Decision, "Use six wheels"),
            item("i4", ItemType::Topic, "Battery supplier"),
            item("i5", ItemType::Note, "The workshop is closed on Monday"),
        ],
        vec![approved, rejected, topic],
    );
    d.summary = "We settled the wheels and the mount.".into();
    (d, finished, untouched)
}

#[test]
fn a_demo_meeting_reaches_the_repository_the_issues_and_the_channel() {
    let lab = Lab::new(LabOptions::default());
    let (draft, finished, untouched) = demo_draft(&lab);

    let outcome = lab
        .publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .expect("publish");
    assert_eq!(
        outcome
            .plan
            .ops
            .iter()
            .map(|o| o.op_key.as_str())
            .collect::<Vec<_>>(),
        ["commit", "issue:i1", "issue:i2", "status:s1", "discord"]
    );
    assert_eq!(outcome.plan.summary.proposals_pending, 0);

    let report = lab.run_until_settled(5);
    assert!(
        report <= 2,
        "one tick is enough on a good network: {report}"
    );
    let states = lab.states();
    assert!(states.iter().all(|(_, s)| *s == "done"), "{states:?}");

    // ----- the repository
    let paths = lab.remote_paths();
    for want in [
        "meetings/NOMAD/2026-11-13/meeting.json",
        "meetings/NOMAD/2026-11-13/report.md",
        "meetings/NOMAD/2026-11-13/transcript.md",
        "meetings/NOMAD/2026-11-13/img/0001-00-12-41.png",
        "meetings/NOMAD/topics.yaml",
        "cycles/NOMAD/cycle.yaml",
    ] {
        assert!(paths.contains(&want.to_string()), "{want} in {paths:?}");
    }
    assert_eq!(lab.remote_commits(), 2, "one commit for the whole meeting");
    let meeting_json = lab.remote_show("meetings/NOMAD/2026-11-13/meeting.json");
    let published = Draft::from_json_str(&meeting_json).expect("meeting.json validates");
    assert_eq!(published, draft, "what was approved is what is published");
    assert!(lab
        .remote_show("meetings/NOMAD/2026-11-13/report.md")
        .contains("Design the mount"));
    let topics = cycle_store::parse_topics(&lab.remote_show("meetings/NOMAD/topics.yaml")).unwrap();
    let by_id = |id: &str| topics.iter().find(|t| t.id == id).cloned();
    assert_eq!(
        by_id("t-2").unwrap().status,
        TopicStatus::Closed,
        "approved closure"
    );
    assert_eq!(
        by_id("t-2").unwrap().closed_in.as_deref(),
        Some("2026-11-13")
    );
    assert_eq!(by_id("t-1").unwrap().status, TopicStatus::Open);
    let added = by_id(&format!("{MEETING}-i4")).expect("the new topic");
    assert_eq!(
        (added.text.as_str(), added.status),
        ("Battery supplier", TopicStatus::Open)
    );
    // Nothing was pushed to GitHub's idea of the files other than through git: the files of
    // the clone follow the remote.
    assert!(lab
        .clone_dir
        .join("meetings/NOMAD/2026-11-13/transcript.md")
        .is_file());

    // ----- the issues
    let issues = lab.github.issues(REPO);
    let titles: Vec<_> = issues.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "Mount the camera",
            "Order the antenna",
            "Design the mount",
            "Order the wheels"
        ]
    );
    let first = lab.github.issue(REPO, finished).unwrap();
    assert!(!first.open, "the approved status change closed it");
    assert_eq!(first.state_reason.as_deref(), Some("completed"));
    assert!(first.comments[0].body.contains("The camera is mounted"));
    assert!(first.comments[0].body.contains("transcript.md#t-00-15-00"));
    assert!(
        lab.github.issue(REPO, untouched).unwrap().open,
        "a rejected change is not written back"
    );
    let mount = &issues[2];
    assert_eq!(mount.assignees, ["alex-gh"]);
    assert!(mount.labels.is_empty(), "{:?}", mount.labels);
    assert!(mount.body.contains("Due: 2026-11-20"));
    assert!(mount.body.contains("meetings/NOMAD/2026-11-13/report.md"));

    // ----- the channel
    let posts = lab.discord.messages();
    assert_eq!(posts.len(), 2, "the summary and the screenshot");
    let text = &posts[0].content;
    assert!(
        text.contains("We settled the wheels and the mount."),
        "{text}"
    );
    assert!(
        text.contains("<@111111111111111111>"),
        "Alex is mentioned: {text}"
    );
    assert!(
        text.contains("Design the mount") && text.contains("Use six wheels"),
        "{text}"
    );
    assert!(
        text.contains("meetings/NOMAD/2026-11-13/report.md"),
        "{text}"
    );
    assert!(
        text.contains("Issues:") && text.contains("Design the mount"),
        "{text}"
    );
    let mentions = posts[0].allowed_mentions.clone().unwrap();
    assert_eq!(mentions["parse"], serde_json::json!([]));
    assert_eq!(mentions["users"], serde_json::json!(["111111111111111111"]));
    assert_eq!(posts[1].files.len(), 1);

    // ----- the bookkeeping
    let row = lab
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .unwrap();
    assert_eq!(row.folder.as_deref(), Some("2026-11-13"));
    assert!(row
        .report_url
        .unwrap()
        .contains("meetings/NOMAD/2026-11-13/report.md"));
    assert!(publishers::flow::is_locked(&lab.store.lock().unwrap(), MEETING).unwrap());
    let result: Value =
        serde_json::from_str(lab.op("issue:i1").result.as_deref().unwrap()).unwrap();
    assert_eq!(result["created"], true);
    assert_eq!(result["assigned"], "alex-gh");
}

#[test]
fn an_issue_closed_on_github_is_done_in_the_next_briefing() {
    let lab = Lab::new(LabOptions::default());
    let (draft, _, _) = demo_draft(&lab);
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .expect("publish");
    lab.run_until_settled(5);
    assert!(lab.ops().iter().all(|o| o.state == OpState::Done));

    // The issue of the first task is closed by a person.
    let number = {
        let issues = lab.github.issues(REPO);
        issues
            .iter()
            .find(|i| i.title == "Design the mount")
            .unwrap()
            .number
    };
    lab.github.close_issue(REPO, number);

    // The next briefing reads the state of the issues into its cache ...
    let repo = lab.repo();
    let api = Github::with_client(lab.env.client(), &lab.github.api_base(), TOKEN).unwrap();
    let fetched = api
        .list_cycle_issues(&RepoRef::parse(REPO).unwrap(), "NOMAD", MAX_PAGES)
        .map_err(|e| e.message);
    let list = apply_fetch(
        fetched,
        REPO,
        "",
        "NOMAD",
        &repo.issue_cache_path("NOMAD").unwrap(),
    );
    assert!(list.error.is_none(), "{list:?}");
    assert!(list.closed.contains(&number));

    // ... and builds the context of the next meeting from it.
    let cycle = repo.load_cycle("NOMAD").unwrap();
    let topics = repo.load_topics("NOMAD").unwrap();
    let closed: Vec<String> = list.closed.iter().map(u64::to_string).collect();
    let dirs = vec![repo.meetings_dir("NOMAD").unwrap()];
    let mut request = ContextRequest::new(&cycle, "2026-11-20");
    request.topics = &topics;
    request.issues = &list.issues;
    request.closed_issue_ids = &closed;
    request.issue_links = &list.links;
    request.previous_dirs = &dirs;
    let context = build_context(&request).unwrap();
    let previous: Vec<(String, Option<String>)> = context.value["previous_items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["text"].as_str().unwrap().to_string(),
                i["issue"].as_str().map(String::from),
            )
        })
        .collect();
    let texts: Vec<&str> = previous.iter().map(|(t, _)| t.as_str()).collect();
    assert!(
        !texts.contains(&"Design the mount"),
        "its issue is closed, so it is done: {texts:?}"
    );
    let wheels = previous
        .iter()
        .find(|(t, _)| t == "Order the wheels")
        .expect("the open task is still there");
    assert!(
        wheels.1.as_deref().is_some_and(|i| i.starts_with('#')),
        "{wheels:?}"
    );
}

#[test]
fn a_second_meeting_the_same_day_gets_its_own_folder() {
    let lab = Lab::new(LabOptions::default());
    let first = lab_draft(
        vec![task("i1", "Design the mount", Some("alex"), None)],
        vec![],
    );
    lab.publish(
        &first,
        Trigger::Explicit,
        &[PublishTarget::Github],
        &BTreeMap::new(),
    )
    .unwrap();
    lab.run_until_settled(5);

    // Another meeting of the same day (a different meeting id).
    let second_id = "20261113-180000";
    {
        let store = lab.store.lock().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: second_id.into(),
                title: "Evening".into(),
                started_unix_ms: 2,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: second_id.into(),
            })
            .unwrap();
    }
    std::fs::create_dir_all(lab.env.snapshot_root().join(second_id).join("img")).unwrap();
    let mut second = lab_draft(
        vec![task("i1", "Sand the frame", Some("sam"), None)],
        vec![],
    );
    second.meeting_id = second_id.into();
    lab.publish(
        &second,
        Trigger::Explicit,
        &[PublishTarget::Github],
        &BTreeMap::new(),
    )
    .unwrap();
    lab.run_until_settled(5);

    let paths = lab.remote_paths();
    assert!(paths.contains(&"meetings/NOMAD/2026-11-13/report.md".to_string()));
    assert!(
        paths.contains(&"meetings/NOMAD/2026-11-13-2/report.md".to_string()),
        "{paths:?}"
    );
    assert_eq!(lab.github.issues(REPO).len(), 2);
}

/// Publishes a one-task meeting whose draft names `key` as key screenshots and returns
/// whether the remote holds the screenshot and how many files the channel received.
fn publish_with_key(key: &[&str]) -> (bool, usize) {
    let lab = Lab::new(LabOptions::default());
    let mut d = lab_draft(
        vec![task("i1", "Design the mount", Some("alex"), None)],
        vec![],
    );
    d.key_screenshots = key.iter().map(|k| k.to_string()).collect();
    lab.publish(&d, Trigger::Explicit, &BOTH, &BTreeMap::new())
        .expect("publish");
    lab.run_until_settled(5);
    let on_remote = lab
        .remote_paths()
        .contains(&"meetings/NOMAD/2026-11-13/img/0001-00-12-41.png".to_string());
    let attached = lab
        .discord
        .messages()
        .iter()
        .map(|m| m.files.len())
        .sum::<usize>();
    (on_remote, attached)
}

#[test]
fn key_screenshots_decide_what_github_and_discord_receive() {
    // Without key screenshots every screenshot goes out.
    assert_eq!(publish_with_key(&[]), (true, 1));
    // A key screenshot (with or without its folder) goes out.
    assert_eq!(publish_with_key(&["img/0001-00-12-41.png"]), (true, 1));
    assert_eq!(publish_with_key(&["0001-00-12-41.png"]), (true, 1));
    // Key screenshots that name another file leave this one out, on both targets.
    assert_eq!(publish_with_key(&["0002-other.png"]), (false, 0));
}

#[test]
fn a_republish_does_not_reopen_an_issue_closed_in_the_cache() {
    let lab = Lab::new(LabOptions::default());
    let (draft, _, _) = demo_draft(&lab);
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .expect("publish");
    lab.run_until_settled(5);
    let number = lab
        .github
        .issues(REPO)
        .iter()
        .find(|i| i.title == "Design the mount")
        .unwrap()
        .number;
    lab.github.close_issue(REPO, number);

    let repo = lab.repo();
    let cache_path = repo.issue_cache_path("NOMAD").unwrap();
    let api = Github::with_client(lab.env.client(), &lab.github.api_base(), TOKEN).unwrap();
    let fetched = api
        .list_cycle_issues(&RepoRef::parse(REPO).unwrap(), "NOMAD", MAX_PAGES)
        .map_err(|e| e.message);
    let list = apply_fetch(fetched, REPO, "", "NOMAD", &cache_path);
    assert!(list.closed.contains(&number), "{list:?}");

    // The meeting is published again (an edited report): the issue stays closed in the cache.
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .expect("republish");
    lab.run_until_settled(5);
    let cache = cycle_store::IssueCache::load(&cache_path);
    assert!(cache.closed.contains(&number), "{cache:?}");
    assert!(
        !cache.issues.iter().any(|i| i.number == number),
        "a closed issue must not come back as open: {cache:?}"
    );
    assert!(
        cache
            .links
            .iter()
            .filter(|l| l.number == number)
            .all(|l| !l.open),
        "{cache:?}"
    );
}

// ----- meeting.json of an updated meeting ----------------------------------------------------------

const MEETING_JSON: &str = "meetings/NOMAD/2026-11-13/meeting.json";

/// A meeting published to the repository and the issues.
fn published_tasks() -> (Lab, Draft) {
    let lab = Lab::new(LabOptions::default());
    let draft = lab_draft(
        vec![task(
            "i1",
            "Design the mount",
            Some("alex"),
            Some("2026-11-20"),
        )],
        vec![],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    (lab, draft)
}

fn update(lab: &Lab, draft: &Draft) -> flow::UpdateOutcome {
    let ctx = lab.env.context("NOMAD").unwrap();
    let store = lab.store.lock().unwrap();
    flow::publish_meeting_update(
        lab.env.as_ref(),
        &store,
        &flow::PreparedMeetingUpdate {
            meeting_id: MEETING,
            meeting_rel: MEETING,
            draft,
            ctx: &ctx,
            report_md: "# Report\n",
            header_people: &[],
            anchors: &anchors(),
            report_edited: false,
            report_only: false,
        },
    )
    .expect("publish the update")
}

fn meeting_json_result(lab: &Lab, key: &str) -> String {
    let op = lab.op(key);
    assert_eq!(op.state, OpState::Done, "{:?}", lab.states());
    let result: Value = serde_json::from_str(op.result.as_deref().unwrap()).unwrap();
    result["meeting_json"].as_str().unwrap_or_default().into()
}

#[test]
fn an_update_brings_meeting_json_up_to_date_for_a_second_clone() {
    let (lab, mut draft) = published_tasks();
    let report = lab.remote_show("meetings/NOMAD/2026-11-13/report.md");
    let commits = lab.remote_commits();
    let scratch = test_tmp::TestDir::new("second-clone");
    let other = Repo::clone(lab.remote.to_str().unwrap(), scratch.path().join("clone")).unwrap();

    for (seq, due) in [(1, "2026-11-27"), (2, "2026-12-04")] {
        draft.items[0].due = Some(due.into());
        let outcome = update(&lab, &draft);
        let file = if seq == 1 {
            "report-update.md"
        } else {
            "report-update-2.md"
        };
        assert_eq!(
            outcome.plan.lines[0].line,
            format!(
                "Add {} and update meeting.json in the repository and push",
                file
            )
        );
        lab.run_until_settled(5);
        assert_eq!(
            meeting_json_result(&lab, &format!("report-update:{seq}")),
            "updated"
        );
        assert_eq!(lab.remote_commits(), commits + seq, "one commit per update");
        other.pull_rebase().unwrap();
        let text = std::fs::read_to_string(other.root().join(MEETING_JSON)).unwrap();
        let read = Draft::from_json_str(&text).unwrap();
        assert_eq!(read.items[0].due.as_deref(), Some(due));
    }
    assert_eq!(
        lab.remote_show("meetings/NOMAD/2026-11-13/report.md"),
        report
    );
}

#[test]
fn an_update_leaves_a_hand_edited_meeting_json_alone() {
    let (lab, mut draft) = published_tasks();
    let edited = lab
        .remote_show(MEETING_JSON)
        .replace("Design the mount", "Design it by hand");
    lab.colleague_pushes("edit", &[(MEETING_JSON, &edited)]);

    draft.items[0].due = Some("2026-11-27".into());
    update(&lab, &draft);
    lab.run_until_settled(5);
    assert_eq!(meeting_json_result(&lab, "report-update:1"), "kept_foreign");
    assert!(lab.remote_show(MEETING_JSON).contains("Design it by hand"));
    assert!(lab
        .remote_paths()
        .contains(&"meetings/NOMAD/2026-11-13/report-update.md".to_string()));
}

#[test]
fn a_report_update_queued_without_the_new_fields_leaves_meeting_json_alone() {
    let (lab, _) = published_tasks();
    let before = lab.remote_show(MEETING_JSON);
    let payload = serde_json::json!({
        "cycle": "NOMAD",
        "meeting_date": "2026-11-13",
        "seq": 1,
        "out_dir": format!("{MEETING}/work/corrections-out"),
        "report_markdown": "# Edited\n",
    });
    lab.store
        .lock()
        .unwrap()
        .enqueue_ops_superseding(
            &[],
            &[store::NewOp {
                meeting_id: MEETING.into(),
                target: store::OutboxTarget::Github,
                kind: store::OutboxKind::CommitCorrection,
                op_key: "report-update:1".into(),
                payload: payload.to_string(),
                after_op_key: None,
            }],
            lab.env.now_ms(),
        )
        .unwrap();
    lab.run_until_settled(5);
    assert_eq!(meeting_json_result(&lab, "report-update:1"), "");
    assert_eq!(lab.remote_show(MEETING_JSON), before);
    assert_eq!(
        lab.remote_show("meetings/NOMAD/2026-11-13/report-update.md"),
        "# Edited"
    );
}

#[test]
fn a_superseded_update_that_may_have_been_pushed_does_not_count_as_a_hand_edit() {
    let (lab, mut draft) = published_tasks();
    draft.items[0].due = Some("2026-11-27".into());
    let first = update(&lab, &draft);
    // Its push arrived, the answer did not: it is still queued when the next edit replaces it.
    let snapshot = lab
        .env
        .snapshot_root()
        .join(first.snapshot_dir.unwrap())
        .join("meeting.json");
    let pushed = std::fs::read_to_string(snapshot).unwrap();
    lab.colleague_pushes("lost-answer", &[(MEETING_JSON, &pushed)]);

    draft.items[0].due = Some("2026-12-04".into());
    update(&lab, &draft);
    lab.run_until_settled(5);
    assert_eq!(lab.op("report-update:1").state, OpState::Cancelled);
    assert_eq!(meeting_json_result(&lab, "report-update:2"), "updated");
    assert!(lab.remote_show(MEETING_JSON).contains("2026-12-04"));
}

#[test]
fn a_version_of_an_earlier_update_is_replaced_even_when_that_update_did_not_write_it() {
    let (lab, mut draft) = published_tasks();
    let original = lab.remote_show(MEETING_JSON);
    lab.colleague_pushes("edit", &[(MEETING_JSON, "{}\n")]);
    draft.items[0].due = Some("2026-11-27".into());
    let first = update(&lab, &draft);
    lab.run_until_settled(5);
    assert_eq!(meeting_json_result(&lab, "report-update:1"), "kept_foreign");

    // The repository ends up with the version of that update, which is the application's own.
    let snapshot = lab
        .env
        .snapshot_root()
        .join(first.snapshot_dir.unwrap())
        .join("meeting.json");
    let version = std::fs::read_to_string(snapshot).unwrap();
    assert_ne!(version, original);
    lab.colleague_pushes("restore", &[(MEETING_JSON, &version)]);
    draft.items[0].due = Some("2026-12-04".into());
    update(&lab, &draft);
    lab.run_until_settled(5);
    assert_eq!(meeting_json_result(&lab, "report-update:2"), "updated");
}

// ----- the people of the report header ------------------------------------------------------

/// Updates the published meeting of `lab` with the detected people `people`.
fn update_people(
    lab: &Lab,
    draft: &Draft,
    people: &[&str],
    report_edited: bool,
) -> flow::UpdateOutcome {
    let ctx = lab.env.context("NOMAD").unwrap();
    let store = lab.store.lock().unwrap();
    let people: Vec<String> = people.iter().map(|p| p.to_string()).collect();
    let report = format!("# Report\n\n{}\n", people.join(", "));
    flow::publish_meeting_update(
        lab.env.as_ref(),
        &store,
        &flow::PreparedMeetingUpdate {
            meeting_id: MEETING,
            meeting_rel: MEETING,
            draft,
            ctx: &ctx,
            report_md: &report,
            header_people: &people,
            anchors: &anchors(),
            report_edited,
            report_only: false,
        },
    )
    .expect("publish the update")
}

fn published_with_people(people: &[&str]) -> (Lab, Draft) {
    let mut lab = Lab::new(LabOptions::default());
    lab.header_people = people.iter().map(|p| p.to_string()).collect();
    let draft = lab_draft(
        vec![task("i1", "Design the mount", Some("alex"), None)],
        vec![],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    (lab, draft)
}

#[test]
fn a_name_given_after_publishing_sends_one_new_report_file_and_nothing_else() {
    let (lab, draft) = published_with_people(&["Speaker 1"]);
    let report = lab.remote_show("meetings/NOMAD/2026-11-13/report.md");
    let commits = lab.remote_commits();
    let posted = lab.discord.messages().len();

    let outcome = update_people(&lab, &draft, &["Ola"], false);
    assert!(outcome.plan.diff.people_changed);
    let keys: Vec<&str> = outcome.ops.iter().map(|(o, _)| o.op_key.as_str()).collect();
    assert_eq!(keys, ["report-update:1"]);
    lab.run_until_settled(5);

    assert_eq!(lab.remote_commits(), commits + 1);
    assert_eq!(meeting_json_result(&lab, "report-update:1"), "unchanged");
    assert!(lab
        .remote_show("meetings/NOMAD/2026-11-13/report-update.md")
        .contains("Ola"));
    assert_eq!(
        lab.remote_show("meetings/NOMAD/2026-11-13/report.md"),
        report
    );
    assert_eq!(lab.discord.messages().len(), posted);
    assert!(
        !lab.remote_paths()
            .iter()
            .any(|p| p.ends_with("people.json")),
        "{:?}",
        lab.remote_paths()
    );
    assert!(!lab
        .discord
        .messages()
        .iter()
        .flat_map(|m| &m.files)
        .any(|f| f.filename == "people.json"));

    let again = update_people(&lab, &draft, &["Ola"], false);
    assert!(!again.plan.diff.has_changes());
    assert!(again.ops.is_empty());
}

#[test]
fn a_hand_edited_report_is_not_flagged_for_the_people() {
    let (lab, draft) = published_with_people(&["Speaker 1"]);
    let edited = update_people(&lab, &draft, &["Ola"], true);
    assert!(!edited.plan.diff.people_changed);
}

#[test]
fn a_meeting_published_before_the_list_was_kept_is_not_flagged() {
    let (lab, draft) = published_with_people(&["Speaker 1"]);
    let row = lab
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .unwrap();
    let file = lab
        .env
        .snapshot_root()
        .join(row.snapshot_dir)
        .join(flow::PEOPLE_FILE);
    std::fs::remove_file(file).unwrap();
    let old = update_people(&lab, &draft, &["Ola"], false);
    assert!(!old.plan.diff.people_changed);
    assert!(old.ops.is_empty());
}

#[test]
fn a_custom_discord_template_lists_only_the_detected_people() {
    let mut lab = Lab::new(LabOptions::default());
    lab.header_people = vec!["Ola".into()];
    let mut cycle = lab.cycle();
    cycle.targets.discord.as_mut().unwrap().template = Some("people".into());
    lab.repo().save_cycle(&cycle).unwrap();
    lab.repo()
        .write_template(
            "NOMAD",
            &cycle_store::Template {
                name: "people".into(),
                sections: Vec::new(),
                body: "Present: {participants}".into(),
            },
        )
        .unwrap();
    let draft = lab_draft(vec![], vec![]);
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let messages = lab.discord.messages();
    assert!(
        messages[0].content.starts_with("Present: Ola"),
        "{}",
        messages[0].content
    );
    assert!(!messages[0].content.contains("Alex"));
}

// ----- decisions changed after publishing --------------------------------------------------------

/// A published meeting with one status change of an open issue, decided as given.
fn published_status(decision: Decision) -> (Lab, Draft, u64) {
    let lab = Lab::new(LabOptions::default());
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let draft = lab_draft(
        vec![],
        vec![proposal(
            "s1",
            &format!("#{number}"),
            ProposedStatus::Done,
            decision,
        )],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    (lab, draft, number)
}

/// Sends the update with `decision` and returns what was written to GitHub for it.
fn decide(lab: &Lab, draft: &mut Draft, decision: Decision) -> flow::UpdateOutcome {
    draft.status_proposals[0].decision = decision;
    lab.github.clear_requests();
    let outcome = update(lab, draft);
    lab.run_until_settled(8);
    outcome
}

/// Every request to GitHub that changes something, as `METHOD path body`. The text of a
/// comment is left out: [`comments`] has it.
fn writes(lab: &Lab) -> Vec<String> {
    lab.github
        .requests()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| {
            let body = if r.path.ends_with("/comments") {
                String::new()
            } else {
                format!(" {}", r.json().unwrap_or_default())
            };
            format!("{} {}{body}", r.method, r.path)
        })
        .collect()
}

fn closing(number: u64) -> Vec<String> {
    vec![
        format!(
            r#"PATCH /repos/{REPO}/issues/{number} {{"state":"closed","state_reason":"completed"}}"#
        ),
        format!("POST /repos/{REPO}/issues/{number}/comments"),
    ]
}

fn reopening(number: u64) -> Vec<String> {
    vec![
        format!(
            r#"PATCH /repos/{REPO}/issues/{number} {{"state":"open","state_reason":"reopened"}}"#
        ),
        format!("POST /repos/{REPO}/issues/{number}/comments"),
    ]
}

fn comments(lab: &Lab, number: u64) -> Vec<String> {
    let issue = lab.github.issue(REPO, number).unwrap();
    issue.comments.into_iter().map(|c| c.body).collect()
}

fn is_open(lab: &Lab, number: u64) -> bool {
    lab.github.issue(REPO, number).unwrap().open
}

fn lines(outcome: &flow::UpdateOutcome) -> Vec<&str> {
    outcome.plan.lines.iter().map(|l| l.line.as_str()).collect()
}

fn noted(outcome: &flow::UpdateOutcome, part: &str) -> bool {
    outcome.plan.notes.iter().any(|n| n.contains(part))
}

#[test]
fn approve_withdraw_approve_is_three_changes_and_three_comments() {
    let (lab, mut draft, number) = published_status(Decision::Approved);
    assert!(!is_open(&lab, number));
    let posts = lab.discord.messages().len();

    let outcome = decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(outcome.plan.diff.statuses_changed, ["s1"]);
    assert_eq!(
        lines(&outcome),
        [
            "Update meeting.json in the repository and push".to_string(),
            format!("Reopen issue #{number}")
        ]
    );
    assert_eq!(writes(&lab), reopening(number));
    assert!(is_open(&lab, number));

    let outcome = decide(&lab, &mut draft, Decision::Approved);
    assert_eq!(lines(&outcome)[1], format!("Close issue #{number}"));
    assert_eq!(writes(&lab), closing(number));
    assert!(!is_open(&lab, number));

    let said = comments(&lab, number);
    assert_eq!(said.len(), 3);
    assert!(said[0].contains("proposal=s1 -->"));
    assert!(said[1]
        .starts_with("The approval of this change was withdrawn after the meeting of 2026-11-13."));
    assert!(said[1].contains("proposal=s1-u1 -->"));
    assert!(said[2].contains("proposal=s1-u2 -->"));
    assert_eq!(lab.discord.messages().len(), posts, "nothing for Discord");
    let meeting = Draft::from_json_str(&lab.remote_show(MEETING_JSON)).unwrap();
    assert_eq!(meeting.status_proposals[0].decision, Decision::Approved);
}

#[test]
fn nothing_sent_applies_an_approval_and_the_same_effect_sends_nothing() {
    let (lab, mut draft, number) = published_status(Decision::Proposed);
    assert!(is_open(&lab, number));

    // Rejecting what was never sent changes nothing outside the meeting's own file.
    let outcome = decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(
        lines(&outcome),
        ["Update meeting.json in the repository and push"]
    );
    assert_eq!(writes(&lab), Vec::<String>::new());

    let outcome = decide(&lab, &mut draft, Decision::Approved);
    assert_eq!(outcome.plan.diff.statuses_changed, ["s1"]);
    assert_eq!(writes(&lab), closing(number));

    // Only the comment differs: nothing to send.
    draft.status_proposals[0].comment = Some("Said differently".into());
    let outcome = decide(&lab, &mut draft, Decision::Approved);
    assert!(!outcome.plan.diff.has_changes(), "{:?}", outcome.plan.diff);
    assert_eq!(writes(&lab), Vec::<String>::new());
}

#[test]
fn an_issue_that_was_closed_before_the_meeting_is_not_reopened() {
    let lab = Lab::new(LabOptions::default());
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    lab.github.close_issue(REPO, number);
    let mut draft = lab_draft(
        vec![],
        vec![proposal(
            "s1",
            &format!("#{number}"),
            ProposedStatus::Done,
            Decision::Approved,
        )],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);

    let outcome = decide(&lab, &mut draft, Decision::Rejected);
    assert!(noted(&outcome, "was already closed before this meeting"));
    assert_eq!(writes(&lab), Vec::<String>::new());
    assert!(!is_open(&lab, number));
}

#[test]
fn an_issue_somebody_closed_again_or_reopened_is_left_alone() {
    let (lab, mut draft, number) = published_status(Decision::Approved);
    lab.github.reopen_issue(REPO, number);
    lab.github.close_issue(REPO, number);
    decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(writes(&lab), Vec::<String>::new());
    assert!(!is_open(&lab, number));
    let result = lab.op("status-update:1:s1").result.unwrap();
    assert!(result.contains("closed by somebody else"), "{result}");
    // Said once: the next update does not try again.
    let outcome = decide(&lab, &mut draft, Decision::Rejected);
    assert!(!outcome.plan.diff.has_changes());

    // Already in the wanted state: no change and no comment.
    let (lab, mut draft, number) = published_status(Decision::Approved);
    lab.github.reopen_issue(REPO, number);
    decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(writes(&lab), Vec::<String>::new());
    assert_eq!(comments(&lab, number).len(), 1);
}

#[test]
fn a_newer_operation_of_another_meeting_keeps_the_issue_closed() {
    let (lab, mut draft, number) = published_status(Decision::Approved);
    {
        let store = lab.store.lock().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "20261120-140000".into(),
                title: "Next".into(),
                started_unix_ms: 2,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "20261120-140000".into(),
            })
            .unwrap();
        store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: "20261120-140000".into(),
                    target: store::OutboxTarget::Issues,
                    kind: store::OutboxKind::SetIssueState,
                    op_key: "status:s1".into(),
                    payload: format!(
                        r##"{{"cycle":"NOMAD","date":"2026-11-20","proposal_id":"s1","number":{number},"open":false,"reason":"done","quote":null,"time_ms":null,"anchor":null}}"##
                    ),
                    after_op_key: None,
                },
                lab.env.clock(),
            )
            .unwrap();
    }
    lab.run_until_settled(8);
    let outcome = decide(&lab, &mut draft, Decision::Rejected);
    assert!(noted(&outcome, "was changed again after this meeting"));
    assert_eq!(writes(&lab), Vec::<String>::new());
    assert!(!is_open(&lab, number));
}

#[test]
fn a_crash_between_the_change_and_the_comment_repeats_neither() {
    let lab = Lab::new(LabOptions::default());
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let mut draft = lab_draft(
        vec![],
        vec![proposal(
            "s1",
            &format!("#{number}"),
            ProposedStatus::Done,
            Decision::Approved,
        )],
    );
    let lost = || Fault::Reply(Reply::json(502, &serde_json::json!({"message": "bad"})));
    let comments_path = format!("/repos/{REPO}/issues/{number}/comments");
    lab.github.inject_for("POST", &comments_path, lost(), 1);
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    assert_eq!(comments(&lab, number).len(), 1);
    assert_eq!(lab.github.requests_to("PATCH", "/repos").len(), 1);

    // The first change is still known to be ours, so it can be taken back; and the reversal
    // survives the same crash.
    draft.status_proposals[0].decision = Decision::Rejected;
    lab.github.clear_requests();
    lab.github.inject_for("POST", &comments_path, lost(), 1);
    update(&lab, &draft);
    lab.run_until_settled(8);
    assert!(is_open(&lab, number));
    assert_eq!(lab.github.requests_to("PATCH", "/repos").len(), 1);
    assert_eq!(comments(&lab, number).len(), 2);
    assert_eq!(lab.op("status-update:1:s1").state, OpState::Done);
}

#[test]
fn an_automatically_published_meeting_waits_for_the_click() {
    let lab = Lab::new(LabOptions {
        github: PublishMode::Auto,
        ..LabOptions::default()
    });
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let mut change = proposal(
        "s1",
        &format!("#{number}"),
        ProposedStatus::Done,
        Decision::Approved,
    );
    change.auto_approved = true;
    let draft = lab_draft(vec![], vec![change]);
    lab.publish(&draft, Trigger::Auto, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    // A second Publish does not queue the status change under its old key.
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    assert!(lab.ops().iter().all(|o| o.op_key != "status:s1"));
    assert!(is_open(&lab, number));

    let ctx = lab.env.context("NOMAD").unwrap();
    let facts_store = lab.store.lock().unwrap();
    let preview = flow::preview_meeting_update(
        lab.env.as_ref(),
        &facts_store,
        &flow::PreparedMeetingUpdate {
            meeting_id: MEETING,
            meeting_rel: MEETING,
            draft: &draft,
            ctx: &ctx,
            report_md: "# Report\n",
            header_people: &[],
            anchors: &anchors(),
            report_edited: false,
            report_only: false,
        },
    )
    .unwrap()
    .unwrap();
    drop(facts_store);
    assert_eq!(preview.diff.statuses_changed, ["s1"]);
    assert!(is_open(&lab, number), "a preview sends nothing");

    lab.github.clear_requests();
    update(&lab, &draft);
    lab.run_until_settled(8);
    assert_eq!(writes(&lab), closing(number));
}

#[test]
fn a_withdrawal_while_the_change_is_queued_cancels_it() {
    let lab = Lab::new(LabOptions::default());
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let draft = lab_draft(
        vec![],
        vec![
            proposal(
                "s1",
                &format!("#{number}"),
                ProposedStatus::Done,
                Decision::Approved,
            ),
            proposal("s2", "t-2", ProposedStatus::Done, Decision::Approved),
        ],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    {
        let store = lab.store.lock().unwrap();
        let now = lab.env.clock();
        for (id, target) in [("s1", format!("#{number}")), ("s2", "t-2".to_string())] {
            flow::cancel_outdated_status_ops(&store, MEETING, id, &target, None, now).unwrap();
        }
    }
    lab.github.clear_requests();
    lab.run_until_settled(8);
    assert_eq!(lab.op("status:s1").state, OpState::Cancelled);
    assert!(is_open(&lab, number));
    assert!(lab.github.requests_to("PATCH", "/repos").is_empty());
    let topics = lab.repo().load_topics("NOMAD").unwrap();
    assert!(topics.iter().all(|t| t.status == TopicStatus::Open));
}

fn remote_topic(lab: &Lab, id: &str) -> cycle_store::Topic {
    cycle_store::parse_topics(&lab.remote_show("meetings/NOMAD/topics.yaml"))
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap()
}

#[test]
fn a_topic_is_reopened_and_closed_again_in_the_commit_of_meeting_json() {
    let lab = Lab::new(LabOptions::default());
    let mut draft = lab_draft(
        vec![],
        vec![proposal(
            "s1",
            "t-2",
            ProposedStatus::Done,
            Decision::Approved,
        )],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);

    for (decision, line, status) in [
        (Decision::Rejected, "Reopen topic t-2", TopicStatus::Open),
        (Decision::Approved, "Close topic t-2", TopicStatus::Closed),
        (Decision::Rejected, "Reopen topic t-2", TopicStatus::Open),
    ] {
        let commits = lab.remote_commits();
        let outcome = decide(&lab, &mut draft, decision);
        assert_eq!(
            lines(&outcome),
            ["Update meeting.json in the repository and push", line]
        );
        assert_eq!(lab.remote_commits(), commits + 1, "one commit");
        assert_eq!(
            remote_topic(&lab, "t-2").status,
            status,
            "{:?}",
            lab.states()
        );
    }
}

#[test]
fn a_topic_closed_again_elsewhere_stays_closed() {
    let lab = Lab::new(LabOptions::default());
    let mut draft = lab_draft(
        vec![],
        vec![proposal(
            "s1",
            "t-2",
            ProposedStatus::Done,
            Decision::Approved,
        )],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    let later = lab
        .remote_show("meetings/NOMAD/topics.yaml")
        .replace("2026-11-13", "2026-11-20");
    lab.colleagues_push_topics(&later);

    decide(&lab, &mut draft, Decision::Rejected);
    let topic = remote_topic(&lab, "t-2");
    assert_eq!(topic.status, TopicStatus::Closed);
    assert_eq!(topic.closed_in.as_deref(), Some("2026-11-20"));
    let result = lab.op("report-update:1").result.unwrap();
    assert!(result.contains(r#""outcome":"foreign""#), "{result}");
}

#[test]
fn a_queued_topic_change_survives_the_update_that_supersedes_it() {
    let lab = Lab::new(LabOptions::default());
    let mut draft = lab_draft(
        vec![task("i1", "Design the mount", Some("alex"), None)],
        vec![proposal(
            "s1",
            "t-2",
            ProposedStatus::Done,
            Decision::Proposed,
        )],
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);

    // The first update is queued and not sent when the second one replaces it.
    draft.status_proposals[0].decision = Decision::Approved;
    update(&lab, &draft);
    draft.items[0].due = Some("2026-11-27".into());
    update(&lab, &draft);
    lab.run_until_settled(8);
    assert_eq!(lab.op("report-update:1").state, OpState::Cancelled);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
}

// ----- withdrawing what still waits, has failed or was tried ----------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum Waiting {
    /// Never tried.
    Queued,
    /// Gave up before anything went out.
    Failed,
    /// Tried: the change arrived, the operation did not finish.
    Attempted,
}

const EVERY: [Waiting; 3] = [Waiting::Queued, Waiting::Failed, Waiting::Attempted];

/// The user rejects proposal `s1`, then presses "Retry all" and the network is fine.
fn withdraw_and_retry(lab: &Lab, draft: &mut Draft) {
    let p = &mut draft.status_proposals[0];
    p.decision = Decision::Rejected;
    let target = p.target.clone();
    {
        let store = lab.store.lock().unwrap();
        let now = lab.env.clock();
        flow::cancel_outdated_status_ops(&store, MEETING, "s1", &target, None, now).unwrap();
        store.retry_all_ops(now).unwrap();
    }
    lab.github.clear_requests();
    lab.run_until_settled(20);
}

/// Claims the next operation and lets it fail for good, without carrying anything out.
fn fail_next(lab: &Lab) {
    let store = lab.store.lock().unwrap();
    let now = lab.env.clock();
    let op = store.claim_next_op(now, &[]).unwrap().unwrap();
    store
        .fail_op(op.id, store::Failure::Permanent, "test", now)
        .unwrap();
}

/// The next push arrives but its answer is lost: the hook pushes the commit the operation
/// `key` is about to push and takes the remote away.
fn lose_the_answer_of(lab: &Lab, key: &'static str) {
    let store = lab.store.clone();
    let clone = lab.clone_dir.clone();
    let remote = lab.remote.clone();
    let mut done = false;
    *lab.env.push_hook.lock().unwrap() = Some(Box::new(move |_| {
        if done {
            return;
        }
        done = true;
        let op = store
            .lock()
            .unwrap()
            .get_op_by_key(MEETING, key)
            .unwrap()
            .unwrap();
        let result: Value = serde_json::from_str(op.result.as_deref().unwrap()).unwrap();
        let commit = result["pushes"][0]["commit"].as_str().unwrap().to_string();
        git(
            &clone,
            &[
                "push",
                "--quiet",
                "origin",
                &format!("{commit}:refs/heads/main"),
            ],
        );
        std::fs::rename(&remote, remote.with_extension("away")).unwrap();
    }));
}

#[test]
fn a_withdrawn_issue_change_is_never_carried_out_by_retry_all() {
    for waiting in EVERY {
        let lab = Lab::new(LabOptions::default());
        let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
        let mut draft = lab_draft(
            vec![],
            vec![proposal(
                "s1",
                &format!("#{number}"),
                ProposedStatus::Done,
                Decision::Approved,
            )],
        );
        match waiting {
            Waiting::Queued => {}
            Waiting::Failed => lab.github.inject_for(
                "PATCH",
                "/repos",
                Fault::Reply(Reply::json(422, &serde_json::json!({"message": "no"}))),
                1,
            ),
            // The issue is closed, the comment is refused.
            Waiting::Attempted => lab.github.inject_for(
                "POST",
                &format!("/repos/{REPO}/issues/{number}/comments"),
                Fault::Reply(Reply::json(422, &serde_json::json!({"message": "no"}))),
                1,
            ),
        }
        lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
            .unwrap();
        if waiting != Waiting::Queued {
            lab.run_until_settled(8);
            assert_eq!(lab.op("status:s1").state, OpState::Failed, "{waiting:?}");
        }

        withdraw_and_retry(&lab, &mut draft);
        assert_eq!(lab.op("status:s1").state, OpState::Cancelled, "{waiting:?}");
        assert!(lab.github.requests_to("PATCH", "/repos").is_empty());
        assert_eq!(is_open(&lab, number), waiting != Waiting::Attempted);

        // What did happen is offered for reversal; what did not, is not sent at all.
        lab.github.clear_requests();
        update(&lab, &draft);
        lab.run_until_settled(8);
        let expected = if waiting == Waiting::Attempted {
            reopening(number)
        } else {
            vec![]
        };
        assert_eq!(writes(&lab), expected, "{waiting:?}");
        assert!(is_open(&lab, number), "{waiting:?}");
    }
}

#[test]
fn a_failed_original_is_noted_while_it_matches_and_cancelled_when_it_no_longer_does() {
    let lab = Lab::new(LabOptions::default());
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let mut draft = lab_draft(
        vec![task("i1", "Design the mount", Some("alex"), None)],
        vec![proposal(
            "s1",
            &format!("#{number}"),
            ProposedStatus::Done,
            Decision::Approved,
        )],
    );
    lab.github.inject_for(
        "PATCH",
        "/repos",
        Fault::Reply(Reply::json(422, &serde_json::json!({"message": "no"}))),
        1,
    );
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    assert_eq!(lab.op("status:s1").state, OpState::Failed);

    draft.items[0].due = Some("2026-11-27".into());
    let outcome = update(&lab, &draft);
    lab.run_until_settled(8);
    assert!(noted(&outcome, "retry or cancel it in the outbox first"));
    assert_eq!(lab.op("status:s1").state, OpState::Failed);

    // Withdrawn without the click (the planner is the second guard).
    decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(lab.op("status:s1").state, OpState::Cancelled);
    assert!(is_open(&lab, number));
}

fn topic_draft() -> Draft {
    lab_draft(
        vec![],
        vec![proposal(
            "s1",
            "t-2",
            ProposedStatus::Done,
            Decision::Approved,
        )],
    )
}

#[test]
fn a_withdrawn_topic_change_of_the_commit_is_never_carried_out_by_retry_all() {
    for waiting in EVERY {
        let lab = Lab::new(LabOptions::default());
        let mut draft = topic_draft();
        lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
            .unwrap();
        match waiting {
            Waiting::Queued => {}
            Waiting::Failed => fail_next(&lab),
            Waiting::Attempted => {
                lose_the_answer_of(&lab, "commit");
                lab.tick();
                assert_ne!(lab.op("commit").state, OpState::Done);
                lab.remote_online();
                assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
            }
        }

        withdraw_and_retry(&lab, &mut draft);
        assert_eq!(lab.op("commit").state, OpState::Done, "{waiting:?}");
        let arrived = waiting == Waiting::Attempted;
        assert_eq!(
            remote_topic(&lab, "t-2").status == TopicStatus::Closed,
            arrived,
            "{waiting:?}"
        );

        let outcome = update(&lab, &draft);
        lab.run_until_settled(8);
        assert_eq!(
            lines(&outcome).contains(&"Reopen topic t-2"),
            arrived,
            "{waiting:?}"
        );
        assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Open);
    }
}

#[test]
fn a_withdrawn_topic_change_of_an_update_is_never_carried_out_by_retry_all() {
    for waiting in EVERY {
        let lab = Lab::new(LabOptions::default());
        let mut draft = topic_draft();
        draft.status_proposals[0].decision = Decision::Proposed;
        lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
            .unwrap();
        lab.run_until_settled(8);
        draft.status_proposals[0].decision = Decision::Approved;
        update(&lab, &draft);
        match waiting {
            Waiting::Queued => {}
            Waiting::Failed => fail_next(&lab),
            Waiting::Attempted => {
                lose_the_answer_of(&lab, "report-update:1");
                lab.tick();
                assert_ne!(lab.op("report-update:1").state, OpState::Done);
                lab.remote_online();
                assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
            }
        }

        withdraw_and_retry(&lab, &mut draft);
        let arrived = waiting == Waiting::Attempted;
        assert_eq!(
            remote_topic(&lab, "t-2").status == TopicStatus::Closed,
            arrived,
            "{waiting:?}"
        );

        update(&lab, &draft);
        lab.run_until_settled(8);
        assert_eq!(
            remote_topic(&lab, "t-2").status,
            TopicStatus::Open,
            "{waiting:?} {:?}",
            lab.states()
        );
    }
}

/// The next push does not arrive: the remote is away.
fn refuse_the_next_push(lab: &Lab) {
    let remote = lab.remote.clone();
    let mut done = false;
    *lab.env.push_hook.lock().unwrap() = Some(Box::new(move |_| {
        if !done {
            done = true;
            std::fs::rename(&remote, remote.with_extension("away")).unwrap();
        }
    }));
}

#[test]
fn a_topic_approved_again_after_a_refused_push_is_sent() {
    for key in ["commit", "report-update:1"] {
        let lab = Lab::new(LabOptions::default());
        let mut draft = topic_draft();
        if key == "commit" {
            lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
                .unwrap();
        } else {
            draft.status_proposals[0].decision = Decision::Proposed;
            lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
                .unwrap();
            lab.run_until_settled(8);
            draft.status_proposals[0].decision = Decision::Approved;
            update(&lab, &draft);
        }
        refuse_the_next_push(&lab);
        lab.tick();
        assert_ne!(lab.op(key).state, OpState::Done);
        lab.remote_online();
        withdraw_and_retry(&lab, &mut draft);
        assert_eq!(lab.op(key).state, OpState::Done, "{key}");
        assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Open);

        draft.status_proposals[0].decision = Decision::Approved;
        let outcome = update(&lab, &draft);
        lab.run_until_settled(8);
        assert!(lines(&outcome).contains(&"Close topic t-2"), "{key}");
        assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
    }
}

#[test]
fn a_topic_approved_again_after_a_refused_and_a_lost_push_is_sent() {
    let lab = Lab::new(LabOptions::default());
    let mut draft = topic_draft();
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    refuse_the_next_push(&lab);
    lab.tick();
    assert_ne!(lab.op("commit").state, OpState::Done);
    lab.remote_online();
    let refused: Value = serde_json::from_str(lab.op("commit").result.as_deref().unwrap()).unwrap();
    let refused = refused["pushes"][0]["commit"].as_str().unwrap().to_string();

    // Withdrawn: the next push carries no topic. It arrives and its answer is lost.
    let (clone, remote) = (lab.clone_dir.clone(), lab.remote.clone());
    let mut done = false;
    *lab.env.push_hook.lock().unwrap() = Some(Box::new(move |_| {
        if done {
            return;
        }
        done = true;
        let known = git(&clone, &["rev-list", "--all"]);
        let objects = git(
            &clone,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objecttype) %(objectname)",
            ],
        );
        let commit = objects
            .lines()
            .filter_map(|l| l.strip_prefix("commit "))
            .find(|c| *c != refused && !known.contains(c))
            .expect("the commit that is about to be pushed");
        git(
            &clone,
            &[
                "push",
                "--quiet",
                "origin",
                &format!("{commit}:refs/heads/main"),
            ],
        );
        std::fs::rename(&remote, remote.with_extension("away")).unwrap();
    }));
    draft.status_proposals[0].decision = Decision::Rejected;
    {
        let store = lab.store.lock().unwrap();
        let now = lab.env.clock();
        flow::cancel_outdated_status_ops(&store, MEETING, "s1", "t-2", None, now).unwrap();
        store.retry_all_ops(now).unwrap();
    }
    lab.tick();
    assert_ne!(lab.op("commit").state, OpState::Done);
    lab.remote_online();
    lab.run_until_settled(20);
    assert_eq!(lab.op("commit").state, OpState::Done);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Open);

    draft.status_proposals[0].decision = Decision::Approved;
    let outcome = update(&lab, &draft);
    lab.run_until_settled(8);
    assert!(lines(&outcome).contains(&"Close topic t-2"));
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
}

#[test]
fn a_topic_approved_after_the_answer_of_the_commit_was_lost_is_sent() {
    let lab = Lab::new(LabOptions::default());
    let mut draft = topic_draft();
    draft.status_proposals.push(proposal(
        "s2",
        "t-1",
        ProposedStatus::Done,
        Decision::Proposed,
    ));
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lose_the_answer_of(&lab, "commit");
    lab.tick();
    assert_ne!(lab.op("commit").state, OpState::Done);
    lab.remote_online();

    // Approved while the commit still waits, and published again.
    draft.status_proposals[1].decision = Decision::Approved;
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    assert_eq!(lab.op("commit").state, OpState::Done);
    assert_eq!(remote_topic(&lab, "t-1").status, TopicStatus::Open);

    let outcome = update(&lab, &draft);
    lab.run_until_settled(8);
    // Only the change that did not go out is sent.
    assert!(lines(&outcome).contains(&"Close topic t-1"));
    assert!(!lines(&outcome).contains(&"Close topic t-2"));
    assert_eq!(remote_topic(&lab, "t-1").status, TopicStatus::Closed);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
}

#[test]
fn a_topic_reopened_after_the_answer_of_the_closing_commit_was_lost_is_sent() {
    let lab = Lab::new(LabOptions::default());
    let mut draft = topic_draft();
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lose_the_answer_of(&lab, "commit");
    lab.tick();
    assert_ne!(lab.op("commit").state, OpState::Done);
    lab.remote_online();
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);

    // The waiting commit now asks for the opposite of what arrived.
    draft.status_proposals[0].status = ProposedStatus::Open;
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    assert_eq!(lab.op("commit").state, OpState::Done);

    let outcome = update(&lab, &draft);
    lab.run_until_settled(8);
    assert!(lines(&outcome).contains(&"Reopen topic t-2"));
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Open);
}

/// Somebody else closes `t-2` with the date of this very meeting.
fn colleague_closes_the_same_day(lab: &Lab) {
    let yaml = lab.remote_show("meetings/NOMAD/topics.yaml");
    let mut topics = cycle_store::parse_topics(&yaml).unwrap();
    for t in topics.iter_mut().filter(|t| t.id == "t-2") {
        t.status = TopicStatus::Closed;
        t.closed_in = Some("2026-11-13".into());
    }
    lab.colleagues_push_topics(&cycle_store::topics_to_yaml(&topics).unwrap());
}

#[test]
fn a_topic_somebody_else_closed_that_day_is_not_claimed() {
    // Before the commit.
    let lab = Lab::new(LabOptions::default());
    let mut draft = topic_draft();
    colleague_closes_the_same_day(&lab);
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);

    // Before an update.
    let lab = Lab::new(LabOptions::default());
    let mut draft = topic_draft();
    draft.status_proposals[0].decision = Decision::Proposed;
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    colleague_closes_the_same_day(&lab);
    decide(&lab, &mut draft, Decision::Approved);
    decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
}

#[test]
fn an_explicit_publish_reaches_a_commit_queued_automatically() {
    let lab = Lab::new(LabOptions {
        github: PublishMode::Auto,
        ..LabOptions::default()
    });
    let draft = topic_draft();
    lab.publish(&draft, Trigger::Auto, &BOTH, &anchors())
        .unwrap();
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Closed);
}

#[test]
fn a_change_that_cannot_reach_github_is_said_so() {
    let lab = Lab::new(LabOptions {
        linked: false,
        ..LabOptions::default()
    });
    let mut draft = lab_draft(
        vec![],
        vec![proposal(
            "s1",
            "#12",
            ProposedStatus::Done,
            Decision::Proposed,
        )],
    );
    // A remote that is not known to be private has to be confirmed.
    {
        let ctx = lab.env.context("NOMAD").unwrap();
        let store = lab.store.lock().unwrap();
        flow::confirm_public_repo(&store, lab.env.as_ref(), &ctx).unwrap();
    }
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    let outcome = decide(&lab, &mut draft, Decision::Approved);
    assert!(noted(&outcome, "#12 is not changed on GitHub"));
    assert!(lab.ops().iter().all(|o| !o.op_key.starts_with("status")));
}

#[test]
fn a_topic_of_another_project_in_the_repository_does_not_block_a_reversal() {
    let lab = Lab::new(LabOptions::default());
    let mut draft = topic_draft();
    lab.publish(&draft, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(8);
    {
        let store = lab.store.lock().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "20261120-140000".into(),
                title: "Other project".into(),
                started_unix_ms: 2,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "20261120-140000".into(),
            })
            .unwrap();
        // The same repository, the same topic id, another project.
        let mut row = store.get_publication(MEETING).unwrap().unwrap();
        row.meeting_id = "20261120-140000".into();
        row.cycle_id = "OTHER".into();
        store.put_publication(&row).unwrap();
        let (op, _) = store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: "20261120-140000".into(),
                    target: store::OutboxTarget::Github,
                    kind: store::OutboxKind::CommitMeeting,
                    op_key: "commit".into(),
                    payload: r#"{"cycle":"OTHER","date":"2026-11-20","snapshot":"x","files":[],"topics_set":[{"id":"t-2","open":false}]}"#.into(),
                    after_op_key: None,
                },
                lab.env.clock(),
            )
            .unwrap();
        let now = lab.env.clock();
        store.claim_next_op(now, &[]).unwrap().unwrap();
        store.complete_op(op.id, r#"{"pushed":true}"#, now).unwrap();
    }
    decide(&lab, &mut draft, Decision::Rejected);
    assert_eq!(remote_topic(&lab, "t-2").status, TopicStatus::Open);
}
