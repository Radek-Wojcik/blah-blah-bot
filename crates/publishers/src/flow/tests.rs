use std::collections::BTreeMap;

use super::*;
use crate::gate::RepoVisibility;
use crate::github::RepoRef;
use crate::plan::{self, GithubIdentity, PlanInput, RepoFacts, SnapshotRef};
use crate::rules::{PublishTarget, Trigger};
use crate::testing::fixtures::{cycle, draft, task};
use cycle_store::PublishMode;
use store::{Meeting, MeetingState};

const MEETING: &str = "20261113-140501";

fn store() -> Store {
    let s = Store::open_in_memory().unwrap();
    s.create_meeting(&Meeting {
        id: MEETING.into(),
        title: "Weekly".into(),
        started_unix_ms: 1,
        duration_ms: None,
        state: MeetingState::Stopped,
        dir: MEETING.into(),
    })
    .unwrap();
    s
}

fn plan_for(visibility: RepoVisibility, confirmed: bool, snapshot: &str) -> plan::PublishPlan {
    let d = draft(
        MEETING,
        vec![task("i1", "Design the mount", Some("alex"), None)],
        vec![],
    );
    let c = cycle(Some(PublishMode::OnApproval), None);
    plan::build(&PlanInput {
        meeting_id: MEETING,
        draft: &d,
        cycle: &c,
        global_rules: Default::default(),
        local_topics: &[],
        repo: &RepoFacts {
            github: Some(GithubIdentity {
                repo: RepoRef::parse("owner/rover").unwrap(),
                api: "https://api.github.com".into(),
            }),
            has_remote: true,
            visibility,
            confirmed,
        },
        discord_webhook_set: false,
        discord_bot_token_set: false,
        notion_token_set: false,
        existing_refs: &[],
        anchors: &BTreeMap::new(),
        snapshot: &SnapshotRef {
            dir: snapshot.into(),
            files: vec!["meeting.json".into(), "report.md".into()],
        },
        existing: &[],
        trigger: Trigger::Explicit,
        targets: &[PublishTarget::Github],
        speakers_confirmed: true,
        locally_done: &[],
    })
}

fn begin<'a>(snapshot: &'a str) -> Start<'a> {
    Start {
        meeting_id: MEETING,
        cycle_id: "NOMAD",
        snapshot_dir: snapshot,
        repo_key: Some("github.com/owner/rover".into()),
    }
}

#[test]
fn freezing_copies_what_goes_out_and_numbers_the_snapshots() {
    let tmp = test_tmp::TestDir::new("flow-tests");
    let meeting = tmp.path().join(MEETING);
    fs::create_dir_all(meeting.join("img")).unwrap();
    fs::write(meeting.join("img/0001-00-12-41.png"), b"png-bytes").unwrap();
    fs::write(meeting.join("img/bad name.png"), b"x").unwrap();
    let d = draft(MEETING, vec![], vec![]);
    let images = vec![
        (
            "0001-00-12-41.png".to_string(),
            meeting.join("img/0001-00-12-41.png"),
        ),
        ("bad name.png".to_string(), meeting.join("img/bad name.png")),
    ];
    let input = SnapshotInput {
        draft: &d,
        report_md: "# Report\n",
        transcript_md: Some("# Transcript\n"),
        images: &images,
    };
    let first = freeze(&meeting, &input).unwrap();
    assert_eq!(first.n, 1);
    assert_eq!(
        first.files,
        [
            "img/0001-00-12-41.png",
            "meeting.json",
            "report.md",
            "transcript.md"
        ]
    );
    assert_eq!(
        fs::read(first.dir.join("img/0001-00-12-41.png")).unwrap(),
        b"png-bytes"
    );
    let json = fs::read_to_string(first.dir.join("meeting.json")).unwrap();
    assert!(json.ends_with('\n'));
    assert_eq!(Draft::from_json_str(&json).unwrap(), d);

    let second = freeze(
        &meeting,
        &SnapshotInput {
            transcript_md: None,
            images: &[],
            ..input
        },
    )
    .unwrap();
    assert_eq!(second.n, 2);
    assert_eq!(second.files, ["meeting.json", "report.md"]);
    assert!(first.dir.is_dir(), "an earlier snapshot is never touched");
    assert!(first.dir.starts_with(meeting.join(SNAPSHOT_DIR)));
}

#[test]
fn a_new_snapshot_always_gets_a_folder_nobody_else_holds() {
    let tmp = test_tmp::TestDir::new("flow-tests");
    let meeting = tmp.path().join(MEETING);
    // A folder with a higher number is on disk (for instance after a gap): the next snapshot goes
    // above it, so it can never land in a folder that earlier operations point to.
    fs::create_dir_all(meeting.join(SNAPSHOT_DIR).join("7")).unwrap();
    fs::write(meeting.join(SNAPSHOT_DIR).join("7/meeting.json"), b"kept").unwrap();
    let d = draft(MEETING, vec![], vec![]);
    let input = SnapshotInput {
        draft: &d,
        report_md: "# Report\n",
        transcript_md: None,
        images: &[],
    };
    let frozen = freeze(&meeting, &input).unwrap();
    assert_eq!(frozen.n, 8);
    assert_eq!(
        fs::read(meeting.join(SNAPSHOT_DIR).join("7/meeting.json")).unwrap(),
        b"kept"
    );
}

#[test]
fn key_screenshots_limit_the_snapshot_and_excluded_ones_stay_out() {
    let tmp = test_tmp::TestDir::new("flow-tests");
    let meeting = tmp.path().join(MEETING);
    fs::create_dir_all(meeting.join("img")).unwrap();
    for n in ["a.png", "b.png", "c.png"] {
        fs::write(meeting.join("img").join(n), n.as_bytes()).unwrap();
    }
    let all = |names: &[&str]| -> Vec<(String, PathBuf)> {
        names
            .iter()
            .map(|n| (n.to_string(), meeting.join("img").join(n)))
            .collect()
    };
    let freeze_with = |key: &[&str], images: &[(String, PathBuf)]| {
        let mut d = draft(MEETING, vec![], vec![]);
        d.key_screenshots = key.iter().map(|k| k.to_string()).collect();
        let frozen = freeze(
            &meeting,
            &SnapshotInput {
                draft: &d,
                report_md: "r",
                transcript_md: None,
                images,
            },
        )
        .unwrap();
        frozen
            .files
            .into_iter()
            .filter(|f| f.starts_with("img/"))
            .collect::<Vec<_>>()
    };
    let three = all(&["a.png", "b.png", "c.png"]);
    // No key screenshots: unchanged, all of them.
    assert_eq!(
        freeze_with(&[], &three),
        ["img/a.png", "img/b.png", "img/c.png"]
    );
    // Key screenshots, with or without the folder; names that match nothing are ignored.
    assert_eq!(
        freeze_with(&["img/b.png", "c.png", "gone.png"], &three),
        ["img/b.png", "img/c.png"]
    );
    // `b.png` is key but inside an excluded passage, so it is not among the images.
    let without_b = all(&["a.png", "c.png"]);
    assert_eq!(freeze_with(&["b.png", "c.png"], &without_b), ["img/c.png"]);
    // Only excluded key screenshots: nothing goes out, not everything else.
    assert!(freeze_with(&["b.png"], &without_b).is_empty());
}

#[test]
fn a_snapshot_that_cannot_be_written_leaves_nothing_behind() {
    let tmp = test_tmp::TestDir::new("flow-tests");
    let d = draft(MEETING, vec![], vec![]);
    let images = vec![("a.png".to_string(), tmp.path().join("missing.png"))];
    let err = freeze(
        tmp.path(),
        &SnapshotInput {
            draft: &d,
            report_md: "r",
            transcript_md: None,
            images: &images,
        },
    );
    assert!(err.is_err());
    assert!(!tmp.path().join(SNAPSHOT_DIR).join("1").exists());
}

#[test]
fn starting_queues_the_plan_and_records_the_publication() {
    let s = store();
    assert_eq!(lock_reason(&s, MEETING).unwrap(), None);
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/1");
    let started = start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap();
    assert_eq!(started.len(), 2);
    assert!(started.iter().all(|(_, created)| *created));
    let row = s.get_publication(MEETING).unwrap().unwrap();
    assert_eq!(row.snapshot_dir, "m/work/publish/1");
    assert_eq!(row.repo_key.as_deref(), Some("github.com/owner/rover"));
    // Queued (unsent) operations do not lock the draft.
    assert_eq!(lock_reason(&s, MEETING).unwrap(), None);
    assert!(!is_locked(&s, MEETING).unwrap());

    // Claiming (Running) or finishing (Done) an external operation locks the draft.
    let claimed = s.claim_next_op(15, &[]).unwrap().unwrap();
    assert!(lock_reason(&s, MEETING).unwrap().is_some());
    assert!(is_locked(&s, MEETING).unwrap());
    s.complete_op(claimed.id, r#"{"pushed":true}"#, 16).unwrap();
    assert!(is_locked(&s, MEETING).unwrap());

    // Starting again changes nothing.
    let again = start(&s, &begin("m/work/publish/1"), &plan, 20).unwrap();
    assert!(again.iter().all(|(_, created)| !created));
    assert_eq!(s.list_ops(Some(MEETING)).unwrap().len(), 2);
}

#[test]
fn done_local_only_commit_without_push_does_not_lock_draft() {
    let s = store();
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/1");
    start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap();
    let commit = s.claim_next_op(11, &[]).unwrap().unwrap();
    s.complete_op(commit.id, r#"{"pushed":false}"#, 12).unwrap();
    assert!(
        !is_locked(&s, MEETING).unwrap(),
        "an unsent local-only commit (pushed: false) must not lock the draft"
    );
}

#[test]
fn is_sending_is_true_only_while_an_op_is_running() {
    let s = store();
    // No ops.
    assert!(!is_sending(&s, MEETING).unwrap());
    assert_eq!(sending_reason(&s, MEETING).unwrap(), None);

    // Queued ops: not sending.
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/1");
    start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap();
    assert!(!is_sending(&s, MEETING).unwrap());
    assert_eq!(sending_reason(&s, MEETING).unwrap(), None);

    // Claimed (Running): sending!
    let commit = s.claim_next_op(11, &[]).unwrap().unwrap();
    assert!(is_sending(&s, MEETING).unwrap());
    let reason = sending_reason(&s, MEETING).unwrap().unwrap();
    assert!(reason.contains("wait until sending finishes"), "{reason}");

    // Completed (Done, pushed: true): no longer sending, though still published (`is_locked`).
    s.complete_op(commit.id, r#"{"pushed":true}"#, 12).unwrap();
    assert!(!is_sending(&s, MEETING).unwrap());
    assert_eq!(sending_reason(&s, MEETING).unwrap(), None);
    assert!(is_locked(&s, MEETING).unwrap());

    // Second op (issue) claimed while first is Done: sending again.
    let issue = s.claim_next_op(13, &[]).unwrap().unwrap();
    assert!(is_sending(&s, MEETING).unwrap());

    // Failed op: not sending.
    s.fail_op(issue.id, store::Failure::Permanent, "boom", 14)
        .unwrap();
    assert!(!is_sending(&s, MEETING).unwrap());

    // Cancelled op: not sending.
    s.cancel_op(issue.id, 15).unwrap();
    assert!(!is_sending(&s, MEETING).unwrap());
    assert!(is_locked(&s, MEETING).unwrap());
}

#[test]
fn a_running_op_of_another_meeting_does_not_mean_sending() {
    let s = store();
    s.create_meeting(&Meeting {
        id: "other".into(),
        title: "Other".into(),
        started_unix_ms: 1,
        duration_ms: None,
        state: MeetingState::Stopped,
        dir: "other".into(),
    })
    .unwrap();
    s.enqueue_op(
        &store::NewOp {
            meeting_id: "other".into(),
            target: store::OutboxTarget::Discord,
            kind: store::OutboxKind::PostDiscord,
            op_key: "discord".into(),
            payload: "{}".into(),
            after_op_key: None,
        },
        1,
    )
    .unwrap();
    s.claim_next_op(2, &[]).unwrap().unwrap();
    assert!(is_sending(&s, "other").unwrap());
    assert!(!is_sending(&s, MEETING).unwrap());
    assert_eq!(sending_reason(&s, MEETING).unwrap(), None);
}

#[test]
fn a_blocked_plan_queues_nothing_and_records_nothing() {
    let s = store();
    let plan = plan_for(RepoVisibility::Public, false, "m/work/publish/1");
    let err = start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap_err();
    assert!(
        matches!(err, StartError::Blocked(ref b) if b.len() == 1),
        "{err:?}"
    );
    assert!(err.to_string().contains("public"), "{err}");
    assert!(s.list_ops(Some(MEETING)).unwrap().is_empty());
    assert!(s.get_publication(MEETING).unwrap().is_none());
    assert!(!is_locked(&s, MEETING).unwrap());
}

#[test]
fn cancelling_every_operation_unlocks_the_draft_and_a_new_snapshot_replaces_the_old() {
    let s = store();
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/1");
    let started = start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap();
    for (op, _) in &started {
        s.cancel_op(op.id, 11).unwrap();
    }
    assert!(!is_locked(&s, MEETING).unwrap());

    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/2");
    let restarted = start(&s, &begin("m/work/publish/2"), &plan, 20).unwrap();
    assert!(restarted
        .iter()
        .all(|(op, created)| *created && op.state == OpState::Queued));
    assert_eq!(
        s.get_publication(MEETING).unwrap().unwrap().snapshot_dir,
        "m/work/publish/2"
    );
    // Still unlocked while queued; locks once claimed/running.
    assert!(!is_locked(&s, MEETING).unwrap());
    let _ = s.claim_next_op(21, &[]).unwrap().unwrap();
    assert!(is_locked(&s, MEETING).unwrap());
}

#[test]
fn a_publication_in_progress_keeps_its_snapshot() {
    let s = store();
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/1");
    start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap();
    let other = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/2");
    start(&s, &begin("m/work/publish/2"), &other, 20).unwrap();
    assert_eq!(
        s.get_publication(MEETING).unwrap().unwrap().snapshot_dir,
        "m/work/publish/1"
    );
}

/// Publishes, records a folder, cancels everything and starts again with `second`.
fn republish_with(second: Start<'_>) -> Option<String> {
    let s = store();
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/1");
    let started = start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap();
    let mut row = s.get_publication(MEETING).unwrap().unwrap();
    row.folder = Some("2026-11-13".into());
    s.put_publication(&row).unwrap();
    for (op, _) in &started {
        s.cancel_op(op.id, 11).unwrap();
    }
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/2");
    start(&s, &second, &plan, 20).unwrap();
    s.get_publication(MEETING).unwrap().unwrap().folder
}

#[test]
fn a_republication_keeps_its_folder_only_in_the_same_project_and_repository() {
    // Same project and repository: the folder is updated in place.
    assert_eq!(
        republish_with(begin("m/work/publish/2")).as_deref(),
        Some("2026-11-13")
    );
    // Another project: the old folder name must not be reused, or it would be written over.
    let other_cycle = Start {
        cycle_id: "OTHER",
        ..begin("m/work/publish/2")
    };
    assert_eq!(republish_with(other_cycle), None);
    // Another repository: same.
    let other_repo = Start {
        repo_key: Some("github.com/owner/other".into()),
        ..begin("m/work/publish/2")
    };
    assert_eq!(republish_with(other_repo), None);
}

// ----- the plan of topics.yaml -------------------------------------------------------------------

mod topics_plan {
    use super::*;
    use crate::testing::fixtures::{item, proposal};
    use crate::testing::lab::{git, lab_draft, Lab, LabOptions, MEETING as LAB_MEETING};
    use cycle_store::{Decision, ItemType, ProposedStatus};

    const GITHUB: [PublishTarget; 1] = [PublishTarget::Github];

    /// A new topic and the closing of `t-2`, approved.
    fn draft_with_topics() -> Draft {
        lab_draft(
            vec![item("i4", ItemType::Topic, "Battery supplier")],
            vec![proposal(
                "s1",
                "t-2",
                ProposedStatus::Done,
                Decision::Approved,
            )],
        )
    }

    fn preview(lab: &Lab, draft: &Draft) -> plan::PublishPlan {
        lab.preview(draft, Trigger::Explicit, &GITHUB, &BTreeMap::new())
    }

    fn fetch(lab: &Lab) {
        git(&lab.clone_dir, &["fetch", "--quiet", "origin"]);
    }

    #[test]
    fn the_plan_lists_each_topic_with_its_version_before_and_after() {
        let lab = Lab::new(LabOptions::default());
        let plan = preview(&lab, &draft_with_topics());
        let topics = plan.summary.topics.expect("topics are compared");
        assert!(topics.against_remote);
        assert_eq!(topics.unchanged, 1, "t-1 stays as it is");
        let rows: Vec<_> = topics
            .changes
            .iter()
            .map(|c| (c.id.as_str(), c.change, c.overrides_remote))
            .collect();
        assert_eq!(
            rows,
            [
                (format!("{LAB_MEETING}-i4").as_str(), "added", false),
                ("t-2", "changed", false)
            ]
        );
        let added = &topics.changes[0];
        assert!(added.before.is_none());
        assert_eq!(added.after.as_ref().unwrap().text, "Battery supplier");
        assert_eq!(added.after.as_ref().unwrap().status, "open");
        let closed = &topics.changes[1];
        assert_eq!(closed.before.as_ref().unwrap().status, "open");
        let after = closed.after.as_ref().unwrap();
        assert_eq!(
            (after.status, after.closed_in.as_deref()),
            ("closed", Some("2026-11-13"))
        );
        // The names stay available for a screen that cannot show the difference.
        assert_eq!(plan.summary.topics_added, ["Battery supplier"]);
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        // Nothing was written or fetched by looking.
        assert!(!lab
            .remote_paths()
            .iter()
            .any(|p| p.starts_with("meetings/NOMAD/2026-11-13")));
    }

    #[test]
    fn what_a_colleague_changed_and_was_fetched_is_the_before_and_is_marked_when_replaced() {
        let lab = Lab::new(LabOptions::default());
        // A colleague renames t-2 on the remote and the clone fetched it, but did not pull.
        lab.colleagues_push_topics(
            "- id: t-1\n  text: Wheel size\n  status: open\n  opened_in: '2026-11-06'\n- id: t-2\n  text: Battery pack\n  status: open\n  opened_in: '2026-11-06'\n",
        );
        fetch(&lab);
        let plan = preview(&lab, &draft_with_topics());
        let topics = plan.summary.topics.unwrap();
        let t2 = topics.changes.iter().find(|c| c.id == "t-2").unwrap();
        assert_eq!(
            t2.before.as_ref().unwrap().text,
            "Battery pack",
            "before is what the remote has"
        );
        // The remote changed it and so do we: the last write wins per topic, so the whole
        // topic is ours (its text included) and the screen says what it replaces.
        assert_eq!(t2.after.as_ref().unwrap().text, "Battery");
        assert_eq!(t2.after.as_ref().unwrap().status, "closed");
        assert!(t2.overrides_remote);
    }

    #[test]
    fn a_remote_that_was_never_fetched_is_said_so_and_a_broken_file_falls_back_to_names() {
        let lab = Lab::new(LabOptions::default());
        git(
            &lab.clone_dir,
            &["update-ref", "-d", "refs/remotes/origin/main"],
        );
        let plan = preview(&lab, &draft_with_topics());
        let topics = plan.summary.topics.unwrap();
        assert!(!topics.against_remote);
        assert_eq!(topics.changes.len(), 2);
        assert!(
            plan.notes[0].contains("this clone only"),
            "{:?}",
            plan.notes
        );

        let broken = Lab::new(LabOptions::default());
        broken.colleagues_push_topics("this: [is not\n");
        fetch(&broken);
        let plan = preview(&broken, &draft_with_topics());
        assert!(plan.summary.topics.is_none());
        assert!(
            plan.notes.iter().any(|n| n.contains("listed by name only")),
            "{:?}",
            plan.notes
        );
        assert_eq!(plan.summary.topics_added, ["Battery supplier"]);
    }

    #[test]
    fn a_meeting_without_topic_changes_leaves_the_file_alone() {
        let lab = Lab::new(LabOptions::default());
        let d = lab_draft(vec![task("i1", "Design the mount", None, None)], vec![]);
        let plan = preview(&lab, &d);
        assert!(plan.summary.commit);
        assert!(plan.summary.topics.is_none());
        assert!(plan.notes.is_empty());
    }
}

#[test]
fn only_the_ticks_of_this_meeting_reach_the_plan() {
    let s = store();
    for (key, done) in [
        (format!("draft:{MEETING}/i1"), true),
        (format!("draft:{MEETING}/i2"), false),
        ("draft:other-meeting/i3".to_string(), true),
        ("2026-11-13/i4".to_string(), true),
        ("#12".to_string(), true),
    ] {
        s.set_task_done("NOMAD", &key, done, None, 5).unwrap();
    }
    s.set_task_done("OTHER", &format!("draft:{MEETING}/i9"), true, None, 5)
        .unwrap();
    assert_eq!(locally_done_items(&s, "NOMAD", MEETING).unwrap(), ["i1"]);
    assert!(locally_done_items(&s, "NONE", MEETING).unwrap().is_empty());
}

#[test]
fn a_queued_issue_of_a_task_ticked_in_the_app_is_cancelled() {
    let s = store();
    let plan = plan_for(RepoVisibility::NotPublic, false, "m/work/publish/1");
    start(&s, &begin("m/work/publish/1"), &plan, 10).unwrap();
    let state_of = |key: &str| {
        s.list_ops(Some(MEETING))
            .unwrap()
            .into_iter()
            .find(|o| o.op_key == key)
            .map(|o| o.state)
    };
    assert_eq!(state_of("issue:i1"), Some(store::OpState::Queued));

    // Another task is ticked: nothing changes.
    assert_eq!(
        cancel_issue_ops_of_done_tasks(&s, MEETING, &["i2".into()], 20).unwrap(),
        0
    );
    assert_eq!(state_of("issue:i1"), Some(store::OpState::Queued));

    assert_eq!(
        cancel_issue_ops_of_done_tasks(&s, MEETING, &["i1".into()], 21).unwrap(),
        1
    );
    assert_eq!(state_of("issue:i1"), Some(store::OpState::Cancelled));
    assert_eq!(state_of("commit"), Some(store::OpState::Queued));
}

// ----- the visibility cache ---------------------------------------------------------------------

mod visibility_cache {
    use std::cell::Cell;

    use super::*;
    use crate::testing::lab::{Lab, LabOptions};

    fn probe_counting<'a>(
        calls: &'a Cell<u32>,
        answer: RepoVisibility,
    ) -> impl Fn(&dyn Env, &RepoContext) -> RepoVisibility + 'a {
        move |_, _| {
            calls.set(calls.get() + 1);
            answer
        }
    }

    #[test]
    fn an_answer_is_kept_within_the_ttl_and_asked_again_after_it() {
        let lab = Lab::new(LabOptions::default());
        let ctx = lab.env.context("NOMAD").unwrap();
        assert!(probe_needs_network(&ctx));
        let cache = VisibilityCache::with_ttl_ms(1_000);
        let calls = Cell::new(0);
        let env: &dyn Env = lab.env.as_ref();
        let ask = |answer| cache.visibility(env, &ctx, probe_counting(&calls, answer));

        assert_eq!(ask(RepoVisibility::NotPublic), RepoVisibility::NotPublic);
        lab.env.advance(999);
        // Within the TTL the old answer stands, whatever the probe would say now.
        assert_eq!(ask(RepoVisibility::Public), RepoVisibility::NotPublic);
        assert_eq!(calls.get(), 1);
        lab.env.advance(1);
        assert_eq!(ask(RepoVisibility::Public), RepoVisibility::Public);
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn invalidating_a_changed_token_or_a_refresh_asks_again() {
        let lab = Lab::new(LabOptions::default());
        let ctx = lab.env.context("NOMAD").unwrap();
        let cache = VisibilityCache::default();
        let calls = Cell::new(0);
        let env: &dyn Env = lab.env.as_ref();
        let ask = |answer| cache.visibility(env, &ctx, probe_counting(&calls, answer));

        ask(RepoVisibility::NotPublic);
        ask(RepoVisibility::NotPublic);
        assert_eq!(calls.get(), 1);
        cache.invalidate();
        ask(RepoVisibility::NotPublic);
        assert_eq!(calls.get(), 2);
        // Another token is another key.
        *lab.env.token.lock().unwrap() = Some("another-token".into());
        ask(RepoVisibility::NotPublic);
        assert_eq!(calls.get(), 3);
        // A refresh asks although the answer is fresh, and keeps the new answer.
        let fresh = cache.refresh(env, &ctx, probe_counting(&calls, RepoVisibility::Public));
        assert_eq!((fresh, calls.get()), (RepoVisibility::Public, 4));
        assert_eq!(ask(RepoVisibility::NotPublic), RepoVisibility::Public);
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn an_unknown_answer_is_never_kept() {
        let lab = Lab::new(LabOptions::default());
        let ctx = lab.env.context("NOMAD").unwrap();
        let cache = VisibilityCache::default();
        let calls = Cell::new(0);
        let env: &dyn Env = lab.env.as_ref();
        for _ in 0..2 {
            let v = cache.visibility(env, &ctx, probe_counting(&calls, RepoVisibility::Unknown));
            assert_eq!(v, RepoVisibility::Unknown);
        }
        assert_eq!(calls.get(), 2);
    }
}

#[test]
fn the_detected_people_are_kept_beside_the_snapshot_and_never_listed_to_be_sent() {
    let tmp = test_tmp::TestDir::new("flow-tests");
    let meeting = tmp.path().join(MEETING);
    let d = draft(MEETING, vec![], vec![]);
    let input = SnapshotInput {
        draft: &d,
        report_md: "# Report\n",
        transcript_md: None,
        images: &[],
    };
    let people = ["Ola".to_string()];
    let frozen = freeze_with_people(&meeting, &input, &people).unwrap();
    assert_eq!(frozen.files, ["meeting.json", "report.md"]);
    assert_eq!(list_files(&frozen.dir).unwrap(), frozen.files);
    assert_eq!(read_people(&frozen.dir), Some(people.to_vec()));
    let old = freeze(&meeting, &input).unwrap();
    assert_eq!(read_people(&old.dir), None);
}
