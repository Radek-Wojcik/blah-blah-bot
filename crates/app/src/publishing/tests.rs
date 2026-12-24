//! Tests of the publishing glue: planning, the lock, the rules, the gate and the tasks, over
//! temporary repositories and the fake servers. No Tauri and no real host.

use std::sync::{Arc, Mutex};

use cycle_store::corrections::CorrectionsFile;
use cycle_store::issues::{IssueCache, IssueLink, OpenIssue};
use cycle_store::{Cycle, Decision, Draft, ItemType, ProposedStatus, PublishMode, Repo};
use publishers::testing::fixtures::{
    cycle as fixture_cycle, draft as fixture_draft, item, proposal, task,
};
use publishers::testing::lab::{git, Lab as PublishLab, LabOptions, REPO, TOKEN};
use publishers::testing::{Fault, Reply, Visibility};
use queue::draft::DraftFiles;
use store::{Meeting, MeetingState, OpState, Store};

use super::*;
use crate::cycles::tests::Lab;
use crate::draft_commands::{add_proposal, ensure_draft_unlocked, set_decision};
use crate::publish_secrets::set_github_repo;
use crate::secrets::MemorySecrets;
use crate::settings::{CycleRepoSetting, RepoKind};

const MEETING: &str = "20261113-140501";

/// Repositories, a store with one meeting, and a publishing service over them.
struct Rig {
    root: PathBuf,
    repos: Arc<Mutex<Vec<CycleRepoSetting>>>,
    /// The global publish rules of the preferences, as the environment reads them.
    global: Arc<Mutex<publishers::rules::GlobalPublishRules>>,
    secrets: Arc<MemorySecrets>,
    store: Arc<Mutex<Store>>,
    publishing: Arc<Publishing>,
    /// Last, so that it is removed after everything that may hold a file in it.
    _keep: Option<test_tmp::TestDir>,
}

impl Rig {
    fn new(root: PathBuf, repos: Vec<CycleRepoSetting>, keep: Option<test_tmp::TestDir>) -> Rig {
        Rig::with_notion_api(root, repos, keep, None)
    }

    fn with_notion_api(
        root: PathBuf,
        repos: Vec<CycleRepoSetting>,
        keep: Option<test_tmp::TestDir>,
        notion_api: Option<String>,
    ) -> Rig {
        std::fs::create_dir_all(root.join(MEETING).join("work")).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: MEETING.into(),
                title: "Weekly".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: MEETING.into(),
            })
            .unwrap();
        let repos = Arc::new(Mutex::new(repos));
        let secrets = Arc::new(MemorySecrets::default());
        let (r, root2) = (repos.clone(), root.clone());
        let global = Arc::new(Mutex::new(publishers::rules::GlobalPublishRules::default()));
        let g = global.clone();
        let mut env = AppEnv::new(
            move || r.lock().unwrap().clone(),
            move || root2.clone(),
            secrets.clone(),
        )
        .with_global_rules(move || *g.lock().unwrap());
        if let Some(api) = notion_api {
            env = env.with_notion_api(api);
        }
        let env = Arc::new(env);
        let publishing = Publishing::new(store.clone(), env);
        Rig {
            _keep: keep,
            root,
            repos,
            global,
            secrets,
            store,
            publishing,
        }
    }

    /// The default local repository of the cycle lab, with the cycle NOMAD.
    fn local(cycle: Option<Cycle>) -> (Rig, Lab) {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        if let Some(c) = cycle {
            lab.repo().save_cycle(&c).unwrap();
        }
        let rig = Rig::new(
            lab.dir.path().join("recordings"),
            lab.repos().to_vec(),
            None,
        );
        (rig, lab)
    }

    /// A local repository with a bare `origin` remote (not linked to GitHub), so `has_remote` is
    /// true and commits are configured and pushed to the local bare remote.
    fn with_local_remote(cycle: Option<Cycle>) -> (Rig, Lab) {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        if let Some(c) = cycle {
            lab.repo().save_cycle(&c).unwrap();
        }
        let bare = lab.dir.path().join("origin.git");
        std::fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "--bare"]);
        let bare_url = bare.to_string_lossy().to_string();
        git(lab.repo().root(), &["add", "-A"]);
        git(
            lab.repo().root(),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
        );
        git(lab.repo().root(), &["remote", "add", "origin", &bare_url]);
        git(lab.repo().root(), &["push", "-u", "origin", "HEAD"]);
        let mut repos = lab.repos().to_vec();
        repos[0].remote = Some(bare_url);
        let rig = Rig::new(lab.dir.path().join("recordings"), repos, None);
        // Confirm the non-GitHub remote so tests focus on publishing mechanics.
        let key = rig
            .publishing
            .env
            .context("NOMAD")
            .unwrap()
            .repo_key()
            .unwrap();
        rig.store
            .lock()
            .unwrap()
            .confirm_repo(&key, "unknown", 1)
            .unwrap();
        (rig, lab)
    }

    fn meeting_dir(&self) -> PathBuf {
        self.root.join(MEETING)
    }

    fn save_draft(&self, d: &Draft) {
        DraftFiles::new(&self.meeting_dir()).save(d).unwrap();
    }

    fn tick(&self) -> publishers::outbox::TickReport {
        self.publishing.dispatcher.tick()
    }

    fn ops(&self) -> Vec<store::OutboxOp> {
        self.store.lock().unwrap().list_ops(None).unwrap()
    }
}

fn draft() -> Draft {
    fixture_draft(
        MEETING,
        vec![
            task("i1", "Design the mount", Some("alex"), Some("2026-11-20")),
            item("i2", ItemType::Decision, "Use six wheels"),
        ],
        vec![],
    )
}

fn github_only() -> Vec<String> {
    vec!["github".to_string()]
}

#[test]
fn the_plan_shows_the_rules_and_what_would_happen_without_changing_anything() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::Off)),
    )));
    rig.save_draft(&draft());
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(plan.cycle_id, "NOMAD");
    let modes: Vec<_> = plan
        .targets
        .iter()
        .map(|t| (t.target, t.mode, t.available))
        .collect();
    assert_eq!(
        modes,
        [
            ("github", Some("on-approval"), true),
            ("discord", Some("off"), false),
            ("notion", None, false),
        ]
    );
    assert!(plan.summary.commit && plan.summary.pushes);
    assert!(
        plan.summary.issues.is_empty(),
        "the repository is not linked to GitHub"
    );
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("not linked to GitHub")),
        "{:?}",
        plan.notes
    );
    assert!(!plan.locked && plan.blocks.is_empty());
    assert!(rig.ops().is_empty(), "planning queues nothing");
    assert!(
        !rig.meeting_dir().join("work/publish").exists(),
        "and freezes nothing"
    );
}

#[test]
fn publishing_freezes_the_draft_locks_it_and_the_dispatcher_commits_it() {
    let (rig, lab) = Rig::with_local_remote(None);
    let d = draft();
    rig.save_draft(&d);
    let before = std::fs::read(rig.meeting_dir().join("work/draft.json")).unwrap();

    let result = rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(result.queued, 1);
    // Queued (unsent) operations do not lock the draft yet.
    assert!(!result.plan.locked);
    assert_eq!(result.plan.ops.len(), 1);
    assert_eq!(
        result.plan.ops[0].label,
        "Add the report and transcript to the repository"
    );

    // The Stage 4 draft file is untouched; the snapshot is next to it.
    assert_eq!(
        std::fs::read(rig.meeting_dir().join("work/draft.json")).unwrap(),
        before
    );
    let snapshot = rig.meeting_dir().join("work/publish/1");
    for file in ["meeting.json", "report.md"] {
        assert!(snapshot.join(file).is_file(), "{file}");
    }
    assert_eq!(
        Draft::from_json_str(&std::fs::read_to_string(snapshot.join("meeting.json")).unwrap())
            .unwrap(),
        d
    );

    assert_eq!(rig.tick().done, 1);
    // Once the external commit is done (pushed), the draft is read-only.
    let err = ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING).unwrap_err();
    assert_eq!(err.code, "published");
    let published = lab
        .repo()
        .root()
        .join("meetings/NOMAD/2026-11-13/meeting.json");
    assert!(published.is_file());
    let state = rig.publishing.state().unwrap();
    assert_eq!(state.ops[0].state, "done");
    assert!(state.offline.is_empty());
    assert_eq!(
        state.ops[0].result.as_ref().unwrap()["folder"],
        "2026-11-13"
    );
}

#[test]
fn cancelling_the_operations_unlocks_the_draft_and_a_running_one_cannot_be_cancelled() {
    let (rig, _lab) = Rig::with_local_remote(None);
    rig.save_draft(&draft());
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    let id = rig.ops()[0].id;

    // Claimed, as a running dispatcher holds it -> locked and cannot be cancelled.
    rig.store
        .lock()
        .unwrap()
        .claim_next_op(rig.publishing.env.now_ms(), &[])
        .unwrap()
        .unwrap();
    assert_eq!(
        ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING)
            .unwrap_err()
            .code,
        "published"
    );
    assert_eq!(rig.publishing.cancel(id).unwrap_err().code, "busy");
    rig.store
        .lock()
        .unwrap()
        .fail_op(
            id,
            store::Failure::Permanent,
            "nope",
            rig.publishing.env.now_ms(),
        )
        .unwrap();

    let state = rig.publishing.cancel(id).unwrap();
    assert_eq!(state.ops[0].state, "cancelled");
    assert!(ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING).is_ok());
    assert_eq!(rig.publishing.cancel(999).unwrap_err().code, "not_found");

    // Publishing again starts over with a new snapshot.
    let again = rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(again.queued, 1);
    assert!(rig.meeting_dir().join("work/publish/2").is_dir());
}

#[test]
fn a_newer_draft_must_be_decided_before_publishing() {
    let (rig, _lab) = Rig::local(None);
    rig.save_draft(&draft());
    std::fs::write(
        rig.meeting_dir().join("work/draft.new.json"),
        serde_json::to_vec(&draft().to_value()).unwrap(),
    )
    .unwrap();
    let err = rig.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(err.code, "new_draft_pending");
    assert!(rig.ops().is_empty());
    assert!(rig.publishing.plan(MEETING, &[]).unwrap().new_draft_pending);
}

#[test]
fn a_target_that_is_off_or_missing_cannot_be_published() {
    let (rig, _lab) = Rig::local(Some(fixture_cycle(Some(PublishMode::Off), None)));
    rig.save_draft(&draft());
    let err = rig.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(err.code, "nothing_to_publish");
    let err = rig
        .publishing
        .publish(MEETING, &["slack".to_string()])
        .unwrap_err();
    assert_eq!(err.code, "invalid");
    let err = rig.publishing.publish(MEETING, &[]).unwrap_err();
    assert_eq!(err.code, "invalid");
    assert!(rig.ops().is_empty());
}

#[test]
fn status_changes_are_decided_in_the_draft_and_only_approved_ones_are_queued() {
    let (rig, _lab) = Rig::local(None);
    let mut d = draft();
    d.status_proposals = vec![
        proposal("s1", "#12", ProposedStatus::Done, Decision::Proposed),
        proposal("s2", "#13", ProposedStatus::Done, Decision::Proposed),
    ];
    rig.save_draft(&d);
    let repos = rig.repos.lock().unwrap().clone();
    let dir = rig.meeting_dir();
    let view = set_decision(
        &repos,
        &dir,
        "s1",
        Decision::Approved,
        Some("Done on Friday".into()),
    )
    .unwrap();
    assert_eq!(view.draft.status_proposals[0].decision, Decision::Approved);
    assert_eq!(
        view.draft.status_proposals[0].comment.as_deref(),
        Some("Done on Friday")
    );
    let view = set_decision(&repos, &dir, "s2", Decision::Rejected, None).unwrap();
    assert_eq!(view.draft.status_proposals[1].decision, Decision::Rejected);
    assert_eq!(
        set_decision(&repos, &dir, "s9", Decision::Approved, None)
            .unwrap_err()
            .code,
        "not_found"
    );

    // Added by hand: an issue, or a topic that exists; waiting for approval.
    let view = add_proposal(&repos, &dir, "#14", ProposedStatus::Done, None).unwrap();
    assert_eq!(view.draft.status_proposals[2].decision, Decision::Proposed);
    assert_eq!(
        add_proposal(&repos, &dir, "t-nope", ProposedStatus::Done, None)
            .unwrap_err()
            .code,
        "invalid"
    );

    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.summary.proposals_pending, 1, "the one added by hand");
    assert!(
        plan.summary.statuses.is_empty(),
        "no GitHub link here, so nothing to write back"
    );
}

#[test]
fn an_auto_cycle_publishes_a_finished_draft_by_itself_but_never_a_status_change() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(Some(PublishMode::Auto), None)));
    let mut d = draft();
    d.status_proposals = vec![proposal(
        "s1",
        "#12",
        ProposedStatus::Done,
        Decision::Approved,
    )];
    rig.save_draft(&d);
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 1);
    let ops = rig.ops();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].op_key, "commit");
    // A second completion changes nothing.
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
}

/// The keys of the completed tasks of NOMAD, sorted.
fn done_tasks(rig: &Rig) -> Vec<String> {
    let store = rig.store.lock().unwrap();
    let mut list: Vec<_> = store
        .list_task_completions("NOMAD")
        .unwrap()
        .into_iter()
        .map(|c| c.task_key)
        .collect();
    list.sort();
    list
}

fn automatic(id: &str, target: &str) -> cycle_store::StatusProposal {
    let mut p = proposal(id, target, ProposedStatus::Done, Decision::Approved);
    p.auto_approved = true;
    p
}

#[test]
fn a_change_that_is_not_queued_for_github_records_nothing() {
    // Not linked to GitHub: the commit goes out, no issue can be closed.
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(Some(PublishMode::Auto), None)));
    let mut d = draft();
    d.status_proposals = vec![automatic("s1", "#12")];
    rig.save_draft(&d);
    rig.publishing.auto_publish(MEETING).unwrap();
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert!(done_tasks(&rig).is_empty());
}

#[test]
fn publishing_records_the_finished_tasks_of_approved_changes_and_auto_publishing_does_not() {
    // Linked to GitHub, so that the changes of the issues are queued.
    let (rig, _lab) = gated(Visibility::Private);
    let repos = rig.repos.lock().unwrap().clone();
    crate::cycles::set_target_rule(&repos, "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
    let mut d = draft();
    let mut automatic = proposal("s1", "#12", ProposedStatus::Done, Decision::Approved);
    automatic.auto_approved = true;
    d.status_proposals = vec![
        automatic,
        proposal("s2", "#13", ProposedStatus::Done, Decision::Proposed),
        proposal("s3", "#14", ProposedStatus::Open, Decision::Approved),
        proposal("s4", "#15", ProposedStatus::Done, Decision::Approved),
    ];
    rig.save_draft(&d);
    let completions = || {
        let mut list: Vec<_> = rig
            .store
            .lock()
            .unwrap()
            .list_task_completions("NOMAD")
            .unwrap()
            .into_iter()
            .map(|c| (c.task_key, c.closed_by_meeting, c.updated_unix_ms == 5))
            .collect();
        list.sort();
        list
    };
    // The one approved by hand was recorded by the click.
    rig.store
        .lock()
        .unwrap()
        .set_task_done("NOMAD", "#15", true, Some("2026-11-13"), 5)
        .unwrap();
    let clicked = ("#15".to_string(), Some("2026-11-13".to_string()), true);

    rig.publishing.auto_publish(MEETING).unwrap();
    assert_eq!(completions(), std::slice::from_ref(&clicked));

    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(
        completions(),
        [
            ("#12".to_string(), Some("2026-11-13".to_string()), false),
            clicked
        ]
    );
}

/// A project that publishes to GitHub by itself, after it did: the commit and the issues are
/// out, no status change is. `#done` and `t-1` are approved in advance, `#gone` too.
fn auto_published() -> (Rig, PublishLab, u64, u64) {
    let (rig, lab) = gated(Visibility::Private);
    let repos = rig.repos.lock().unwrap().clone();
    crate::cycles::set_target_rule(&repos, "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
    let gone = lab.github.add_issue(REPO, "Order the wheels", &[]);
    let done = lab.github.add_issue(REPO, "Mount the camera", &[]);
    rig.publishing
        .env
        .context("NOMAD")
        .unwrap()
        .repo
        .save_topics(
            "NOMAD",
            &[cycle_store::Topic {
                id: "t-1".into(),
                text: "Wheel size".into(),
                status: cycle_store::TopicStatus::Open,
                opened_in: "2026-11-06".into(),
                closed_in: None,
            }],
        )
        .unwrap();
    let mut d = draft();
    d.status_proposals = vec![
        automatic("s1", &format!("#{gone}")),
        automatic("s2", &format!("#{done}")),
        automatic("s3", "t-1"),
    ];
    rig.save_draft(&d);
    rig.publishing.auto_publish(MEETING).unwrap();
    rig.tick();
    (rig, lab, gone, done)
}

fn remote_topics(lab: &PublishLab) -> String {
    git(&lab.remote, &["show", "main:meetings/NOMAD/topics.yaml"])
}

#[test]
fn changes_left_out_of_an_automatic_publication_are_sent_once_by_the_update() {
    let (rig, lab, gone, done) = auto_published();
    let open = |n: u64| lab.github.issue(REPO, n).unwrap().open;
    assert!(open(done) && open(gone) && done_tasks(&rig).is_empty());
    assert!(remote_topics(&lab).contains("status: open"));

    // One approval is withdrawn before anything was sent.
    click(&rig, Decision::Rejected);
    let update = rig.publishing.plan(MEETING, &[]).unwrap().update.unwrap();
    assert!(update.unsent_changes);

    rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert_eq!(done_tasks(&rig), [format!("#{done}"), "t-1".to_string()]);
    rig.tick();
    assert!(!open(done));
    assert!(open(gone), "a withdrawn approval is not sent");
    assert!(remote_topics(&lab).contains("status: closed"));

    // Nothing goes out a second time, neither by another update nor by Publish.
    let ops = rig.ops().len();
    let update = rig.publishing.plan(MEETING, &[]).unwrap().update.unwrap();
    assert!(!update.unsent_changes);
    assert_eq!(
        rig.publishing
            .publish_meeting_update(MEETING)
            .unwrap()
            .queued,
        0
    );
    assert_eq!(
        rig.publishing
            .publish(MEETING, &github_only())
            .unwrap()
            .queued,
        0
    );
    assert_eq!(rig.ops().len(), ops);
}

#[test]
fn a_cancelled_status_change_leaves_no_tick_and_is_not_revived_by_itself() {
    let (rig, lab, _gone, done) = auto_published();
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    let key = format!("#{done}");
    assert!(ticked(&rig, &key));
    let op = rig
        .ops()
        .into_iter()
        .find(|o| o.op_key.starts_with("status-update:") && o.op_key.ends_with(":s2"))
        .unwrap();

    rig.publishing.cancel(op.id).unwrap();
    assert!(!ticked(&rig, &key));
    assert!(ticked(&rig, "t-1"), "the other changes stand");
    rig.tick();
    rig.publishing.auto_publish(MEETING).unwrap();
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    rig.tick();
    let state = rig.ops().into_iter().find(|o| o.id == op.id).unwrap().state;
    assert_eq!(state, OpState::Cancelled);
    assert!(lab.github.issue(REPO, done).unwrap().open);
    assert!(!ticked(&rig, &key));

    // It is listed as unsent again, and only the user's update sends it.
    let update = rig.publishing.plan(MEETING, &[]).unwrap().update.unwrap();
    assert!(update.unsent_changes);
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    rig.tick();
    assert!(!lab.github.issue(REPO, done).unwrap().open);
    assert!(ticked(&rig, &key));
}

/// The operation of the update that carries proposal `id`.
fn status_update_op(rig: &Rig, id: &str) -> store::OutboxOp {
    rig.ops()
        .into_iter()
        .find(|o| o.op_key.starts_with("status-update:") && o.op_key.ends_with(id))
        .unwrap()
}

#[test]
fn cancelling_a_failed_status_change_takes_its_tick_back() {
    let (rig, lab, _gone, done) = auto_published();
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    let key = format!("#{done}");
    lab.github.inject_for(
        "PATCH",
        &format!("/repos/{REPO}/issues/{done}"),
        Fault::Reply(Reply::json(422, &serde_json::json!({"message": "no"}))),
        1,
    );
    rig.tick();
    let op = status_update_op(&rig, ":s2");
    assert_eq!(op.state, OpState::Failed);
    assert!(ticked(&rig, &key));

    rig.publishing.cancel(op.id).unwrap();
    assert!(!ticked(&rig, &key));
    assert!(ticked(&rig, "t-1"), "the other changes stand");
}

#[test]
fn cancelling_the_report_of_an_update_sends_nothing_and_offers_its_status_changes_again() {
    let (rig, lab) = gated_with(LabOptions {
        notion: Some(PublishMode::OnApproval),
        ..LabOptions::default()
    });
    for (entry, secret) in [
        ("cred:discord/nomad", lab.discord.webhook_url()),
        ("cred:notion/nomad", lab.notion.token().to_string()),
    ] {
        rig.secrets
            .set(&crate::secrets::target_entry(entry).unwrap(), &secret)
            .unwrap();
    }
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let key = format!("#{number}");
    let mut d = draft();
    d.status_proposals = vec![proposal(
        "s1",
        &key,
        ProposedStatus::Done,
        Decision::Proposed,
    )];
    rig.save_draft(&d);
    let all = ["github", "discord", "notion"].map(String::from);
    rig.publishing.publish(MEETING, &all).unwrap();
    rig.tick();
    rig.tick();
    let told = || {
        (
            lab.discord.messages().len(),
            format!("{:?}", lab.notion.pages()),
        )
    };
    let before = told();
    assert!(before.0 > 0 && !lab.notion.pages().is_empty());

    click(&rig, Decision::Approved);
    edit_report(&rig, "# Report\n\nA corrected line.\n");
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(ticked(&rig, &key));
    let report = rig
        .ops()
        .into_iter()
        .find(|o| o.op_key == "report-update:1")
        .unwrap();

    rig.publishing.cancel(report.id).unwrap();
    assert_eq!(status_update_op(&rig, ":s1").state, OpState::Cancelled);
    assert!(!ticked(&rig, &key));
    rig.tick();
    rig.tick();
    assert_eq!(
        told(),
        before,
        "nothing tells about a report that was not sent"
    );
    assert!(lab.github.issue(REPO, number).unwrap().open);

    let update = rig.publishing.plan(MEETING, &[]).unwrap().update.unwrap();
    assert!(update.unsent_changes);
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(ticked(&rig, &key));
    rig.tick();
    rig.tick();
    assert!(!lab.github.issue(REPO, number).unwrap().open);
}

#[test]
fn a_description_added_after_publishing_is_one_issue_change_and_one_commit() {
    let (rig, lab) = published_rig();
    let commits = || git(&lab.remote, &["rev-list", "--count", "main"]);
    let before: u32 = commits().trim().parse().unwrap();
    lab.github.clear_requests();

    let mut edited = draft();
    edited.items[0].details = Some("Four 40x40 profiles.".into());
    rig.save_draft(&edited);
    let updated = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert_eq!(updated.queued, 2);
    assert!(updated
        .plan
        .ops
        .iter()
        .any(|o| o.label == "Update meeting.json in the repository"));
    assert_eq!(rig.tick().done, 2);

    let patches = lab
        .github
        .requests_to("PATCH", &format!("/repos/{REPO}/issues/"));
    assert_eq!(patches.len(), 1);
    assert!(lab.github.issues(REPO)[0]
        .body
        .starts_with("Four 40x40 profiles.\n\n"));
    assert_eq!(commits().trim().parse::<u32>().unwrap(), before + 1);
    assert!(remote_file(&lab, "meeting.json").contains("Four 40x40 profiles."));
    assert!(!remote_paths(&lab).contains("report-update"));
}

#[test]
fn a_cycle_on_approval_waits_for_the_user_and_a_pending_draft_stops_the_auto_rule() {
    let (rig, _lab) = Rig::local(None);
    rig.save_draft(&draft());
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty());

    let (auto, _lab) = Rig::local(Some(fixture_cycle(Some(PublishMode::Auto), None)));
    auto.save_draft(&draft());
    std::fs::write(
        auto.meeting_dir().join("work/draft.new.json"),
        serde_json::to_vec(&draft().to_value()).unwrap(),
    )
    .unwrap();
    assert_eq!(auto.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(auto.ops().is_empty());
}

#[test]
fn the_tasks_of_a_cycle_come_from_the_last_read_of_its_issues() {
    let (rig, lab) = Rig::local(None);
    // An earlier meeting of the cycle, published into the clone.
    let published = lab.repo().root().join("meetings/NOMAD/2026-11-13");
    std::fs::create_dir_all(&published).unwrap();
    std::fs::write(
        published.join("meeting.json"),
        serde_json::to_vec_pretty(&draft().to_value()).unwrap(),
    )
    .unwrap();
    let cache = IssueCache {
        dues: Default::default(),
        repo: "owner/rover".into(),
        label: String::new(),
        fetched_unix_ms: Some(1_794_000_000_000),
        issues: vec![OpenIssue {
            number: 7,
            title: "Order the wheels".into(),
            assignee: Some("sam-gh".into()),
            url: Some("https://example.com/7".into()),
        }],
        closed: vec![5, 6],
        closed_known: true,
        links: vec![IssueLink {
            number: 5,
            meeting: MEETING.into(),
            item: "i1".into(),
            open: false,
        }],
    };
    cache
        .save(&lab.repo().issue_cache_path("NOMAD").unwrap())
        .unwrap();

    let tasks = rig.publishing.cycle_tasks("NOMAD").unwrap();
    assert_eq!(tasks.as_of.as_deref(), Some("2026-11-06"));
    assert_eq!(tasks.open.len(), 1);
    assert_eq!(tasks.open[0].title, "Order the wheels");
    let done: Vec<_> = tasks
        .done
        .iter()
        .map(|t| (t.number, t.title.as_str()))
        .collect();
    assert_eq!(done, [(5, "Design the mount"), (6, "Issue #6")]);
    assert_eq!(tasks.done[0].meeting.as_deref(), Some(MEETING));
    assert_eq!(
        rig.publishing.cycle_tasks("NOPE").unwrap_err().code,
        "not_found"
    );

    // A task ticked off in the application moves to the done list and stays there.
    rig.publishing
        .with_store(|s| s.set_task_done("NOMAD", "#7", true, None, 1))
        .unwrap();
    let ticked = rig.publishing.cycle_tasks("NOMAD").unwrap();
    assert!(ticked.open.is_empty());
    assert!(ticked.done.iter().any(|t| t.number == 7));
}

#[test]
fn all_tasks_mark_done_tasks_ticked_before_the_boundary_as_archived() {
    const BOUNDARY: i64 = 1_794_000_000_000;
    let (rig, lab) = Rig::local(None);
    let closed = |closed: Vec<u64>| IssueCache {
        dues: Default::default(),
        repo: "owner/rover".into(),
        label: String::new(),
        fetched_unix_ms: Some(BOUNDARY as u64),
        issues: vec![OpenIssue {
            number: 9,
            title: "Open one".into(),
            assignee: None,
            url: None,
        }],
        closed,
        closed_known: true,
        links: Vec::new(),
    };
    closed(vec![5, 6, 7])
        .save(&lab.repo().issue_cache_path("NOMAD").unwrap())
        .unwrap();
    let tick = |key: &str, done: bool, at: i64| {
        rig.publishing
            .with_store(|s| s.set_task_done("NOMAD", key, done, None, at))
            .unwrap();
    };
    let archived = || {
        let tasks = rig.publishing.cycle_tasks("NOMAD").unwrap();
        assert!(tasks.open.iter().all(|t| !t.archived), "{:?}", tasks.open);
        tasks
            .done
            .iter()
            .map(|t| (t.number, t.archived))
            .collect::<Vec<_>>()
    };
    tick("#5", true, BOUNDARY - 1);
    tick("#6", true, BOUNDARY);
    // No processed meeting yet: there is no boundary, so nothing is archived.
    assert_eq!(archived(), [(5, false), (6, false), (7, false)]);

    rig.store
        .lock()
        .unwrap()
        .create_meeting(&Meeting {
            id: "later".into(),
            title: "Later".into(),
            started_unix_ms: BOUNDARY,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: "later".into(),
        })
        .unwrap();
    rig.store
        .lock()
        .unwrap()
        .set_report_settings(
            "later",
            &store::ReportSettings {
                cycle_id: Some("NOMAD".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let work = rig.root.join("later").join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join(queue::draft::DRAFT_FILE), "{}").unwrap();

    // Before the boundary: archived. At it: not. Closed without a tick: never.
    assert_eq!(archived(), [(5, true), (6, false), (7, false)]);
    // An open issue ticked before the boundary moves to the done list, already archived.
    tick("#9", true, BOUNDARY - 1);
    assert_eq!(archived(), [(5, true), (6, false), (7, false), (9, true)]);
    // A tick taken back is not archived.
    tick("#5", false, BOUNDARY - 1);
    assert_eq!(archived()[0], (5, false));
}

#[test]
fn a_task_always_serialises_the_archived_flag() {
    for archived in [false, true] {
        let task = TaskDto {
            number: 1,
            title: "t".into(),
            assignee: None,
            url: None,
            meeting: None,
            archived,
        };
        assert_eq!(serde_json::to_value(&task).unwrap()["archived"], archived);
    }
}

/// A meeting of the cycle published into the clone, with the given task items.
fn published_meeting(lab: &Lab, folder: &str, meeting_id: &str, tasks: &[(&str, &str)]) {
    let dir = lab.repo().root().join("meetings/NOMAD").join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    let items = tasks
        .iter()
        .map(|(id, text)| task(id, text, None, None))
        .collect();
    std::fs::write(
        dir.join("meeting.json"),
        serde_json::to_vec_pretty(&fixture_draft(meeting_id, items, vec![]).to_value()).unwrap(),
    )
    .unwrap();
}

#[test]
fn many_closed_issues_find_their_text_with_one_read_of_each_meeting() {
    let (rig, lab) = Rig::local(None);
    published_meeting(
        &lab,
        "2026-11-06",
        "m-one",
        &[("a", "Order wheels"), ("b", "Paint it")],
    );
    published_meeting(&lab, "2026-11-13", "m-two", &[("c", "Test the arm")]);
    published_meeting(&lab, "2026-11-20", "m-three", &[("d", "Write the manual")]);
    let link = |number, meeting: &str, item: &str| IssueLink {
        number,
        meeting: meeting.into(),
        item: item.into(),
        open: false,
    };
    IssueCache {
        dues: Default::default(),
        repo: "owner/rover".into(),
        label: String::new(),
        fetched_unix_ms: Some(1_794_000_000_000),
        issues: vec![OpenIssue {
            number: 9,
            title: "Open one".into(),
            assignee: None,
            url: None,
        }],
        closed: vec![1, 2, 3, 4, 5],
        closed_known: true,
        links: vec![
            link(1, "m-one", "a"),
            link(2, "m-one", "b"),
            link(3, "m-two", "c"),
            link(4, "m-three", "d"),
            // An item the meeting does not have, and a meeting that is not in the clone.
            link(5, "m-two", "zzz"),
            IssueLink {
                number: 9,
                meeting: "m-three".into(),
                item: "d".into(),
                open: true,
            },
        ],
    }
    .save(&lab.repo().issue_cache_path("NOMAD").unwrap())
    .unwrap();

    let located = cycles::locate(&rig.publishing.env.repos(), "NOMAD")
        .unwrap()
        .unwrap();
    let meetings = located.repo.meetings_dir("NOMAD").unwrap();
    let built = build_tasks(&located, "NOMAD", Some(&meetings));
    let done: Vec<_> = built
        .dto
        .done
        .iter()
        .map(|t| (t.number, t.title.as_str()))
        .collect();
    assert_eq!(
        done,
        [
            (1, "Order wheels"),
            (2, "Paint it"),
            (3, "Test the arm"),
            (4, "Write the manual"),
            (5, "Issue #5"),
        ]
    );
    assert_eq!(built.dto.open[0].meeting.as_deref(), Some("m-three"));
    // Three meeting files, five closed issues, and the folder names wanted too: three reads.
    assert_eq!(built.scan.reads, 3);
    assert_eq!(built.scan.folders["m-two"], "2026-11-13");

    // The public entry points give the same answer, and a tick made under the folder name of
    // the meeting moves the open issue to the done list.
    assert_eq!(tasks_of(&located, "NOMAD").unwrap(), built.dto);
    rig.publishing
        .with_store(|s| s.set_task_done("NOMAD", "2026-11-20/d", true, None, 1))
        .unwrap();
    let ticked = rig.publishing.cycle_tasks("NOMAD").unwrap();
    assert!(ticked.open.is_empty());
    assert!(ticked.done.iter().any(|t| t.number == 9));
}

// ----- the store is free while GitHub is asked ---------------------------------------------------

#[test]
fn the_store_is_not_locked_while_the_visibility_is_probed_and_the_answer_is_kept() {
    let (rig, _lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
    let counted = calls.clone();
    *lock(&rig.publishing.probe) = Arc::new(move |_, _| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        entered_tx.lock().unwrap().send(()).unwrap();
        // Waits here, as a slow network would, until the test lets it go.
        let _ = release_rx.lock().unwrap().recv();
        RepoVisibility::NotPublic
    });

    let publishing = rig.publishing.clone();
    let planning = std::thread::spawn(move || publishing.plan(MEETING, &github_only()));
    entered_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the plan asks for the visibility");
    // The plan waits for GitHub now. Every other command must get the store at once.
    assert!(
        rig.store.try_lock().is_ok(),
        "the store is held while GitHub is asked"
    );
    assert!(rig.publishing.state().is_ok());
    release_tx.send(()).unwrap();
    let plan = planning.join().unwrap().unwrap();
    assert_eq!(plan.repo.visibility, "private");

    // The second plan, within 30 seconds, does not ask GitHub again.
    let again = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(again.repo.visibility, "private");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn queueing_and_confirming_ask_github_again_although_the_plan_remembers_private() {
    let (rig, lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.repo.visibility, "private");

    lab.github.set_visibility(REPO, Visibility::Public);
    // The preview may be up to 30 seconds old.
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.repo.visibility, "private");
    // Publishing is not: it sees the repository as it is now and queues nothing.
    let err = rig.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(err.code, "public_repo_unconfirmed");
    assert!(rig.ops().is_empty(), "nothing queued");
    assert!(!rig.meeting_dir().join("work/publish").exists());

    // Neither is the confirmation: the plan remembers private again, GitHub says public.
    lab.github.set_visibility(REPO, Visibility::Private);
    rig.publishing.visibility.invalidate();
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.repo.visibility, "private");
    lab.github.set_visibility(REPO, Visibility::Public);
    let confirm = rig.publishing.confirm_public_repo("NOMAD").unwrap();
    assert_eq!(confirm.visibility, "public");
}

#[test]
fn automatic_publishing_does_not_trust_the_remembered_visibility() {
    let (rig, lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let repos = rig.repos.lock().unwrap().clone();
    crate::cycles::set_target_rule(&repos, "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.repo.visibility, "private");

    lab.github.set_visibility(REPO, Visibility::Public);
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty(), "nothing queued");
}

#[test]
fn publishing_probes_the_visibility_with_the_store_free() {
    let (rig, _lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (counted, store) = (calls.clone(), rig.store.clone());
    *lock(&rig.publishing.probe) = Arc::new(move |_, _| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(
            store.try_lock().is_ok(),
            "the store is held while GitHub is asked"
        );
        RepoVisibility::NotPublic
    });
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn ticking_a_task_of_a_draft_queues_nothing_even_in_a_project_linked_to_github() {
    let gh = publishers::testing::FakeGithub::start();
    gh.add_repo(REPO, Visibility::Private);
    gh.require_token(TOKEN);
    let issue_num = gh.add_issue(REPO, "Design the mount", &[]);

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
    // The cache links the issue to the item of the meeting, as issue sync does.
    IssueCache {
        dues: Default::default(),
        repo: REPO.into(),
        label: String::new(),
        fetched_unix_ms: Some(1),
        issues: vec![OpenIssue {
            number: issue_num,
            title: "Design the mount".into(),
            assignee: None,
            url: None,
        }],
        closed: Vec::new(),
        closed_known: true,
        links: vec![IssueLink {
            number: issue_num,
            meeting: MEETING.into(),
            item: "i1".into(),
            open: true,
        }],
    }
    .save(&lab.repo().issue_cache_path("NOMAD").unwrap())
    .unwrap();
    let rig = Rig::new(
        lab.dir.path().join("recordings"),
        lab.repos().to_vec(),
        None,
    );
    crate::publish_secrets::set_github_token(rig.secrets.as_ref(), Some(&gh.api_base()), TOKEN)
        .unwrap();
    // A CreateIssue for the same item waits in the outbox.
    rig.store
        .lock()
        .unwrap()
        .enqueue_op(
            &store::NewOp {
                meeting_id: MEETING.into(),
                target: store::OutboxTarget::Issues,
                kind: store::OutboxKind::CreateIssue,
                op_key: "issue:i1".into(),
                payload: r#"{"cycle":"NOMAD"}"#.into(),
                after_op_key: None,
            },
            1,
        )
        .unwrap();
    assert_eq!(rig.ops().len(), 1);

    let key = format!("draft:{MEETING}/i1");
    assert!(!rig.publishing.sync_task_done("NOMAD", &key, true).unwrap());
    assert!(!rig.publishing.sync_task_done("NOMAD", &key, false).unwrap());
    // The guard comes before the project is even looked up.
    assert!(!rig.publishing.sync_task_done("NOPE", &key, false).unwrap());
    let ops = rig.ops();
    assert_eq!(ops.len(), 1, "{ops:?}");
    assert_eq!(ops[0].op_key, "issue:i1");
    assert_eq!(ops[0].state, OpState::Queued);
    assert!(gh.issues(REPO)[0].open, "the issue is left alone");
}

#[test]
fn the_environment_scrubs_every_secret_it_holds() {
    let (rig, _lab) = Rig::local(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    )));
    let hook = "https://discord.com/api/webhooks/123456789012345678/abcDEF_123-xyz";
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            hook,
        )
        .unwrap();
    rig.secrets
        .set(
            &crate::secrets::github_token_entry("https://api.github.com").unwrap(),
            "ghp_AppTokenValue0123456789",
        )
        .unwrap();
    let text = rig.publishing.env.scrub(&format!(
        "failed {hook} with ghp_AppTokenValue0123456789 and abcDEF_123-xyz"
    ));
    for secret in ["abcDEF_123-xyz", "ghp_AppTokenValue0123456789", hook] {
        assert!(!text.contains(secret), "{text}");
    }
}

// ----- a public repository, through the command layer -------------------------------------------

/// The repository of a publishers lab, registered as the application would, with a token.
fn gated(visibility: Visibility) -> (Rig, PublishLab) {
    gated_with(LabOptions {
        visibility,
        discord: None,
        ..LabOptions::default()
    })
}

fn gated_with(options: LabOptions) -> (Rig, PublishLab) {
    let lab = PublishLab::new(options);
    let setting = CycleRepoSetting {
        id: "clone".into(),
        path: lab.clone_dir.to_string_lossy().into_owned(),
        remote: Some(lab.remote.to_string_lossy().into_owned()),
        kind: RepoKind::Clone,
        github_repo: None,
        github_api: None,
    };
    let mut repos = vec![setting];
    set_github_repo(
        &mut repos,
        "clone",
        Some(REPO),
        Some(&lab.github.api_base()),
    )
    .unwrap();
    let root = lab.tmp.path().join("recordings-app");
    let rig = Rig::with_notion_api(root, repos, None, Some(lab.notion.api_base()));
    crate::publish_secrets::set_github_token(
        rig.secrets.as_ref(),
        Some(&lab.github.api_base()),
        TOKEN,
    )
    .unwrap();
    (rig, lab)
}

#[test]
fn a_public_repository_is_refused_until_the_user_confirms_it() {
    let (rig, lab) = gated(Visibility::Public);
    rig.save_draft(&draft());

    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.repo.visibility, "public");
    assert!(!plan.repo.confirmed);
    assert_eq!(plan.blocks[0].code, "public_repo_unconfirmed");

    let err = rig.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(err.code, "public_repo_unconfirmed");
    assert!(rig.ops().is_empty(), "nothing queued");
    assert!(
        !rig.meeting_dir().join("work/publish").exists(),
        "nothing frozen"
    );

    let confirm = rig.publishing.confirm_public_repo("NOMAD").unwrap();
    assert_eq!((confirm.visibility, confirm.released), ("public", 0));
    assert_eq!(confirm.key.as_deref(), Some("127.0.0.1/owner/rover"));
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert!(
        plan.repo.confirmed && plan.blocks.is_empty(),
        "{:?}",
        plan.blocks
    );

    let published = rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(published.queued, 2, "the commit and the issue");
    assert_eq!(
        rig.tick().done,
        2,
        "{:?}",
        rig.publishing.state().unwrap().ops
    );
    assert_eq!(lab.github.issues(REPO).len(), 1);
    assert!(git(&lab.remote, &["ls-tree", "-r", "--name-only", "main"])
        .contains("meetings/NOMAD/2026-11-13/report.md"));
}

#[test]
fn the_public_repository_check_holds_when_the_user_switches_a_target_to_automatic() {
    let (rig, lab) = gated(Visibility::Public);
    rig.save_draft(&draft());
    let repos = || rig.repos.lock().unwrap().clone();
    // The default is on-approval: a completed draft publishes nothing by itself.
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);

    crate::cycles::set_target_rule(&repos(), "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.targets[0].mode, Some("auto"));
    // Automatic, but the repository is public and nobody confirmed it: nothing is queued,
    // nothing is frozen, nothing leaves the machine.
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty());
    assert!(!rig.meeting_dir().join("work/publish").exists());
    assert!(!git(&lab.remote, &["ls-tree", "-r", "--name-only", "main"]).contains("report.md"));
    // An explicit publication is refused as well.
    let err = rig.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(err.code, "public_repo_unconfirmed");

    // After the confirmation the rule works, and still queues no status change.
    rig.publishing.confirm_public_repo("NOMAD").unwrap();
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 2);
    assert_eq!(rig.tick().done, 2);

    // Off is absolute, also for a click.
    let (off, _lab) = gated(Visibility::Private);
    off.save_draft(&draft());
    let repos = off.repos.lock().unwrap().clone();
    crate::cycles::set_target_rule(&repos, "NOMAD", "github", Some(PublishMode::Off)).unwrap();
    let err = off.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(err.code, "nothing_to_publish");
    assert!(off.ops().is_empty());
}

#[test]
fn a_project_without_its_own_rule_publishes_by_the_global_rule() {
    let (rig, _lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let repos = || rig.repos.lock().unwrap().clone();
    // The project's explicit on-approval goes back to "use the global setting".
    crate::cycles::set_target_rule(&repos(), "NOMAD", "github", None).unwrap();
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.targets[0].mode, Some("on-approval"));
    assert_eq!(plan.targets[0].source, "global");
    assert_eq!(plan.targets[0].global, "on-approval");
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);

    // The global rule becomes automatic: the same project now publishes by itself.
    rig.global.lock().unwrap().github = PublishMode::Auto;
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.targets[0].mode, Some("auto"));
    assert_eq!(plan.targets[0].source, "global");
    assert_eq!(plan.targets[0].global, "auto");
    // The contract the UI reads: every target row carries source and global.
    let json = serde_json::to_value(&plan).unwrap();
    for row in json["targets"].as_array().unwrap() {
        assert!(
            row["source"].is_string() && row["global"].is_string(),
            "{row}"
        );
    }
    assert_eq!(json["targets"][0]["global"], "auto");
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 2);
}

#[test]
fn the_global_off_blocks_inheriting_projects_and_an_explicit_project_rule_still_wins() {
    let (rig, _lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let repos = || rig.repos.lock().unwrap().clone();
    crate::cycles::set_target_rule(&repos(), "NOMAD", "github", None).unwrap();
    rig.global.lock().unwrap().github = PublishMode::Off;
    let err = rig.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(err.code, "nothing_to_publish");
    assert!(rig.ops().is_empty());

    // The project overrides the global off with its own rule.
    crate::cycles::set_target_rule(&repos(), "NOMAD", "github", Some(PublishMode::OnApproval))
        .unwrap();
    let plan = rig.publishing.plan(MEETING, &github_only()).unwrap();
    assert_eq!(plan.targets[0].mode, Some("on-approval"));
    assert_eq!(plan.targets[0].source, "project");
    assert_eq!(plan.targets[0].global, "off");
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(rig.tick().done, 2);
}

#[test]
fn a_private_repository_needs_no_confirmation() {
    let (rig, lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let result = rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(result.plan.repo.visibility, "private");
    assert_eq!(rig.tick().done, 2);
    assert_eq!(lab.github.issues(REPO)[0].assignees, ["alex-gh"]);
    // The state the UI is told about holds no secret.
    let state = serde_json::to_string(&rig.publishing.state().unwrap()).unwrap();
    assert!(!state.contains(TOKEN), "{state}");
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|o| o.state == OpState::Done)
            .count(),
        2
    );
    let _ = Repo::open(&lab.clone_dir).unwrap();
}

// ----- corrections to a published meeting ---------------------------------------------------------

/// A published meeting in a private repository: the commit and the issue are done.
fn published_rig() -> (Rig, PublishLab) {
    let (rig, lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(rig.tick().done, 2);
    (rig, lab)
}

fn remote_paths(lab: &PublishLab) -> String {
    git(&lab.remote, &["ls-tree", "-r", "--name-only", "main"])
}

#[test]
fn a_correction_needs_a_published_meeting_and_a_sensible_note() {
    let (rig, _lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    let err = rig
        .publishing
        .add_correction(MEETING, "Moved.", None, None, None)
        .unwrap_err();
    assert_eq!(err.code, "not_published");
    assert!(!rig.meeting_dir().join("work/corrections.json").exists());

    rig.publishing.publish(MEETING, &github_only()).unwrap();
    rig.tick();
    let add = |text: &str, item: Option<&str>, issue: Option<&str>, date: Option<&str>| {
        rig.publishing
            .add_correction(MEETING, text, item, issue, date)
    };
    assert_eq!(add("   ", None, None, None).unwrap_err().code, "invalid");
    assert_eq!(
        add("x", Some("i9"), None, None).unwrap_err().code,
        "not_found"
    );
    assert_eq!(
        add("x", None, Some("twelve"), None).unwrap_err().code,
        "invalid"
    );
    assert_eq!(
        add("x", None, Some("#0"), None).unwrap_err().code,
        "invalid"
    );
    assert_eq!(
        add("x", None, None, Some("16.11.2026")).unwrap_err().code,
        "invalid"
    );
    let too_long = "x".repeat(2001);
    assert_eq!(
        add(&too_long, None, None, None).unwrap_err().code,
        "invalid"
    );
    assert!(
        !rig.meeting_dir().join("work/corrections.json").exists(),
        "nothing was written for a refused note"
    );

    // 12 and #12 are the same issue, the date can be given, and ids count up.
    let view = add("First.", Some("i1"), Some("12"), Some("2026-11-15")).unwrap();
    assert_eq!(view.corrections[0].id, "c1");
    assert_eq!(view.corrections[0].issue.as_deref(), Some("#12"));
    assert_eq!(view.corrections[0].date, "2026-11-15");
    let view = add("Second.", None, None, None).unwrap();
    assert_eq!(view.corrections[1].id, "c2");
    assert_eq!(view.corrections[1].date.len(), 10);
    assert!(view.locked && view.in_repository);
    assert_eq!(view.rule, "on-approval");
    // The draft itself is untouched and still locked.
    assert!(ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING).is_err());
}

#[test]
fn a_correction_waits_for_the_user_then_goes_out_as_a_file_and_an_issue_comment() {
    let (rig, lab) = published_rig();
    let view = rig
        .publishing
        .add_correction(MEETING, "The mount is redesigned.", Some("i1"), None, None)
        .unwrap();
    // On approval: written, not queued.
    assert_eq!(view.corrections[0].state, "local");
    assert!(view.corrections[0].can_delete);
    assert_eq!(rig.ops().len(), 2, "only the meeting's own operations");

    let result = rig.publishing.publish_corrections(MEETING, &[]).unwrap();
    assert_eq!(result.queued, 2);
    let state = rig.publishing.state().unwrap();
    let labels: Vec<_> = state.ops.iter().map(|o| o.label.as_str()).collect();
    assert!(
        labels.contains(&"Add the correction c1 to the repository"),
        "{labels:?}"
    );
    assert!(labels.contains(&"Comment the correction on its issue"));
    assert_eq!(result.corrections.corrections[0].state, "queued");
    assert!(!result.corrections.corrections[0].can_delete);

    assert_eq!(
        rig.tick().done,
        2,
        "{:?}",
        rig.publishing.state().unwrap().ops
    );
    let view = rig.publishing.list_corrections(MEETING).unwrap();
    let c = &view.corrections[0];
    assert_eq!(c.state, "published");
    assert_eq!(c.file_name.as_deref(), Some("corrections.md"));
    assert!(c
        .url
        .as_deref()
        .unwrap()
        .ends_with("meetings/NOMAD/2026-11-13/corrections.md"));
    assert_eq!(c.comment.as_ref().unwrap().state, "done");
    assert!(remote_paths(&lab).contains("meetings/NOMAD/2026-11-13/corrections.md"));
    assert_eq!(lab.github.issues(REPO)[0].comments.len(), 1);

    // Part of the record now: it cannot be deleted, and publishing again queues nothing.
    assert_eq!(
        rig.publishing
            .delete_correction(MEETING, "c1")
            .unwrap_err()
            .code,
        "correction_queued"
    );
    let again = rig
        .publishing
        .publish_corrections(MEETING, &["c1".into()])
        .unwrap();
    assert_eq!(again.queued, 0);
    assert_eq!(
        rig.publishing
            .publish_corrections(MEETING, &[])
            .unwrap_err()
            .code,
        "nothing_to_publish"
    );

    // A second one is a second file; a note that was never queued can still be deleted.
    rig.publishing
        .add_correction(MEETING, "Another.", None, None, None)
        .unwrap();
    rig.publishing.publish_corrections(MEETING, &[]).unwrap();
    assert_eq!(rig.tick().done, 1, "no issue, so no comment");
    assert!(remote_paths(&lab).contains("meetings/NOMAD/2026-11-13/corrections-2.md"));
    rig.publishing
        .add_correction(MEETING, "Never mind.", None, None, None)
        .unwrap();
    let view = rig.publishing.delete_correction(MEETING, "c3").unwrap();
    assert_eq!(view.corrections.len(), 2);
    assert_eq!(
        rig.publishing
            .delete_correction(MEETING, "c3")
            .unwrap_err()
            .code,
        "not_found"
    );
    // The file on disk follows.
    let file = CorrectionsFile::read(&rig.meeting_dir().join("work/corrections.json"))
        .unwrap()
        .unwrap();
    assert_eq!(file.corrections.len(), 2);
}

#[test]
fn the_rule_decides_whether_a_correction_is_queued_when_it_is_written() {
    let (rig, lab) = published_rig();
    let repos = rig.repos.lock().unwrap().clone();
    crate::cycles::set_target_rule(&repos, "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
    let view = rig
        .publishing
        .add_correction(MEETING, "Automatic.", Some("i1"), None, None)
        .unwrap();
    assert_eq!(view.rule, "auto");
    assert_eq!(view.corrections[0].state, "queued");
    assert_eq!(rig.tick().done, 2);
    assert!(remote_paths(&lab).contains("corrections.md"));

    // Off: written and kept, never published, not even when asked.
    crate::cycles::set_target_rule(&repos, "NOMAD", "github", Some(PublishMode::Off)).unwrap();
    let view = rig
        .publishing
        .add_correction(MEETING, "Off.", None, None, None)
        .unwrap();
    assert_eq!(view.corrections[1].state, "local");
    let err = rig
        .publishing
        .publish_corrections(MEETING, &[])
        .unwrap_err();
    assert_eq!(err.code, "nothing_to_publish");
    assert_eq!(
        rig.ops()
            .iter()
            .filter(|o| o.op_key.starts_with("correction"))
            .count(),
        2
    );
}

#[test]
fn a_correction_for_a_repository_that_became_public_waits_for_the_confirmation() {
    let (rig, lab) = published_rig();
    lab.github.set_visibility(REPO, Visibility::Public);
    rig.publishing
        .add_correction(MEETING, "Moved.", None, None, None)
        .unwrap();
    let err = rig
        .publishing
        .publish_corrections(MEETING, &[])
        .unwrap_err();
    assert_eq!(err.code, "public_repo_unconfirmed");
    let view = rig.publishing.list_corrections(MEETING).unwrap();
    assert_eq!(view.corrections[0].state, "local");

    // Automatic does not get around it: the note is written, nothing is queued.
    let repos = rig.repos.lock().unwrap().clone();
    crate::cycles::set_target_rule(&repos, "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
    let view = rig
        .publishing
        .add_correction(MEETING, "Auto.", None, None, None)
        .unwrap();
    assert!(view.corrections.iter().all(|c| c.state == "local"));
    assert!(!rig.ops().iter().any(|o| o.op_key.starts_with("correction")));

    rig.publishing.confirm_public_repo("NOMAD").unwrap();
    let result = rig.publishing.publish_corrections(MEETING, &[]).unwrap();
    assert_eq!(result.queued, 2, "both notes, a file each");
}

#[test]
fn a_discord_only_publication_has_no_repository_for_corrections() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    )));
    rig.save_draft(&draft());
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            "http://127.0.0.1:9/api/webhooks/123456789012345678/abcDEF_123-xyz",
        )
        .unwrap();
    rig.publishing
        .publish(MEETING, &["discord".to_string()])
        .unwrap();
    // Mark the Discord post as done so the meeting is published (locked).
    let op = rig
        .store
        .lock()
        .unwrap()
        .claim_next_op(rig.publishing.env.now_ms(), &[])
        .unwrap()
        .unwrap();
    rig.store
        .lock()
        .unwrap()
        .complete_op(op.id, r#"{"posted":true}"#, rig.publishing.env.now_ms())
        .unwrap();
    let view = rig
        .publishing
        .add_correction(MEETING, "Moved.", None, None, None)
        .unwrap();
    assert!(view.locked && !view.in_repository);
    let err = rig
        .publishing
        .publish_corrections(MEETING, &[])
        .unwrap_err();
    assert_eq!(err.code, "not_in_repository");
}

fn edit_report(rig: &Rig, text: &str) {
    crate::draft_commands::save_report_override(&rig.meeting_dir(), text).unwrap();
}

fn remote_file(lab: &PublishLab, name: &str) -> String {
    git(
        &lab.remote,
        &["show", &format!("main:meetings/NOMAD/2026-11-13/{name}")],
    )
}

#[test]
fn a_report_update_needs_a_published_meeting_and_something_the_user_wrote() {
    let (rig, _lab) = gated(Visibility::Private);
    rig.save_draft(&draft());
    edit_report(&rig, "# Mine\n");
    assert_eq!(
        rig.publishing
            .publish_report_update(MEETING)
            .unwrap_err()
            .code,
        "not_published"
    );
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(rig.tick().done, 2);
    // The published report is the edited one already: nothing to send.
    let same = rig.publishing.publish_report_update(MEETING).unwrap();
    assert!(same.up_to_date && same.queued == 0);
    // Without a hand edit a re-rendered report is not an update, for either command.
    crate::draft_commands::clear_report_override(&rig.meeting_dir()).unwrap();
    let none = rig.publishing.publish_report_update(MEETING).unwrap();
    assert!(none.up_to_date && none.queued == 0);
    let none = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(none.up_to_date && none.queued == 0, "{none:?}");
}

#[test]
fn report_updates_are_numbered_files_and_going_back_to_an_old_text_is_a_new_file() {
    let (rig, lab) = published_rig();
    let long = format!("# A\n\n{}", "A long line of the report.\n".repeat(300));
    edit_report(&rig, &long);
    let first = rig.publishing.publish_report_update(MEETING).unwrap();
    assert_eq!((first.queued, first.up_to_date), (1, false));
    // Asked again before it ran: nothing new, and the same text is not "queued" twice.
    assert!(
        rig.publishing
            .publish_report_update(MEETING)
            .unwrap()
            .up_to_date
    );
    assert_eq!(rig.tick().done, 1);
    // The update file starts with the title of the update, then the whole report.
    let first_file = remote_file(&lab, "report-update.md");
    assert!(first_file.starts_with("# Update to the meeting from"));
    assert!(first_file.trim_end().ends_with(long.trim_end()));

    edit_report(&rig, "# B\n");
    assert_eq!(
        rig.publishing
            .publish_report_update(MEETING)
            .unwrap()
            .queued,
        1
    );
    assert_eq!(rig.tick().done, 1);
    assert!(remote_file(&lab, "report-update-2.md")
        .trim_end()
        .ends_with("# B"));

    // A again: the newest file in the repository must be A, not the old B.
    edit_report(&rig, &long);
    assert_eq!(
        rig.publishing
            .publish_report_update(MEETING)
            .unwrap()
            .queued,
        1
    );
    assert_eq!(rig.tick().done, 1);
    assert!(remote_file(&lab, "report-update-3.md")
        .trim_end()
        .ends_with(long.trim_end()));
    assert!(rig
        .ops()
        .iter()
        .any(|o| o.op_key == "report-update:3" && o.state == OpState::Done));
    // No correction note was written.
    assert!(!rig.meeting_dir().join("work/corrections.json").exists());
}

#[test]
fn the_report_alias_and_the_meeting_update_share_one_path_so_the_report_is_sent_once() {
    let (rig, _lab) = published_rig();
    edit_report(&rig, "# Edited\n");
    let first = rig.publishing.publish_report_update(MEETING).unwrap();
    assert_eq!((first.queued, first.up_to_date), (1, false));
    // The new command sees the group the alias queued: nothing more to send.
    let again = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(again.up_to_date && again.queued == 0, "{again:?}");
    assert_eq!(rig.tick().done, 1);
    let keys: Vec<String> = rig.ops().iter().map(|o| o.op_key.clone()).collect();
    assert_eq!(
        keys.iter()
            .filter(|k| k.starts_with("report-update:"))
            .count(),
        1,
        "{keys:?}"
    );
    // After it went out the alias has nothing new either.
    assert!(
        rig.publishing
            .publish_report_update(MEETING)
            .unwrap()
            .up_to_date
    );
}

#[test]
fn the_report_only_command_leaves_task_edits_for_the_meeting_update() {
    let (rig, _lab) = published_rig();
    let mut edited = draft();
    edited.items[0].text = "A reworded task".into();
    rig.save_draft(&edited);
    edit_report(&rig, "# Edited\n");
    let alias = rig.publishing.publish_report_update(MEETING).unwrap();
    assert_eq!(alias.queued, 1);
    let keys: Vec<String> = rig.ops().iter().map(|o| o.op_key.clone()).collect();
    assert!(
        !keys.iter().any(|k| k.starts_with("issue-update:")),
        "{keys:?}"
    );
    // The task edit is still unsent, and the report is not sent a second time.
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan.update.unwrap().unsent_changes);
    let update = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(update.queued >= 1, "{update:?}");
    // The full update replaces the queued report file by its own: one live report file only.
    let live_reports = rig
        .ops()
        .iter()
        .filter(|o| o.op_key.starts_with("report-update:") && o.state != OpState::Cancelled)
        .count();
    assert_eq!(live_reports, 1);
    assert!(rig.ops().iter().any(|o| o.op_key == "issue-update:2:i1"));
}

#[test]
fn a_newer_report_update_replaces_one_that_did_not_go_out() {
    let (rig, lab) = published_rig();
    edit_report(&rig, "# A\n");
    rig.publishing.publish_report_update(MEETING).unwrap();
    edit_report(&rig, "# B\n");
    let second = rig.publishing.publish_report_update(MEETING).unwrap();
    assert_eq!(second.queued, 1);
    let ops = rig.ops();
    let state_of = |key: &str| ops.iter().find(|o| o.op_key == key).map(|o| o.state);
    assert_eq!(state_of("report-update:1"), Some(OpState::Cancelled));
    assert_eq!(state_of("report-update:2"), Some(OpState::Queued));
    assert_eq!(rig.tick().done, 1);
    assert!(remote_file(&lab, "report-update-2.md").contains("# B"));
    assert!(!remote_paths(&lab).contains("report-update.md"));
    // A third text after a cancellation in the middle gets a fresh number.
    edit_report(&rig, "# C\n");
    assert_eq!(
        rig.publishing
            .publish_report_update(MEETING)
            .unwrap()
            .queued,
        1
    );
    assert!(rig.ops().iter().any(|o| o.op_key == "report-update:3"));
}

#[test]
fn a_report_update_of_a_discord_only_meeting_goes_to_discord_and_the_inbox_is_refused() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    )));
    rig.save_draft(&draft());
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            "http://127.0.0.1:9/api/webhooks/123456789012345678/abcDEF_123-xyz",
        )
        .unwrap();
    rig.publishing
        .publish(MEETING, &["discord".to_string()])
        .unwrap();
    let op = rig
        .store
        .lock()
        .unwrap()
        .claim_next_op(rig.publishing.env.now_ms(), &[])
        .unwrap()
        .unwrap();
    rig.store
        .lock()
        .unwrap()
        .complete_op(op.id, r#"{"posted":true}"#, rig.publishing.env.now_ms())
        .unwrap();
    edit_report(&rig, "# Mine\n");
    // No repository holds the file: the report-only command has nothing to send ...
    let alias = rig.publishing.publish_report_update(MEETING).unwrap();
    assert!(alias.up_to_date && alias.queued == 0);
    assert_eq!(rig.ops().len(), 1, "nothing was queued");
    // ... and the full update goes to Discord only.
    let update = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert_eq!(update.targets, vec!["discord"]);
    let keys: Vec<String> = rig.ops().iter().map(|o| o.op_key.clone()).collect();
    assert!(keys.contains(&"discord-update:1".to_string()), "{keys:?}");
    assert!(
        !keys.iter().any(|k| k.starts_with("report-update:")),
        "{keys:?}"
    );

    let (rig, lab) = Rig::local(None);
    lab.repo().create_cycle(&Cycle::inbox()).unwrap();
    let mut d = draft();
    d.cycle = cycle_store::INBOX_ID.to_string();
    rig.save_draft(&d);
    assert_eq!(
        rig.publishing
            .publish_report_update(MEETING)
            .unwrap_err()
            .code,
        "inbox"
    );
}

#[test]
fn the_corrections_the_interface_gets_hold_no_secret() {
    let (rig, _lab) = published_rig();
    rig.publishing
        .add_correction(MEETING, "Moved.", Some("i1"), None, None)
        .unwrap();
    rig.publishing.publish_corrections(MEETING, &[]).unwrap();
    rig.tick();
    let view = serde_json::to_string(&rig.publishing.list_corrections(MEETING).unwrap()).unwrap();
    assert!(!view.contains(TOKEN), "{view}");
    assert!(view.contains("\"canDelete\":false"));
}

// ----- Stage 7: Notion export, re-export and Discord bot ----------------------------------------

fn rig_with_apis(
    cycle: Cycle,
    notion_api: Option<String>,
    discord_api: Option<String>,
) -> (Rig, Lab) {
    let lab = Lab::new();
    lab.make_cycle("NOMAD");
    lab.repo().save_cycle(&cycle).unwrap();
    let bare = lab.dir.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare"]);
    let bare_url = bare.to_string_lossy().to_string();
    git(lab.repo().root(), &["add", "-A"]);
    git(
        lab.repo().root(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    );
    git(lab.repo().root(), &["remote", "add", "origin", &bare_url]);
    git(lab.repo().root(), &["push", "-u", "origin", "HEAD"]);
    let mut repo_list = lab.repos().to_vec();
    repo_list[0].remote = Some(bare_url);
    let root = lab.dir.path().join("recordings");
    std::fs::create_dir_all(root.join(MEETING).join("work")).unwrap();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    store
        .lock()
        .unwrap()
        .create_meeting(&Meeting {
            id: MEETING.into(),
            title: "Weekly".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: MEETING.into(),
        })
        .unwrap();
    let repos = Arc::new(Mutex::new(repo_list));
    let secrets = Arc::new(MemorySecrets::default());
    let (r, root2) = (repos.clone(), root.clone());
    let mut env = AppEnv::new(
        move || r.lock().unwrap().clone(),
        move || root2.clone(),
        secrets.clone(),
    );
    if let Some(api) = notion_api {
        env = env.with_notion_api(api);
    }
    if let Some(api) = discord_api {
        env = env.with_discord_api(api);
    }
    let env = Arc::new(env);
    let key = env.context("NOMAD").unwrap().repo_key().unwrap();
    store
        .lock()
        .unwrap()
        .confirm_repo(&key, "unknown", 1)
        .unwrap();
    let publishing = Publishing::new(store.clone(), env);
    let rig = Rig {
        _keep: None,
        root,
        repos,
        global: Default::default(),
        secrets,
        store,
        publishing,
    };
    (rig, lab)
}

#[test]
fn notion_export_and_reexport_are_idempotent_preserve_status_and_respect_trash() {
    use publishers::testing::notion::DATABASE_ID;
    use publishers::testing::FakeNotion;

    let notion = FakeNotion::start();
    let mut cycle = fixture_cycle(Some(PublishMode::OnApproval), None);
    cycle.targets.notion = Some(cycle_store::NotionTarget {
        token: "cred:notion/nomad".into(),
        database: DATABASE_ID.into(),
        data_source: None,
        publish: Some(PublishMode::OnApproval),
        properties: cycle_store::NotionProperties {
            title: "Name".into(),
            key: "BBB key".into(),
            assignee: Some("Assignee".into()),
            due: Some("Due".into()),
            status: Some("Status".into()),
            status_value: Some("Not started".into()),
            meeting: Some("Meeting".into()),
            cycle: None,
        },
    });
    let (rig, _lab) = rig_with_apis(cycle, Some(notion.api_base()), None);
    rig.save_draft(&draft());

    // Cannot re-export before the meeting is published.
    assert_eq!(
        rig.publishing.reexport_notion(MEETING).unwrap_err().code,
        "not_published"
    );

    // Without a token, planning reports notion_token_missing.
    let blocked = rig
        .publishing
        .plan(MEETING, &["notion".to_string()])
        .unwrap();
    assert_eq!(blocked.blocks[0].code, "notion_token_missing");

    // Store the Notion token and inspect the plan.
    let token = notion.token();
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:notion/nomad").unwrap(),
            &token,
        )
        .unwrap();
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(plan.summary.notion.len(), 1);
    assert_eq!(plan.summary.notion[0].item_id, "i1");
    assert!(plan.summary.notion[0].existing_url.is_none());
    let notion_target = plan.targets.iter().find(|t| t.target == "notion").unwrap();
    assert_eq!(notion_target.mode, Some("on-approval"));
    assert!(notion_target.available);

    // Publish to Notion: creates 1 page and records external_refs.
    let first = rig
        .publishing
        .publish(MEETING, &["notion".to_string()])
        .unwrap();
    assert_eq!(first.queued, 1);
    assert_eq!(rig.tick().done, 1);
    let pages = notion.pages();
    assert_eq!(pages.len(), 1);
    let page_id = pages[0].id.clone();
    assert_eq!(pages[0].option("Status").as_deref(), Some("Not started"));

    // Plan now shows existingUrl from external_refs.
    let plan_after = rig
        .publishing
        .plan(MEETING, &["notion".to_string()])
        .unwrap();
    assert_eq!(
        plan_after.summary.notion[0].existing_url.as_deref(),
        Some(pages[0].url.as_str())
    );

    // A person changes Status in Notion to "In progress". Re-export updates without
    // recreating the page and keeps the person's status.
    notion.set_property(
        &page_id,
        "Status",
        serde_json::json!({"type": "status", "status": {"name": "In progress"}}),
    );
    let reexported = rig.publishing.reexport_notion(MEETING).unwrap();
    assert_eq!(reexported.queued, 1);
    assert_eq!(rig.tick().done, 1);
    assert_eq!(notion.pages().len(), 1);
    assert_eq!(
        notion.pages()[0].option("Status").as_deref(),
        Some("In progress")
    );

    // A person moves the page to trash: re-export reports removed=true and does not recreate it.
    notion.trash(&page_id);
    let after_trash = rig.publishing.reexport_notion(MEETING).unwrap();
    assert_eq!(after_trash.queued, 1);
    assert_eq!(rig.tick().done, 1);
    assert_eq!(notion.pages().len(), 1);
    let state = rig.publishing.state().unwrap();
    let last_notion = state
        .ops
        .iter()
        .rev()
        .find(|o| o.kind == "export_notion")
        .unwrap();
    assert_eq!(last_notion.result.as_ref().unwrap()["removed"], true);
    assert!(!serde_json::to_string(&state).unwrap().contains(&token));
}

#[test]
fn discord_bot_publishes_with_thread_and_edits_on_correction() {
    use publishers::testing::FakeDiscordBot;

    let bot = FakeDiscordBot::start();
    let mut cycle = fixture_cycle(Some(PublishMode::OnApproval), None);
    cycle.targets.discord = Some(cycle_store::DiscordTarget {
        webhook: None,
        bot: Some(cycle_store::DiscordBot {
            token: "cred:discord-bot/nomad".into(),
            guild: bot.guild_id(),
            channel: bot.channel_id(),
            thread: true,
            edit_on_correction: true,
        }),
        publish: Some(PublishMode::OnApproval),
        template: None,
    });
    let (rig, _lab) = rig_with_apis(cycle, None, Some(bot.api_base()));
    rig.save_draft(&draft());

    // Missing bot token blocks the plan with discord_bot_token_missing.
    let blocked = rig
        .publishing
        .plan(MEETING, &["discord".to_string()])
        .unwrap();
    assert_eq!(blocked.blocks[0].code, "discord_bot_token_missing");

    let token = bot.bot_token();
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord-bot/nomad").unwrap(),
            &token,
        )
        .unwrap();
    let plan = rig
        .publishing
        .plan(MEETING, &["github".to_string(), "discord".to_string()])
        .unwrap();
    assert!(plan.blocks.is_empty(), "{:?}", plan.blocks);
    assert!(plan.summary.discord);
    assert_eq!(plan.summary.discord_mode, Some("bot"));
    assert!(plan.summary.discord_thread);

    let published = rig
        .publishing
        .publish(MEETING, &["github".to_string(), "discord".to_string()])
        .unwrap();
    assert_eq!(published.queued, 2, "commit and Discord bot post");
    assert_eq!(rig.tick().done, 2);

    let msgs = bot.messages(&bot.channel_id());
    assert_eq!(msgs.len(), 1);
    let summary_id = msgs[0].id.clone();

    // Add and publish a correction: edits the bot summary and exposes discordEdit step.
    rig.publishing
        .add_correction(MEETING, "Updated mount deadline.", None, None, None)
        .unwrap();
    let corr_pub = rig.publishing.publish_corrections(MEETING, &[]).unwrap();
    assert_eq!(corr_pub.queued, 2, "correction file and Discord edit");
    assert!(corr_pub.corrections.corrections[0].discord_edit.is_some());
    assert!(!corr_pub.corrections.corrections[0].can_delete);

    assert_eq!(rig.tick().done, 2);
    let view = rig.publishing.list_corrections(MEETING).unwrap();
    let edit_step = view.corrections[0].discord_edit.as_ref().unwrap();
    assert_eq!(edit_step.state, "done");
    assert_eq!(edit_step.result.as_ref().unwrap()["edited"], true);
    let updated_msgs = bot.messages(&bot.channel_id());
    assert_eq!(updated_msgs[0].id, summary_id);
    assert!(updated_msgs[0].content.contains("Updated mount deadline."));

    // Neither the outbox state nor the corrections view contains the bot token.
    let outbox_json = serde_json::to_string(&rig.publishing.state().unwrap()).unwrap();
    let corr_json = serde_json::to_string(&view).unwrap();
    assert!(!outbox_json.contains(&token));
    assert!(!corr_json.contains(&token));
}

#[test]
fn local_only_project_with_auto_github_plans_no_ops_and_keeps_draft_editable() {
    let (rig, _lab) = Rig::local(Some(fixture_cycle(Some(PublishMode::Auto), None)));
    rig.save_draft(&draft());

    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty());

    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(!plan.locked);
    assert!(!plan.summary.commit);
    let gh = plan.targets.iter().find(|t| t.target == "github").unwrap();
    assert!(!gh.configured);
    assert!(!gh.available);
    assert!(ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING).is_ok());
}

#[test]
fn meetings_of_the_inbox_are_never_published() {
    let (rig, lab) = Rig::local(None);
    lab.repo().create_cycle(&Cycle::inbox()).unwrap();
    let mut d = draft();
    d.cycle = cycle_store::INBOX_ID.to_string();
    rig.save_draft(&d);

    let e = rig.publishing.publish(MEETING, &github_only()).unwrap_err();
    assert_eq!(e.code, "inbox");
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(!rig.publishing.cycle_has_auto_target(cycle_store::INBOX_ID));
    assert!(rig.ops().is_empty());
}

/// Folders a local copy may not go to, as the command finds them.
fn protected_of(rig: &Rig) -> Protected {
    Protected {
        refused: vec![rig.root.parent().unwrap().join("appdata")],
        left_out: vec![rig.root.clone()],
    }
}

fn set_local_folder(rig: &Rig, folder: &std::path::Path) {
    rig.store
        .lock()
        .unwrap()
        .set_project_prefs(&store::ProjectPrefs {
            cycle_id: "NOMAD".into(),
            local_save_dir: folder.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn a_project_that_publishes_nowhere_approves_locally_and_an_edit_needs_a_new_approval() {
    let (rig, lab) = Rig::local(None);
    rig.save_draft(&draft());
    let before = rig.publishing.plan(MEETING, &[]).unwrap();
    let approval = before.approval.expect("nothing to publish to");
    assert_eq!((approval.approved_unix_ms, approval.changed), (None, false));

    let folder = lab.dir.path().join("kept").join("notes");
    set_local_folder(&rig, &folder);
    let done = rig
        .publishing
        .approve(MEETING, Ok(protected_of(&rig)))
        .unwrap();
    assert_eq!(done.folder_problem, None);
    let approval = done.plan.approval.unwrap();
    assert!(approval.approved_unix_ms.is_some() && !approval.changed);
    assert!(!done.plan.locked, "the draft stays editable");

    // Nothing leaves the machine: no operation, ever.
    assert!(rig.ops().is_empty());
    assert_eq!(rig.tick().done, 0);
    let row = rig.store.lock().unwrap().get_publication(MEETING).unwrap();
    assert_eq!(row.as_ref().unwrap().report_url, None);

    // The same files as publishing freezes, and the copy of them.
    let snapshot = rig.meeting_dir().join("work/publish/1");
    let copy = folder.join("approved").join(MEETING);
    for file in ["meeting.json", "report.md"] {
        assert_eq!(
            std::fs::read(copy.join(file)).unwrap(),
            std::fs::read(snapshot.join(file)).unwrap(),
            "{file}"
        );
    }

    let mut d = draft();
    d.summary = "Changed after the approval".into();
    rig.save_draft(&d);
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan.approval.unwrap().changed);
    assert!(
        !std::fs::read_to_string(snapshot.join("meeting.json"))
            .unwrap()
            .contains("Changed after"),
        "the approved version stays until the next approval"
    );

    // A file edited by hand is kept; the new approval goes next to it.
    std::fs::write(copy.join("report.md"), "my notes").unwrap();
    let again = rig
        .publishing
        .approve(MEETING, Ok(protected_of(&rig)))
        .unwrap();
    assert!(!again.plan.approval.unwrap().changed);
    assert_eq!(
        std::fs::read_to_string(copy.join("report.md")).unwrap(),
        "my notes"
    );
    let second = folder.join("approved").join(format!("{MEETING}-2"));
    assert!(std::fs::read_to_string(second.join("meeting.json"))
        .unwrap()
        .contains("Changed after"));
}

#[test]
fn an_unsafe_local_folder_gets_no_copy() {
    let (rig, lab) = Rig::local(None);
    rig.save_draft(&draft());
    let base = lab.dir.path();
    for folder in [
        base.join("appdata").join("notes"),
        rig.root.join("notes"),
        base.join("kept").join("..").join("appdata"),
        PathBuf::from("relative"),
        PathBuf::from(r"\\server\share"),
    ] {
        set_local_folder(&rig, &folder);
        let done = rig
            .publishing
            .approve(MEETING, Ok(protected_of(&rig)))
            .unwrap();
        assert!(done.folder_problem.is_some(), "{}", folder.display());
        assert_eq!(done.copied_to, None);
    }
    assert!(!base.join("appdata").exists());
    assert!(!rig.root.join("notes").exists());
}

#[test]
fn a_disconnected_target_is_named_and_unknown_protected_folders_only_stop_the_copy() {
    let mut cycle = fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    );
    let (rig, lab) = Rig::local(Some(cycle.clone()));
    rig.save_draft(&draft());
    let approval = rig.publishing.plan(MEETING, &[]).unwrap().approval.unwrap();
    assert_eq!(approval.disconnected, ["github", "discord"]);

    cycle.targets = Default::default();
    lab.repo().save_cycle(&cycle).unwrap();
    let folder = lab.dir.path().join("kept");
    set_local_folder(&rig, &folder);
    let done = rig
        .publishing
        .approve(
            MEETING,
            Err(IpcError::new("internal", "no documents folder")),
        )
        .unwrap();
    assert_eq!(done.folder_problem.as_deref(), Some("no documents folder"));
    let approval = done.plan.approval.unwrap();
    assert!(approval.approved_unix_ms.is_some() && approval.disconnected.is_empty());
    assert!(!folder.exists());
}

#[test]
fn approving_locally_records_the_finished_tasks_of_approved_changes() {
    let (rig, _lab) = Rig::local(None);
    let mut d = draft();
    d.status_proposals = vec![
        automatic("s1", "2026-11-10/t1"),
        proposal(
            "s2",
            "2026-11-10/t2",
            ProposedStatus::Done,
            Decision::Proposed,
        ),
    ];
    rig.save_draft(&d);
    assert!(done_tasks(&rig).is_empty());

    rig.publishing
        .approve(MEETING, Ok(protected_of(&rig)))
        .unwrap();
    assert_eq!(done_tasks(&rig), ["2026-11-10/t1"]);
    assert!(rig.ops().is_empty());
}

/// A second approved meeting of NOMAD whose snapshot lies at `snapshot` under the rig.
fn add_approved_meeting(rig: &Rig, id: &str, snapshot: &str) {
    let store = rig.store.lock().unwrap();
    store
        .create_meeting(&store::Meeting {
            id: id.into(),
            title: id.into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: store::MeetingState::Stopped,
            dir: id.into(),
        })
        .unwrap();
    store
        .set_report_settings(
            id,
            &store::ReportSettings {
                cycle_id: Some("NOMAD".into()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .put_publication(&store::Publication {
            meeting_id: id.into(),
            cycle_id: "NOMAD".into(),
            folder: None,
            repo_key: None,
            commit_sha: None,
            report_url: None,
            snapshot_dir: snapshot.into(),
            published_unix_ms: Some(1),
        })
        .unwrap();
}

#[test]
fn approving_again_after_a_rejection_opens_the_task_again() {
    let (rig, _lab) = Rig::local(None);
    let mut d = draft();
    d.status_proposals = vec![
        automatic("s1", "2026-11-10/t1"),
        automatic("s2", "2026-11-10/t2"),
    ];
    rig.save_draft(&d);
    let approve = || {
        rig.publishing
            .approve(MEETING, Ok(protected_of(&rig)))
            .unwrap()
    };
    approve();
    assert_eq!(done_tasks(&rig), ["2026-11-10/t1", "2026-11-10/t2"]);
    // Ticked by the user since: not the approval's to take back.
    rig.store
        .lock()
        .unwrap()
        .set_task_done("NOMAD", "2026-11-10/t2", true, None, 1)
        .unwrap();

    // Another approved meeting of the same day finished t3 as well.
    d.status_proposals.push(automatic("s3", "2026-11-10/t3"));
    rig.save_draft(&d);
    approve();
    let other = rig.root.join("other-approved");
    std::fs::create_dir_all(&other).unwrap();
    let mut theirs = d.clone();
    theirs.status_proposals = vec![automatic("s9", "2026-11-10/t3")];
    std::fs::write(other.join("meeting.json"), theirs.to_value().to_string()).unwrap();
    add_approved_meeting(&rig, "other", "other-approved");

    for p in &mut d.status_proposals {
        p.decision = Decision::Rejected;
    }
    rig.save_draft(&d);
    approve();
    assert_eq!(done_tasks(&rig), ["2026-11-10/t2", "2026-11-10/t3"]);
}

#[test]
fn a_project_that_publishes_is_not_approved_locally() {
    let (rig, _lab) = Rig::with_local_remote(None);
    rig.save_draft(&draft());
    assert!(rig
        .publishing
        .plan(MEETING, &[])
        .unwrap()
        .approval
        .is_none());
    let e = rig
        .publishing
        .approve(MEETING, Ok(protected_of(&rig)))
        .unwrap_err();
    assert_eq!(e.code, "publishes");
    assert!(!rig.meeting_dir().join("work/publish").exists());
    assert!(rig
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .is_none());
}

fn stale_op(kind: OutboxKind, key: &str, after: Option<&str>) -> store::NewOp {
    store::NewOp {
        meeting_id: MEETING.to_string(),
        target: if kind == OutboxKind::PostDiscord {
            OutboxTarget::Discord
        } else {
            OutboxTarget::Github
        },
        kind,
        op_key: key.to_string(),
        payload:
            r#"{"cycle":"NOMAD","date":"2026-11-13","snapshot":"m/work/publish/1","files":[]}"#
                .to_string(),
        after_op_key: after.map(String::from),
    }
}

#[test]
fn startup_cleanup_cancels_unsent_local_commits_and_releases_their_dependents() {
    let (rig, lab) = Rig::local(Some(fixture_cycle(Some(PublishMode::Auto), None)));
    rig.save_draft(&draft());
    let store = rig.store.clone();
    let enqueue = |op: &store::NewOp| store.lock().unwrap().enqueue_op(op, 100).unwrap().0;
    let claim = || {
        store
            .lock()
            .unwrap()
            .claim_next_op(200, &[])
            .unwrap()
            .unwrap()
    };

    // Done and running operations are never touched.
    let done = enqueue(&stale_op(OutboxKind::CommitMeeting, "done", None));
    claim();
    store
        .lock()
        .unwrap()
        .complete_op(done.id, r#"{"pushed":false}"#, 201)
        .unwrap();
    let running = enqueue(&stale_op(OutboxKind::CommitMeeting, "running", None));
    claim();
    // A failed correction commit and a queued meeting commit with a waiting Discord post.
    let failed = enqueue(&stale_op(OutboxKind::CommitCorrection, "failed", None));
    claim();
    store
        .lock()
        .unwrap()
        .fail_op(failed.id, store::Failure::Permanent, "x", 202)
        .unwrap();
    let queued = enqueue(&stale_op(OutboxKind::CommitMeeting, "commit", None));
    let post = enqueue(&stale_op(
        OutboxKind::PostDiscord,
        "discord",
        Some("commit"),
    ));
    assert_eq!(post.after_id, Some(queued.id));

    // Queued and failed ones do not lock the draft; the running one does.
    assert_eq!(
        ensure_draft_unlocked(&store.lock().unwrap(), MEETING)
            .unwrap_err()
            .code,
        "published"
    );

    assert_eq!(rig.publishing.cleanup_unsent_local_ops().unwrap(), 2);
    let state = |id: i64| store.lock().unwrap().get_op(id).unwrap().unwrap();
    assert_eq!(state(queued.id).state, OpState::Cancelled);
    assert_eq!(state(failed.id).state, OpState::Cancelled);
    assert_eq!(state(done.id).state, OpState::Done);
    assert_eq!(state(running.id).state, OpState::Running);
    let post = state(post.id);
    assert_eq!((post.state, post.after_id), (OpState::Queued, None));
    // Idempotent.
    assert_eq!(rig.publishing.cleanup_unsent_local_ops().unwrap(), 0);

    // Once the project is linked to GitHub it is no longer local-only: its queued commit stays.
    let repo_id = lab.repos()[0].id.clone();
    set_github_repo(
        &mut rig.repos.lock().unwrap(),
        &repo_id,
        Some("owner/rover"),
        Some("https://api.github.com"),
    )
    .unwrap();
    let late = enqueue(&stale_op(OutboxKind::CommitMeeting, "late", None));
    assert_eq!(rig.publishing.cleanup_unsent_local_ops().unwrap(), 0);
    assert_eq!(state(late.id).state, OpState::Queued);
}

#[test]
fn auto_publish_without_a_stored_webhook_secret_freezes_nothing() {
    let (rig, _lab) = Rig::local(Some(fixture_cycle(
        Some(PublishMode::Off),
        Some(("cred:discord/nomad", PublishMode::Auto)),
    )));
    rig.save_draft(&draft());

    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty());
    assert!(!rig.meeting_dir().join("work/publish").exists());
    assert!(rig
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .is_none());
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let discord = plan.targets.iter().find(|t| t.target == "discord").unwrap();
    assert!(!discord.configured && !discord.available);
}

#[test]
fn a_local_only_commit_does_not_block_queueing_it_again_after_a_remote_is_linked() {
    let (rig, lab) = Rig::local(None);
    rig.save_draft(&draft());
    // A historical commit that only stayed on this computer.
    let (op, _) = rig
        .store
        .lock()
        .unwrap()
        .enqueue_op(&stale_op(OutboxKind::CommitMeeting, "commit", None), 1)
        .unwrap();
    rig.store.lock().unwrap().claim_next_op(2, &[]).unwrap();
    rig.store
        .lock()
        .unwrap()
        .complete_op(op.id, r#"{"pushed":false}"#, 3)
        .unwrap();
    assert!(ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING).is_ok());

    let bare = lab.dir.path().join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare"]);
    let url = bare.to_string_lossy().to_string();
    git(lab.repo().root(), &["remote", "add", "origin", &url]);
    rig.repos.lock().unwrap()[0].remote = Some(url);
    // A publication that is refused (the repository is not confirmed) or has no commit
    // (Discord only, nothing configured) leaves the historical commit exactly as it was.
    assert!(rig.publishing.publish(MEETING, &github_only()).is_err());
    assert!(rig
        .publishing
        .publish(MEETING, &["discord".to_string()])
        .is_err());
    let ops = rig.ops();
    assert_eq!(ops.len(), 1);
    assert_eq!((ops[0].id, ops[0].state), (op.id, OpState::Done));
    assert!(rig
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .is_none());

    let key = rig
        .publishing
        .env
        .context("NOMAD")
        .unwrap()
        .repo_key()
        .unwrap();
    rig.store
        .lock()
        .unwrap()
        .confirm_repo(&key, "unknown", 1)
        .unwrap();

    let result = rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(result.queued, 1, "the commit is queued again");
    let ops = rig.ops();
    assert_eq!(ops.len(), 1);
    assert_eq!((ops[0].id, ops[0].state), (op.id, OpState::Queued));
    // It runs and now pushes: the draft is locked, because something was sent.
    assert_eq!(rig.tick().done, 1);
    let done = rig.ops().remove(0);
    assert_eq!(done.state, OpState::Done);
    assert!(done.result.as_deref().unwrap().contains("\"pushed\":true"));
    assert_eq!(
        ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING)
            .unwrap_err()
            .code,
        "published"
    );
}

#[test]
fn auto_publish_with_a_notion_database_but_no_token_freezes_nothing() {
    let mut cycle = fixture_cycle(Some(PublishMode::Off), None);
    cycle.targets.notion = Some(cycle_store::NotionTarget {
        token: "cred:notion/nomad".into(),
        database: "0123456789abcdef0123456789abcdef".into(),
        data_source: None,
        publish: Some(PublishMode::Auto),
        properties: cycle_store::NotionProperties::default(),
    });
    let (rig, _lab) = Rig::local(Some(cycle));
    rig.save_draft(&draft());

    // The target is configured and automatic, yet the plan has no operation to queue.
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty());
    assert!(!rig.meeting_dir().join("work/publish").exists());
    assert!(rig
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .is_none());
}

#[test]
fn local_folder_auto_export_stays_independent_of_unconfigured_github() {
    let (rig, lab) = Rig::local(Some(fixture_cycle(Some(PublishMode::Auto), None)));
    rig.save_draft(&draft());

    // Auto-publishing does nothing for a local-only project.
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty());

    // Local-folder auto-export runs independently and writes the markdown file.
    let export_dir = lab.dir.path().join("local-notes");
    let settings = crate::settings::Settings {
        local_save_enabled: true,
        local_save_dir: export_dir.to_string_lossy().to_string(),
        ..Default::default()
    };
    let exported = crate::local_export::auto_export_if_enabled_with(
        lab.repos(),
        &rig.store.lock().unwrap(),
        &settings,
        lab.dir.path(),
        MEETING,
        &rig.meeting_dir(),
        &Protected::default(),
    )
    .unwrap();
    let exported_path = exported.expect("local folder auto-export should write a file");
    assert!(exported_path.is_file());
    assert!(ensure_draft_unlocked(&rig.store.lock().unwrap(), MEETING).is_ok());
}

#[test]
fn ticking_task_done_and_unticking_propagates_to_github_issue_via_outbox() {
    let gh = publishers::testing::FakeGithub::start();
    gh.add_repo(REPO, Visibility::Private);
    gh.require_token(TOKEN);
    let issue_num = gh.add_issue(REPO, "Design the mount", &[]);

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
    // Link the issue to MEETING in the issue cache (as CreateIssue / issue sync does).
    let cache_path = lab.repo().issue_cache_path("NOMAD").unwrap();
    let cache = cycle_store::IssueCache {
        dues: Default::default(),
        repo: REPO.into(),
        label: String::new(),
        fetched_unix_ms: Some(1),
        issues: vec![cycle_store::OpenIssue {
            number: issue_num,
            title: "Design the mount".into(),
            assignee: None,
            url: None,
        }],
        closed: Vec::new(),
        closed_known: true,
        links: vec![cycle_store::IssueLink {
            number: issue_num,
            meeting: MEETING.into(),
            item: "t1".into(),
            open: true,
        }],
    };
    cache.save(&cache_path).unwrap();

    let rig = Rig::new(
        lab.dir.path().join("recordings"),
        lab.repos().to_vec(),
        None,
    );
    crate::publish_secrets::set_github_token(rig.secrets.as_ref(), Some(&gh.api_base()), TOKEN)
        .unwrap();

    // Tick the task done -> queues deterministic SetIssueState(open = false).
    assert!(rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{issue_num}"), true)
        .unwrap());
    // Repeated click with the same desired state is idempotent (no duplicate op).
    assert!(!rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{issue_num}"), true)
        .unwrap());
    // Untick immediately (same millisecond, before close runs) -> queues reopen chained after close.
    assert!(rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{issue_num}"), false)
        .unwrap());

    let ops: Vec<_> = rig
        .ops()
        .into_iter()
        .filter(|o| o.kind == OutboxKind::SetIssueState)
        .collect();
    assert_eq!(ops.len(), 2, "expected 1 close + 1 reopen: {ops:?}");
    assert_eq!(ops[0].op_key, format!("task-status:{issue_num}:1:close"));
    assert_eq!(ops[0].after_id, None);
    assert_eq!(ops[1].op_key, format!("task-status:{issue_num}:2:reopen"));
    assert_eq!(ops[1].after_id, Some(ops[0].id));

    // One tick drains close first, then the chained reopen in strict order.
    assert_eq!(rig.tick().done, 2);
    let issues = gh.issues(REPO);
    assert!(
        issues[0].open,
        "issue should be reopened after close -> reopen"
    );
    assert_eq!(
        issues[0].comments.len(),
        2,
        "expected 1 close comment + 1 reopen comment: {:?}",
        issues[0].comments
    );
    assert!(
        issues[0].comments[0].body.contains("Marked done"),
        "{:?}",
        issues[0].comments[0]
    );
    assert!(
        issues[0].comments[1].body.contains("Reopened"),
        "{:?}",
        issues[0].comments[1]
    );

    // Cache reflects the reopened issue in `cache.issues`.
    let updated_cache = cycle_store::IssueCache::load(&cache_path);
    assert!(
        updated_cache.issues.iter().any(|i| i.number == issue_num),
        "reopened issue must be restored in cache.issues: {updated_cache:?}"
    );
    assert!(!updated_cache.closed.contains(&issue_num));

    // Ticking done again chains seq=3 after seq=2 and closes the issue + removes from cache.issues.
    assert!(rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{issue_num}"), true)
        .unwrap());
    assert_eq!(rig.tick().done, 1);
    assert!(!gh.issues(REPO)[0].open, "issue should be closed on seq=3");
    let closed_cache = cycle_store::IssueCache::load(&cache_path);
    assert!(!closed_cache.issues.iter().any(|i| i.number == issue_num));
    assert!(closed_cache.closed.contains(&issue_num));
}

#[test]
fn sync_task_done_resolves_folder_item_key_and_errors_without_meeting_link() {
    let gh = publishers::testing::FakeGithub::start();
    gh.add_repo(REPO, Visibility::Private);
    gh.require_token(TOKEN);
    let linked_num = gh.add_issue(REPO, "Linked task", &[]);
    let unlinked_num = gh.add_issue(REPO, "Unlinked task", &[]);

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

    // Write a published meeting.json for folder `2026-11-13` with meeting_id = MEETING.
    let folder_dir = lab.repo().meetings_dir("NOMAD").unwrap().join("2026-11-13");
    std::fs::create_dir_all(&folder_dir).unwrap();
    std::fs::write(
        folder_dir.join("meeting.json"),
        serde_json::to_string_pretty(&draft()).unwrap(),
    )
    .unwrap();

    let cache_path = lab.repo().issue_cache_path("NOMAD").unwrap();
    let cache = cycle_store::IssueCache {
        dues: Default::default(),
        repo: REPO.into(),
        label: String::new(),
        fetched_unix_ms: Some(1),
        issues: Vec::new(),
        closed: Vec::new(),
        closed_known: true,
        links: vec![cycle_store::IssueLink {
            number: linked_num,
            meeting: MEETING.into(),
            item: "t1".into(),
            open: true,
        }],
    };
    cache.save(&cache_path).unwrap();

    let rig = Rig::new(
        lab.dir.path().join("recordings"),
        lab.repos().to_vec(),
        None,
    );
    crate::publish_secrets::set_github_token(rig.secrets.as_ref(), Some(&gh.api_base()), TOKEN)
        .unwrap();

    // `<folder>/<item_id>` resolves via meeting.json + cache.links.
    assert!(rig
        .publishing
        .sync_task_done("NOMAD", "2026-11-13/t1", true)
        .unwrap());
    assert_eq!(rig.tick().done, 1);
    assert!(
        !gh.issues(REPO)
            .iter()
            .find(|i| i.number == linked_num)
            .unwrap()
            .open
    );

    // Unlinked issue MUST return an error (never fall back to meetings.first() or Ok(false)).
    let err = rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{unlinked_num}"), true)
        .unwrap_err();
    assert_eq!(err.code, "not_found", "{err:?}");

    // Also returns an error when the meetings table is completely empty.
    rig.store.lock().unwrap().delete_meeting(MEETING).unwrap();
    let err = rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{unlinked_num}"), true)
        .unwrap_err();
    assert_eq!(err.code, "not_found", "{err:?}");
}

#[test]
fn attached_empty_bare_remote_receives_first_commit_and_sets_upstream() {
    // Reproduces N-15 (with a local bare repo as remote, no network):
    // a local project repo with no commits yet has an empty bare remote attached;
    // publishing pushes the meeting to the bare remote and sets upstream tracking on main.
    let lab = Lab::new();
    lab.make_cycle("NOMAD");
    let bare = lab.dir.path().join("attached-empty.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "--bare"]);
    git(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let bare_url = bare.to_string_lossy().to_string();

    lab.repo().set_remote("origin", &bare_url).unwrap();
    let mut repos = lab.repos().to_vec();
    repos[0].remote = Some(bare_url);

    let rig = Rig::new(lab.dir.path().join("recordings"), repos, None);
    let key = rig
        .publishing
        .env
        .context("NOMAD")
        .unwrap()
        .repo_key()
        .unwrap();
    rig.store
        .lock()
        .unwrap()
        .confirm_repo(&key, "unknown", 1)
        .unwrap();
    rig.save_draft(&draft());

    let res = rig.publishing.publish(MEETING, &["github".into()]).unwrap();
    assert_eq!(res.queued, 1);
    assert_eq!(rig.tick().done, 1);

    let ops = rig.ops();
    let commit = ops
        .iter()
        .find(|o| o.kind == OutboxKind::CommitMeeting)
        .unwrap();
    assert_eq!(commit.state, OpState::Done);
    assert!(commit
        .result
        .as_deref()
        .unwrap()
        .contains("\"pushed\":true"));

    // The bare remote actually received the commit on refs/heads/main.
    let remote_files = git(&bare, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(
        remote_files.contains("meetings/NOMAD/2026-11-13/report.md"),
        "bare remote missing report.md: {remote_files}"
    );
    assert!(
        remote_files.contains("meetings/NOMAD/2026-11-13/meeting.json"),
        "bare remote missing meeting.json: {remote_files}"
    );
    assert!(
        !remote_files.contains("cycles/"),
        "bare remote must not contain cycles/: {remote_files}"
    );

    // Local main now has upstream tracking configured so pull_rebase succeeds.
    let pull = lab.repo().pull_rebase().unwrap();
    assert_eq!(pull.outcome, cycle_store::PullOutcome::UpToDate, "{pull:?}");
    assert!(pull.state.last_pull_error.is_none());
}

#[test]
fn sync_task_done_does_not_cross_match_create_issue_from_another_cycle() {
    let gh = publishers::testing::FakeGithub::start();
    gh.add_repo(REPO, Visibility::Private);
    gh.add_repo("owner/orion", Visibility::Private);
    gh.require_token(TOKEN);
    let nomad_issue = gh.add_issue(REPO, "Nomad task", &[]);
    let orion_issue = gh.add_issue("owner/orion", "Orion task", &["cycle:ORION"]);
    assert_eq!(nomad_issue, orion_issue);

    let mut lab_a = Lab::new();
    lab_a.make_cycle("NOMAD");
    let id_a = lab_a.settings.cycle_repos[0].id.clone();
    set_github_repo(
        &mut lab_a.settings.cycle_repos,
        &id_a,
        Some(REPO),
        Some(&gh.api_base()),
    )
    .unwrap();

    let mut lab_b = Lab::new();
    lab_b.make_cycle("ORION");
    let id_b = lab_b.settings.cycle_repos[0].id.clone();
    set_github_repo(
        &mut lab_b.settings.cycle_repos,
        &id_b,
        Some("owner/orion"),
        Some(&gh.api_base()),
    )
    .unwrap();

    let mut repos = lab_a.repos().to_vec();
    repos.extend(lab_b.repos().iter().cloned());
    let rig = Rig::new(lab_a.dir.path().join("recordings"), repos, None);
    crate::publish_secrets::set_github_token(rig.secrets.as_ref(), Some(&gh.api_base()), TOKEN)
        .unwrap();

    // Record a completed CreateIssue op for NOMAD with issue #1 (same number as ORION's #1).
    {
        let s = rig.store.lock().unwrap();
        let payload = serde_json::to_string(&publishers::plan::IssuePayload {
            cycle: "NOMAD".into(),
            date: "2026-11-13".into(),
            item_id: "t1".into(),
            title: "Nomad task".into(),
            assignee: None,
            assignees: Vec::new(),
            due: None,
            time_ms: None,
            quote: None,
            anchor: None,
            details: None,
        })
        .unwrap();
        let (op, _) = s
            .enqueue_op(
                &store::NewOp {
                    meeting_id: MEETING.into(),
                    target: OutboxTarget::Issues,
                    kind: OutboxKind::CreateIssue,
                    op_key: "issue:t1".into(),
                    payload,
                    after_op_key: None,
                },
                1,
            )
            .unwrap();
        let _ = s.claim_next_op(2, &[]).unwrap();
        s.complete_op(
            op.id,
            &format!("{{\"number\":{nomad_issue},\"url\":\"https://example/1\"}}"),
            3,
        )
        .unwrap();
    }

    // Ticking ORION's unlinked #1 must NOT match NOMAD's CreateIssue #1.
    let err = rig
        .publishing
        .sync_task_done("ORION", &format!("#{orion_issue}"), true)
        .unwrap_err();
    assert_eq!(err.code, "not_found", "{err:?}");
    assert!(
        rig.ops()
            .iter()
            .all(|o| o.kind != OutboxKind::SetIssueState),
        "must not enqueue SetIssueState on another cycle's meeting"
    );
}

#[test]
fn sync_task_done_advances_seq_after_cancelled_op() {
    let gh = publishers::testing::FakeGithub::start();
    gh.add_repo(REPO, Visibility::Private);
    gh.require_token(TOKEN);
    let issue_num = gh.add_issue(REPO, "Tracked task", &[]);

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

    let cache_path = lab.repo().issue_cache_path("NOMAD").unwrap();
    let cache = cycle_store::IssueCache {
        dues: Default::default(),
        repo: REPO.into(),
        label: String::new(),
        fetched_unix_ms: Some(1),
        issues: Vec::new(),
        closed: Vec::new(),
        closed_known: true,
        links: vec![cycle_store::IssueLink {
            number: issue_num,
            meeting: MEETING.into(),
            item: "t1".into(),
            open: true,
        }],
    };
    cache.save(&cache_path).unwrap();

    let rig = Rig::new(
        lab.dir.path().join("recordings"),
        lab.repos().to_vec(),
        None,
    );
    crate::publish_secrets::set_github_token(rig.secrets.as_ref(), Some(&gh.api_base()), TOKEN)
        .unwrap();

    // First attempt queues task-status:<n>:1:close.
    assert!(rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{issue_num}"), true)
        .unwrap());
    let first_op = rig
        .ops()
        .into_iter()
        .find(|o| o.kind == OutboxKind::SetIssueState)
        .unwrap();
    assert_eq!(first_op.op_key, format!("task-status:{issue_num}:1:close"));

    // Cancel the first op; re-ticking must advance seq to 2 instead of colliding on key 1.
    rig.store
        .lock()
        .unwrap()
        .cancel_op(first_op.id, 10)
        .unwrap();
    assert!(rig
        .publishing
        .sync_task_done("NOMAD", &format!("#{issue_num}"), true)
        .unwrap());
    assert!(rig
        .ops()
        .iter()
        .any(|o| o.op_key == format!("task-status:{issue_num}:2:close")));

    assert_eq!(rig.tick().done, 1);
    assert!(
        !gh.issues(REPO)
            .iter()
            .find(|i| i.number == issue_num)
            .unwrap()
            .open
    );
}

#[test]
fn auto_publish_gates_on_unconfirmed_speakers_and_proceeds_when_confirmed() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(Some(PublishMode::Auto), None)));
    rig.save_draft(&draft());

    // Insert a voice below threshold (0.749, unconfirmed).
    {
        let s = rig.store.lock().unwrap();
        s.create_participant("alex", "Alex", 1).unwrap();
        s.put_meeting_voices(
            MEETING,
            &[store::VoiceRow {
                voice_id: "mic:SPEAKER_00".into(),
                track: "mic".into(),
                label: "SPEAKER_00".into(),
                embedding: vec![1.0],
                speech_ms: 4_000,
                decision: store::VoiceDecision::Suggested,
                score: Some(0.749),
                matched_participant: Some("alex".into()),
                assigned_participant: None,
                confirmed: false,
                auto_confirmed: false,
                merged_into: None,
            }],
        )
        .unwrap();

        let mut summary = crate::ipc::MeetingSummary::from(
            s.list_summaries().unwrap().into_iter().next().unwrap(),
        );
        summary.cycle_id = Some("NOMAD".into());
        crate::ipc::populate_speakers_confirmation_needed(&s, &mut summary, 0.75, |cid| {
            rig.publishing.cycle_has_auto_target(cid)
        });
        assert!(summary.speakers_confirmation_needed);
    }

    // Automatic publishing prepares/checks but does NOT queue anything while unconfirmed.
    assert_eq!(rig.publishing.auto_publish(MEETING).unwrap(), 0);
    assert!(rig.ops().is_empty());

    // Confirming the speaker (manually or at >= 0.75) clears the flag and allows auto_publish.
    {
        let s = rig.store.lock().unwrap();
        s.put_meeting_voices(
            MEETING,
            &[store::VoiceRow {
                voice_id: "mic:SPEAKER_00".into(),
                track: "mic".into(),
                label: "SPEAKER_00".into(),
                embedding: vec![1.0],
                speech_ms: 4_000,
                decision: store::VoiceDecision::Auto,
                score: Some(0.75),
                matched_participant: Some("alex".into()),
                assigned_participant: Some("alex".into()),
                confirmed: true,
                auto_confirmed: true,
                merged_into: None,
            }],
        )
        .unwrap();

        let mut summary = crate::ipc::MeetingSummary::from(
            s.list_summaries().unwrap().into_iter().next().unwrap(),
        );
        summary.cycle_id = Some("NOMAD".into());
        crate::ipc::populate_speakers_confirmation_needed(&s, &mut summary, 0.75, |cid| {
            rig.publishing.cycle_has_auto_target(cid)
        });
        assert!(!summary.speakers_confirmation_needed);
    }

    assert!(rig.publishing.auto_publish(MEETING).unwrap() > 0);
    assert!(!rig.ops().is_empty());
}

#[test]
fn locally_ticked_draft_task_skips_issue_creation_on_publish_and_stays_done_in_briefing() {
    let (rig, lab) = gated(Visibility::Private);
    let d = fixture_draft(
        MEETING,
        vec![
            task("i1", "Design the mount", Some("alex"), Some("2026-11-20")),
            task("i2", "Order the wheels", Some("alex"), Some("2026-11-22")),
        ],
        vec![],
    );
    rig.save_draft(&d);

    // Tick i1 done locally before publishing.
    let draft_i1 = cycle_store::draft_key(MEETING, "i1");
    let draft_i2 = cycle_store::draft_key(MEETING, "i2");
    rig.store
        .lock()
        .unwrap()
        .set_task_done("NOMAD", &draft_i1, true, None, 10)
        .unwrap();
    assert!(!rig
        .publishing
        .sync_task_done("NOMAD", &draft_i1, true)
        .unwrap());

    // Publish the meeting to GitHub (commit + issues).
    let published = rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(
        published.queued, 2,
        "expected CommitMeeting + CreateIssue(i2)"
    );
    let ops = rig.ops();
    assert!(
        ops.iter()
            .any(|o| o.kind == OutboxKind::CommitMeeting && o.op_key == "commit"),
        "commit op missing: {ops:?}"
    );
    assert!(
        ops.iter()
            .any(|o| o.kind == OutboxKind::CreateIssue && o.op_key == "issue:i2"),
        "CreateIssue for i2 missing: {ops:?}"
    );
    assert!(
        !ops.iter()
            .any(|o| o.kind == OutboxKind::CreateIssue && o.op_key == "issue:i1"),
        "locally ticked i1 must not queue CreateIssue: {ops:?}"
    );

    // Run the outbox dispatcher to execute commit and issue creation.
    let mut total_done = 0;
    for _ in 0..4 {
        let report = rig.tick();
        total_done += report.done;
        if report.done == 0 {
            break;
        }
    }
    assert_eq!(total_done, 2, "ops={:?}", rig.ops());
    assert!(
        !rig.ops()
            .iter()
            .any(|o| o.kind == OutboxKind::CreateIssue && o.op_key == "issue:i1"),
        "no CreateIssue for i1 kept after dispatch"
    );
    let gh_issues = lab.github.issues(REPO);
    assert_eq!(gh_issues.len(), 1, "{gh_issues:?}");
    assert!(gh_issues[0].title.contains("Order the wheels"));

    // Build the briefing from the repo + GitHub issues via PublishingSource (refresh pulls the
    // committed meeting.json and refreshes the issue cache with links).
    let repos = rig.repos.lock().unwrap().clone();
    let repos_for_src = repos.clone();
    let source = crate::briefing::PublishingSource::new(
        move || repos_for_src.clone(),
        rig.secrets.clone(),
        publishers::http::HttpClient::new,
    );
    let mut briefing = crate::briefing::build_briefing_with(
        &source,
        &repos,
        "NOMAD",
        true,
        1_794_000_000_000,
        crate::briefing::LocalDrafts::Loaded(&[d]),
    )
    .unwrap();
    let completions = rig
        .store
        .lock()
        .unwrap()
        .list_task_completion_rows("NOMAD")
        .unwrap();
    crate::briefing::apply_task_completions(&mut briefing, &completions, None);

    // i1 comes from meeting.json as <folder>/i1 and stays done via its draft:<mid>/i1 alias.
    assert_eq!(briefing.done.len(), 1, "done={:?}", briefing.done);
    let done_i1 = &briefing.done[0];
    assert_eq!(done_i1.id, "2026-11-13/i1");
    assert_eq!(done_i1.source, "meeting");
    assert!(
        done_i1.keys.contains(&draft_i1),
        "expected draft alias on published task: {:?}",
        done_i1.keys
    );

    // i2 is open as a GitHub issue carrying both <folder>/i2 and draft:<mid>/i2 aliases via cache.links.
    assert_eq!(briefing.open_count, 1, "groups={:?}", briefing.groups);
    let open_i2 = &briefing.groups[0].tasks[0];
    assert_eq!(open_i2.source, "issue");
    assert_eq!(open_i2.issue, Some(gh_issues[0].number));
    assert!(
        open_i2.keys.contains(&"2026-11-13/i2".to_string()),
        "expected meeting alias on linked issue: {:?}",
        open_i2.keys
    );
    assert!(
        open_i2.keys.contains(&draft_i2),
        "expected draft alias on linked issue: {:?}",
        open_i2.keys
    );
}

#[test]
fn skip_tasks_ignores_draft_tasks_for_publishing_and_undo_restores_them() {
    use publishers::testing::notion::DATABASE_ID;
    use publishers::testing::FakeNotion;

    let notion = FakeNotion::start();
    let mut cycle = fixture_cycle(Some(PublishMode::OnApproval), None);
    cycle.targets.notion = Some(cycle_store::NotionTarget {
        token: "cred:notion/nomad".into(),
        database: DATABASE_ID.into(),
        data_source: None,
        publish: Some(PublishMode::OnApproval),
        properties: cycle_store::NotionProperties {
            title: "Name".into(),
            key: "BBB key".into(),
            assignee: Some("Assignee".into()),
            due: Some("Due".into()),
            status: Some("Status".into()),
            status_value: Some("Not started".into()),
            meeting: Some("Meeting".into()),
            cycle: None,
        },
    });
    let (rig, _lab) = rig_with_apis(cycle, Some(notion.api_base()), None);
    rig.save_draft(&draft());
    let token = notion.token();
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:notion/nomad").unwrap(),
            &token,
        )
        .unwrap();

    // Baseline: task i1 is planned for Notion.
    let before = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(before.summary.notion.len(), 1);

    // Enable skip_tasks: existing draft tasks are ignored for publishing.
    rig.store
        .lock()
        .unwrap()
        .set_meeting_skip_tasks(MEETING, true)
        .unwrap();
    let skipped = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(
        skipped.summary.notion.is_empty(),
        "expected no tasks planned when skip_tasks is true: {:?}",
        skipped.summary.notion
    );

    // Undo (disable skip_tasks): tasks are restored in publishing plan without re-extracting.
    rig.store
        .lock()
        .unwrap()
        .set_meeting_skip_tasks(MEETING, false)
        .unwrap();
    let restored = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(restored.summary.notion.len(), 1);

    // Actual publish() with skip_tasks=true refuses with nothing_to_publish (0 Notion tasks).
    rig.store
        .lock()
        .unwrap()
        .set_meeting_skip_tasks(MEETING, true)
        .unwrap();
    let pub_skipped = rig
        .publishing
        .publish(MEETING, &["notion".into()])
        .unwrap_err();
    assert_eq!(pub_skipped.code, "nothing_to_publish");

    // Undo and publish() again: queues 1 Notion task operation.
    rig.store
        .lock()
        .unwrap()
        .set_meeting_skip_tasks(MEETING, false)
        .unwrap();
    let pub_restored = rig.publishing.publish(MEETING, &["notion".into()]).unwrap();
    assert_eq!(pub_restored.queued, 1);
    assert_eq!(pub_restored.plan.summary.notion.len(), 1);
}

#[test]
fn publish_to_github_applies_named_speakers_to_transcript_report_and_issues() {
    let (rig, _lab) = gated(Visibility::Private);
    {
        let s = rig.store.lock().unwrap();
        s.sync_cycle_participants("NOMAD", &[("alex", "Alex Example"), ("sam", "Sam Sample")])
            .unwrap();
        s.set_report_settings(
            MEETING,
            &store::ReportSettings {
                cycle_id: Some("NOMAD".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let people = s.participants_for_cycle("NOMAD").unwrap();
        let alex_id = people
            .iter()
            .find(|p| p.cycle_participant_id.as_deref() == Some("alex"))
            .unwrap()
            .id
            .clone();
        let sam_id = people
            .iter()
            .find(|p| p.cycle_participant_id.as_deref() == Some("sam"))
            .unwrap()
            .id
            .clone();
        s.put_meeting_voices(
            MEETING,
            &[
                store::VoiceRow {
                    voice_id: "system:SPEAKER_01".into(),
                    track: "system".into(),
                    label: "SPEAKER_01".into(),
                    embedding: vec![1.0],
                    speech_ms: 5_000,
                    decision: store::VoiceDecision::Auto,
                    score: Some(0.92),
                    matched_participant: Some(alex_id.clone()),
                    assigned_participant: Some(alex_id),
                    confirmed: true,
                    auto_confirmed: false,
                    merged_into: None,
                },
                store::VoiceRow {
                    voice_id: "system:SPEAKER_03".into(),
                    track: "system".into(),
                    label: "SPEAKER_03".into(),
                    embedding: vec![0.5],
                    speech_ms: 4_000,
                    decision: store::VoiceDecision::Auto,
                    score: Some(0.91),
                    matched_participant: Some(sam_id.clone()),
                    assigned_participant: Some(sam_id),
                    confirmed: true,
                    auto_confirmed: false,
                    merged_into: None,
                },
                store::VoiceRow {
                    voice_id: "system:SPEAKER_02".into(),
                    track: "system".into(),
                    label: "SPEAKER_02".into(),
                    embedding: vec![0.2],
                    speech_ms: 3_000,
                    decision: store::VoiceDecision::Unknown,
                    score: None,
                    matched_participant: None,
                    assigned_participant: None,
                    confirmed: false,
                    auto_confirmed: false,
                    merged_into: None,
                },
            ],
        )
        .unwrap();
    }

    // Write raw transcript.json with generic "Speaker 1" / "Speaker 4" labels.
    std::fs::write(
        rig.meeting_dir().join("work").join("transcript.json"),
        serde_json::json!({
            "version": 1,
            "meeting_id": MEETING,
            "language": "en",
            "speakers": [
                { "id": "system:SPEAKER_01", "label": "Speaker 1", "kind": "voice", "track": "system" },
                { "id": "system:SPEAKER_03", "label": "Speaker 4", "kind": "voice", "track": "system" },
                { "id": "system:SPEAKER_02", "label": "Speaker 3", "kind": "voice", "track": "system" }
            ],
            "segments": [
                { "id": 1, "start_ms": 0, "end_ms": 3000, "track": "system", "speaker": "system:SPEAKER_01", "text": "I will publish the release.", "words": [] },
                { "id": 2, "start_ms": 3000, "end_ms": 6000, "track": "system", "speaker": "system:SPEAKER_03", "text": "I will check the logs.", "words": [] },
                { "id": 3, "start_ms": 6000, "end_ms": 9000, "track": "system", "speaker": "system:SPEAKER_02", "text": "I will verify staging.", "words": [] }
            ]
        })
        .to_string(),
    )
    .unwrap();

    // Save a draft that still has Speaker_01 / Speaker 4 placeholders (as written before sync).
    let mut t1 = task("i1", "Speaker_01 publishes the release", None, None);
    t1.assignee_name = Some("Speaker_01".into());
    t1.source = Some(cycle_store::Source {
        track: "system".into(),
        speaker: "system:SPEAKER_01".into(),
        t_start_ms: 0,
        t_end_ms: 3000,
        quote: "I will publish the release.".into(),
        verified: true,
        match_score: 1.0,
    });
    let mut t2 = task("i2", "Speaker 4 checks the logs", None, None);
    t2.assignee_name = Some("Speaker 4".into());
    t2.source = Some(cycle_store::Source {
        track: "system".into(),
        speaker: "system:SPEAKER_03".into(),
        t_start_ms: 3000,
        t_end_ms: 6000,
        quote: "I will check the logs.".into(),
        verified: true,
        match_score: 1.0,
    });
    let mut t3 = task("i3", "Speaker_02 verifies staging", None, None);
    t3.assignee_name = Some("Speaker_02".into());
    let mut d = fixture_draft(MEETING, vec![t1, t2, t3], vec![]);
    d.summary = "Speaker_01 and Speaker 4 planned the rollout with Speaker_02.".into();
    rig.save_draft(&d);

    let published = rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert!(published.queued >= 1);

    let snapshot = rig.meeting_dir().join("work/publish/1");
    let report_md = std::fs::read_to_string(snapshot.join("report.md")).unwrap();
    let transcript_md = std::fs::read_to_string(snapshot.join("transcript.md")).unwrap();

    // Published report uses real names for named speakers and preserves unnamed Speaker_02.
    assert!(
        report_md.contains("Alex Example") && report_md.contains("Sam Sample"),
        "published report missing real speaker names:\n{report_md}"
    );
    assert!(
        !report_md.contains("Speaker_01") && !report_md.contains("Speaker 4"),
        "published report still contains replaced placeholders:\n{report_md}"
    );
    assert!(
        report_md.contains("Speaker_02"),
        "unnamed speaker placeholder should remain as label:\n{report_md}"
    );

    // Published transcript uses real speaker names instead of raw Speaker 1 / Speaker 4.
    assert!(
        transcript_md.contains("**Alex Example:** I will publish the release."),
        "published transcript missing Alex Example:\n{transcript_md}"
    );
    assert!(
        transcript_md.contains("**Sam Sample:** I will check the logs."),
        "published transcript missing Sam Sample:\n{transcript_md}"
    );
    assert!(
        !transcript_md.contains("**Speaker 1:**") && !transcript_md.contains("**Speaker 4:**"),
        "published transcript still has raw speaker labels:\n{transcript_md}"
    );

    // Queued GitHub issue payloads carry the resolved assignees and real names.
    let issue_ops: Vec<_> = rig
        .ops()
        .into_iter()
        .filter(|op| op.kind == store::OutboxKind::CreateIssue)
        .collect();
    assert!(
        issue_ops
            .iter()
            .any(|op| op.payload.contains("Alex Example") && !op.payload.contains("Speaker_01")),
        "expected CreateIssue payload with Alex Example and no Speaker_01: {issue_ops:?}"
    );
}

#[test]
fn apply_local_completions_matches_draft_and_folder_aliases() {
    let mut dto = CycleTasksDto {
        cycle_id: "NOMAD".into(),
        repo: Some("owner/rover".into()),
        as_of: Some("2026-12-10".into()),
        open: vec![
            TaskDto {
                number: 1,
                title: "Ticked via draft key".into(),
                assignee: None,
                url: None,
                meeting: Some("m1".into()),
                archived: false,
            },
            TaskDto {
                number: 2,
                title: "Ticked via folder key".into(),
                assignee: None,
                url: None,
                meeting: Some("m1".into()),
                archived: false,
            },
            TaskDto {
                number: 3,
                title: "Ticked via draft then reopened via issue".into(),
                assignee: None,
                url: None,
                meeting: Some("m1".into()),
                archived: false,
            },
        ],
        done: Vec::new(),
    };
    let links = vec![
        cycle_store::issues::IssueLink {
            number: 1,
            meeting: "m1".into(),
            item: "i1".into(),
            open: true,
        },
        cycle_store::issues::IssueLink {
            number: 2,
            meeting: "m1".into(),
            item: "i2".into(),
            open: true,
        },
        cycle_store::issues::IssueLink {
            number: 3,
            meeting: "m1".into(),
            item: "i3".into(),
            open: true,
        },
    ];
    let folders = std::collections::HashMap::from([("m1".into(), "2026-12-10".into())]);
    let completions = vec![
        store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: "draft:m1/i1".into(),
            done: true,
            closed_by_meeting: None,
            updated_unix_ms: 100,
        },
        store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: "2026-12-10/i2".into(),
            done: true,
            closed_by_meeting: None,
            updated_unix_ms: 100,
        },
        store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: "draft:m1/i3".into(),
            done: true,
            closed_by_meeting: None,
            updated_unix_ms: 100,
        },
        store::TaskCompletion {
            cycle_id: "NOMAD".into(),
            task_key: "#3".into(),
            done: false,
            closed_by_meeting: None,
            updated_unix_ms: 200,
        },
    ];
    apply_local_completions(&mut dto, &completions, &links, &folders, None);
    let open_nums: Vec<u64> = dto.open.iter().map(|t| t.number).collect();
    let done_nums: Vec<u64> = dto.done.iter().map(|t| t.number).collect();
    assert_eq!(open_nums, [3]);
    assert_eq!(done_nums, [1, 2]);
}

// ----- WP2b: meeting update fan-out (N-14) --------------------------------------------------

#[test]
fn publish_meeting_update_end_to_end_across_github_discord_and_notion() {
    use publishers::testing::notion::DATABASE_ID;
    use publishers::testing::{FakeDiscord, FakeGithub, FakeNotion, Visibility};

    let github = FakeGithub::start();
    github.require_token(TOKEN);
    github.add_repo("owner/rover", Visibility::Private);
    let discord = FakeDiscord::start();
    let notion = FakeNotion::start();

    let mut cycle = fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    );
    cycle.targets.notion = Some(cycle_store::NotionTarget {
        token: "cred:notion/nomad".into(),
        database: DATABASE_ID.into(),
        data_source: None,
        publish: Some(PublishMode::OnApproval),
        properties: cycle_store::NotionProperties {
            title: "Name".into(),
            key: "BBB key".into(),
            assignee: Some("Assignee".into()),
            due: Some("Due".into()),
            status: Some("Status".into()),
            status_value: Some("Not started".into()),
            meeting: Some("Meeting".into()),
            cycle: None,
        },
    });
    let (rig, lab) = rig_with_apis(cycle, Some(notion.api_base()), None);
    {
        let mut repos = rig.repos.lock().unwrap();
        repos[0].github_repo = Some("owner/rover".into());
        repos[0].github_api = Some(github.api_base());
    }
    let gh_host = publishers::github::api_host(&github.api_base()).unwrap();
    rig.secrets
        .set(
            &crate::secrets::endpoint_key(crate::secrets::GITHUB_TOKEN, &gh_host),
            TOKEN,
        )
        .unwrap();
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            &discord.webhook_url(),
        )
        .unwrap();
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:notion/nomad").unwrap(),
            &notion.token(),
        )
        .unwrap();

    let mut initial = draft();
    initial
        .items
        .push(task("i2", "Order the wheels", Some("sam"), None));
    initial.short_title = Some("Weekly sync".into());
    rig.save_draft(&initial);

    // Before publish: PlanDto.update is None and publish_meeting_update returns not_published.
    let before_plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(before_plan.update.is_none());
    assert_eq!(
        rig.publishing
            .publish_meeting_update(MEETING)
            .unwrap_err()
            .code,
        "not_published"
    );

    // Publish to all three targets and drain outbox.
    rig.publishing
        .publish(
            MEETING,
            &[
                "github".to_string(),
                "discord".to_string(),
                "notion".to_string(),
            ],
        )
        .unwrap();
    for _ in 0..5 {
        if rig.tick().ran() == 0 {
            break;
        }
    }
    assert_eq!(github.issues("owner/rover").len(), 2);
    assert_eq!(notion.pages().len(), 2);
    let discord_before = discord.messages().len();
    assert!(discord_before >= 1);

    // Immediately after publish: no unsent changes, update returns up_to_date.
    let clean_plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let clean_update = clean_plan
        .update
        .as_ref()
        .expect("published plan has update");
    assert!(!clean_update.unsent_changes);
    let noop = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(noop.up_to_date && noop.queued == 0);

    // Edit draft: change i1, remove i2, add i3.
    let mut edited = initial.clone();
    edited.items[0].text = "Design the carbon mount".into();
    edited.items[0].assignee = Some("sam".into());
    edited.items.retain(|i| i.id != "i2");
    edited
        .items
        .push(task("i3", "Calibrate sensors", Some("alex"), None));
    rig.save_draft(&edited);

    let dirty_plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let preview = dirty_plan.update.as_ref().expect("update preview");
    assert!(preview.unsent_changes);
    assert_eq!(preview.diff.tasks_changed, ["i1"]);
    assert_eq!(preview.diff.tasks_added, ["i3"]);
    assert_eq!(preview.diff.tasks_removed, ["i2"]);
    assert_eq!(preview.title, "Update to the meeting from 2026-11-13");
    assert_eq!(preview.targets, ["github", "notion", "discord"]);
    assert!(
        preview
            .notes
            .iter()
            .any(|n| n.contains("issue #2 stays open on GitHub")),
        "{:?}",
        preview.notes
    );

    // Queue update across all targets.
    let updated = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(!updated.up_to_date);
    assert_eq!(updated.queued, 6);
    assert_eq!(updated.targets, ["github", "notion", "discord"]);

    // Verify human-readable labels for update ops.
    let op_label = |key: &str| {
        updated
            .plan
            .ops
            .iter()
            .find(|o| o.op_key == key)
            .map(|o| o.label.clone())
    };
    assert_eq!(
        op_label("issue-update:1:i1").as_deref(),
        Some("Update the issue: Design the carbon mount")
    );
    assert_eq!(
        op_label("discord-update:1").as_deref(),
        Some("Post the meeting update to Discord")
    );
    assert_eq!(
        op_label("notion:i1:r2").as_deref(),
        Some("Update the task in Notion: Design the carbon mount")
    );

    // Second call before dispatch sees up_to_date (baseline moved to update group 1).
    let second = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(second.up_to_date && second.queued == 0);

    // Drain outbox and verify every target received its update.
    for _ in 0..5 {
        if rig.tick().ran() == 0 {
            break;
        }
    }
    let remote = lab.dir.path().join("origin.git");
    let report_update = git(
        &remote,
        &["show", "main:meetings/NOMAD/2026-11-13/report-update.md"],
    );
    assert!(report_update.starts_with("# Update to the meeting from 2026-11-13\n\n"));
    assert!(report_update.contains("Meeting: Nomad rover - Weekly sync"));
    assert!(report_update.contains("Design the carbon mount"));

    // GitHub: i1 updated in place (number 1), i2 untouched (number 2), i3 created (number 3).
    let issues = github.issues("owner/rover");
    assert_eq!(issues.len(), 3);
    assert_eq!(
        issues.iter().find(|i| i.number == 1).unwrap().title,
        "Design the carbon mount"
    );
    assert!(issues.iter().any(|i| i.title == "Calibrate sensors"));

    // Notion: 3 pages total (i1 updated, i2 stays, i3 created).
    assert_eq!(notion.pages().len(), 3);

    // Discord: new update message with title first line and link to report-update.md.
    let discord_msgs = discord.messages();
    assert!(discord_msgs.len() > discord_before);
    let update_post = &discord_msgs[discord_before];
    assert!(update_post
        .content
        .starts_with("**Update to the meeting from 2026-11-13**\nNomad rover - Weekly sync\n\n"));
    assert!(update_post.content.contains("report-update.md"));

    // Calling again after settled is still up_to_date.
    let after = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(after.up_to_date && after.queued == 0);
}

#[test]
fn publish_meeting_update_refuses_when_publication_or_update_is_in_progress() {
    let (rig, _lab) = published_rig();

    // 1. Original publication op still queued (e.g. a newly queued original issue) -> publication_in_progress.
    let now = rig.publishing.env.now_ms();
    rig.store
        .lock()
        .unwrap()
        .enqueue_op(
            &store::NewOp {
                meeting_id: MEETING.into(),
                target: store::OutboxTarget::Issues,
                kind: store::OutboxKind::CreateIssue,
                op_key: "issue:i99".into(),
                payload: "{}".into(),
                after_op_key: None,
            },
            now,
        )
        .unwrap();
    let err = rig.publishing.publish_meeting_update(MEETING).unwrap_err();
    assert_eq!(err.code, "publication_in_progress");
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(
        plan.update.as_ref().and_then(|u| u.busy_code),
        Some("publication_in_progress")
    );

    // Cancel the synthetic queued original op so we can start an update.
    let orig_id = rig
        .ops()
        .into_iter()
        .find(|o| o.op_key == "issue:i99")
        .unwrap()
        .id;
    rig.store.lock().unwrap().cancel_op(orig_id, now).unwrap();

    // 2. Queue an update and claim it (Running) -> update_in_progress.
    edit_report(&rig, "# Edited report\n");
    let first = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert_eq!(first.queued, 1);
    let claimed = rig
        .store
        .lock()
        .unwrap()
        .claim_next_op(now, &[])
        .unwrap()
        .unwrap();
    assert_eq!(claimed.op_key, "report-update:1");
    assert_eq!(claimed.state, OpState::Running);

    let err = rig.publishing.publish_meeting_update(MEETING).unwrap_err();
    assert_eq!(err.code, "update_in_progress");
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(
        plan.update.as_ref().and_then(|u| u.busy_code),
        Some("update_in_progress")
    );
}

#[test]
fn plan_dto_lists_not_connected_targets_with_a_mode() {
    let cycle = fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    );
    let (rig, _lab) = Rig::local(Some(cycle));
    rig.save_draft(&draft());

    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(plan.not_connected, vec!["github", "discord"]);
    assert!(plan.discord_preview.is_none());

    // Storing the webhook secret connects Discord.
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            "http://127.0.0.1:9/api/webhooks/123456789012345678/abcDEF_123-xyz",
        )
        .unwrap();
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert_eq!(plan.not_connected, vec!["github"]);

    // Targets that have no mode at all (absent from cycle) are not listed as not_connected.
    let (rig_remote, _lab_remote) =
        Rig::with_local_remote(Some(fixture_cycle(Some(PublishMode::OnApproval), None)));
    rig_remote.save_draft(&draft());
    let plan_remote = rig_remote.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan_remote.not_connected.is_empty());
}

#[test]
fn plan_dto_renders_discord_preview_for_webhook_and_bot() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    )));
    rig.save_draft(&draft());
    let hook_part = "abcDEF_123-xyz";
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            &format!("http://127.0.0.1:9/api/webhooks/123456789012345678/{hook_part}"),
        )
        .unwrap();

    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let preview = plan
        .discord_preview
        .as_ref()
        .expect("webhook preview should render");
    assert_eq!(preview.mode, "webhook");
    assert_eq!(preview.destination, "127.0.0.1 webhook 1234...5678");
    assert!(!preview.destination.contains(hook_part));
    assert!(!preview.text.contains(hook_part));
    assert!(preview.text.contains("Design the mount"));
    assert!(preview.text.contains("Use six wheels"));
    assert!(preview
        .text
        .contains(publishers::discord::REPORT_ATTACHED_NOTE));

    // Serialized JSON uses camelCase field names expected by the UI.
    let json = serde_json::to_value(&plan).unwrap();
    assert!(json.get("notConnected").is_some());
    assert_eq!(json["discordPreview"]["mode"], "webhook");

    // When a publication already has a report URL, the preview links to it.
    rig.store
        .lock()
        .unwrap()
        .put_publication(&store::Publication {
            meeting_id: MEETING.into(),
            cycle_id: "NOMAD".into(),
            folder: Some("2026-11-13".into()),
            repo_key: None,
            commit_sha: None,
            report_url: Some("https://github.com/org/repo/blob/main/report.md".into()),
            snapshot_dir: format!("{MEETING}/work/publish/1"),
            published_unix_ms: Some(1),
        })
        .unwrap();
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let preview = plan.discord_preview.as_ref().unwrap();
    assert!(preview
        .text
        .contains("https://github.com/org/repo/blob/main/report.md"));
    assert!(!preview
        .text
        .contains(publishers::discord::REPORT_ATTACHED_NOTE));

    // When Discord is off, no preview is returned.
    let (rig_off, _lab_off) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::Off)),
    )));
    rig_off.save_draft(&draft());
    rig_off
        .secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            &format!("http://127.0.0.1:9/api/webhooks/123456789012345678/{hook_part}"),
        )
        .unwrap();
    let off_plan = rig_off.publishing.plan(MEETING, &[]).unwrap();
    assert!(off_plan.discord_preview.is_none());
}

#[test]
fn plan_dto_degrades_gracefully_when_discord_template_cannot_be_read() {
    let mut cycle = fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    );
    cycle.targets.discord.as_mut().unwrap().template = Some("missing-template".into());
    let (rig, _lab) = Rig::with_local_remote(Some(cycle));
    rig.save_draft(&draft());
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            "http://127.0.0.1:9/api/webhooks/123456789012345678/abcDEF_123-xyz",
        )
        .unwrap();

    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan.discord_preview.is_none());
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("the Discord template cannot be read")),
        "expected a note about the unreadable template, got: {:?}",
        plan.notes
    );
}

const HOOK: &str = "http://127.0.0.1:9/api/webhooks/123456789012345678/abcDEF_123-xyz";

fn bot_cycle(thread: bool, mode: PublishMode) -> Cycle {
    let mut cycle = fixture_cycle(Some(PublishMode::OnApproval), None);
    cycle.targets.discord = Some(cycle_store::DiscordTarget {
        webhook: None,
        bot: Some(cycle_store::DiscordBot {
            token: "cred:discord-bot/nomad".into(),
            guild: "111111111111111111".into(),
            channel: "987654321098765432".into(),
            thread,
            edit_on_correction: true,
        }),
        publish: Some(mode),
        template: None,
    });
    cycle
}

fn set_hook(rig: &Rig) {
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            HOOK,
        )
        .unwrap();
}

#[test]
fn an_unconfigured_bot_has_no_preview_and_is_not_connected_until_its_token_is_stored() {
    let (rig, _lab) = Rig::with_local_remote(Some(bot_cycle(true, PublishMode::OnApproval)));
    rig.save_draft(&draft());
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan.discord_preview.is_none());
    assert_eq!(plan.not_connected, vec!["discord"]);

    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord-bot/nomad").unwrap(),
            "bot-token-value",
        )
        .unwrap();
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan.not_connected.is_empty());
    let preview = plan.discord_preview.as_ref().expect("bot preview");
    assert_eq!(preview.mode, "bot");
    assert_eq!(preview.destination, "#987654321098765432");
    assert!(preview.thread);
    assert!(preview.text.contains("Design the mount"));
    assert!(!preview.text.contains("bot-token-value"));
}

#[test]
fn a_target_that_is_off_is_not_reported_as_not_connected() {
    // Discord off without a secret, GitHub off without a remote.
    let cycle = fixture_cycle(
        Some(PublishMode::Off),
        Some(("cred:discord/nomad", PublishMode::Off)),
    );
    let (rig, _lab) = Rig::local(Some(cycle));
    rig.save_draft(&draft());
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan.not_connected.is_empty(), "{:?}", plan.not_connected);
    assert!(plan.discord_preview.is_none());
}

#[test]
fn the_preview_follows_the_plan_target_filter_and_hides_an_already_posted_message() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    )));
    rig.save_draft(&draft());
    set_hook(&rig);
    assert!(rig
        .publishing
        .plan(MEETING, &["discord".into()])
        .unwrap()
        .discord_preview
        .is_some());
    assert!(rig
        .publishing
        .plan(MEETING, &github_only())
        .unwrap()
        .discord_preview
        .is_none());

    rig.publishing
        .publish(MEETING, &["discord".to_string()])
        .unwrap();
    let plan = rig.publishing.plan(MEETING, &["discord".into()]).unwrap();
    assert!(
        plan.discord_preview.is_none(),
        "a queued message is not sent twice"
    );
}

#[test]
fn a_malformed_webhook_gives_a_note_without_the_secret() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    )));
    rig.save_draft(&draft());
    rig.secrets
        .set(
            &crate::secrets::target_entry("cred:discord/nomad").unwrap(),
            "not-a-url-secret-token-123",
        )
        .unwrap();
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(plan.discord_preview.is_none());
    assert!(plan.notes.iter().any(|n| n.contains("not usable")));
    assert!(!format!("{plan:?}").contains("secret-token-123"));
}

#[test]
fn the_preview_uses_the_real_message_builder_with_issue_links_and_a_pending_report_link() {
    let (rig, _lab) = Rig::with_local_remote(Some(fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    )));
    rig.save_draft(&draft());
    set_hook(&rig);
    // The cycle is linked to a GitHub repository: the commit that comes first in a publish
    // provides the report address, so the preview has no "attached" note.
    {
        let mut repos = rig.repos.lock().unwrap();
        repos[0].github_repo = Some("org/repo".into());
        repos[0].github_api = Some("http://127.0.0.1:1".into());
    }
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let preview = plan.discord_preview.as_ref().expect("preview");
    assert!(preview.report_link_pending);
    assert!(preview.text.contains("/org/repo/blob/"), "{}", preview.text);
    assert!(!preview
        .text
        .contains(publishers::discord::REPORT_ATTACHED_NOTE));

    // GitHub only filtered out of the plan: the message is posted without an address.
    let plan = rig.publishing.plan(MEETING, &["discord".into()]).unwrap();
    let preview = plan.discord_preview.as_ref().expect("preview");
    assert!(!preview.report_link_pending);
    assert!(preview
        .text
        .contains(publishers::discord::REPORT_ATTACHED_NOTE));

    // Exactly what the shared builder gives for the same inputs.
    let d = draft();
    let participants = fixture_cycle(None, None).participants;
    let expected = publishers::discord::meeting_messages(
        &publishers::discord::TextSpec {
            draft: &d,
            participants: &participants,
            header_people: &[],
            template_body: None,
            title: &publishers::discord::meeting_title(&d),
            report_link: "",
            issue_links: "",
            report_attached: true,
        },
        false,
        Vec::new(),
    )
    .unwrap()
    .0
    .into_iter()
    .map(|m| m.content)
    .collect::<Vec<_>>();
    assert_eq!(preview.messages, expected);

    // Issue links that already exist are part of the message.
    {
        let s = rig.store.lock().unwrap();
        let (op, _) = s
            .enqueue_op(
                &store::NewOp {
                    meeting_id: MEETING.into(),
                    target: OutboxTarget::Issues,
                    kind: OutboxKind::CreateIssue,
                    op_key: "issue:i1".into(),
                    payload: "{}".into(),
                    after_op_key: None,
                },
                1,
            )
            .unwrap();
        let _ = s.claim_next_op(2, &[]).unwrap();
        s.complete_op(
            op.id,
            r#"{"number":7,"url":"https://example.org/7","title":"Mount"}"#,
            3,
        )
        .unwrap();
    }
    let plan = rig.publishing.plan(MEETING, &["discord".into()]).unwrap();
    let preview = plan.discord_preview.as_ref().expect("preview");
    assert!(
        preview.text.contains("[#7 Mount](https://example.org/7)"),
        "{}",
        preview.text
    );
}

#[test]
fn a_long_message_is_split_like_the_real_post() {
    let mut cycle = fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    );
    cycle.targets.discord.as_mut().unwrap().template = Some("long".into());
    let (rig, lab) = Rig::with_local_remote(Some(cycle));
    let long_body = format!(
        "{}\n",
        "A line of the template text that repeats.\n".repeat(120)
    );
    lab.repo()
        .write_template(
            "NOMAD",
            &cycle_store::Template {
                name: "long".into(),
                sections: Vec::new(),
                body: long_body,
            },
        )
        .unwrap();
    rig.save_draft(&draft());
    set_hook(&rig);
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let preview = plan.discord_preview.as_ref().expect("preview");
    assert!(preview.messages.len() > 1, "{}", preview.messages.len());
    assert!(preview
        .messages
        .iter()
        .all(|m| publishers::discord::content_units(m) <= publishers::discord::MAX_CONTENT_UNITS));
    let json = serde_json::to_value(&plan).unwrap();
    assert_eq!(
        json["discordPreview"]["messages"].as_array().unwrap().len(),
        preview.messages.len()
    );
    assert_eq!(json["discordPreview"]["reportLinkPending"], false);
}

#[test]
fn renaming_a_speaker_of_a_published_meeting_is_an_unsent_change_of_the_report_only() {
    let (rig, lab) = gated(Visibility::Private);
    std::fs::write(
        rig.meeting_dir().join("work").join("transcript.json"),
        serde_json::json!({
            "version": 1,
            "meeting_id": MEETING,
            "language": "en",
            "speakers": [
                { "id": "system:SPEAKER_01", "label": "Speaker 1", "kind": "voice", "track": "system" }
            ],
            "segments": [
                { "id": 1, "start_ms": 0, "end_ms": 3000, "track": "system", "speaker": "system:SPEAKER_01", "text": "Hello.", "words": [] }
            ]
        })
        .to_string(),
    )
    .unwrap();
    {
        let s = rig.store.lock().unwrap();
        s.create_participant("p-ola", "Ola", 1).unwrap();
        s.put_meeting_voices(
            MEETING,
            &[store::VoiceRow {
                voice_id: "system:SPEAKER_01".into(),
                track: "system".into(),
                label: "SPEAKER_01".into(),
                embedding: vec![1.0],
                speech_ms: 3_000,
                decision: store::VoiceDecision::Auto,
                score: Some(0.92),
                matched_participant: Some("p-ola".into()),
                assigned_participant: Some("p-ola".into()),
                confirmed: true,
                auto_confirmed: false,
                merged_into: None,
            }],
        )
        .unwrap();
    }
    rig.save_draft(&draft());
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert_eq!(rig.tick().done, 2);

    assert!(rig
        .store
        .lock()
        .unwrap()
        .rename_participant("p-ola", "Ola Nowak")
        .unwrap());
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    let update = plan.update.expect("update preview");
    assert!(update.unsent_changes);
    assert!(update.diff.people_changed);

    let sent = rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert_eq!(sent.queued, 1);
    assert_eq!(rig.tick().done, 1);
    assert!(remote_file(&lab, "report-update.md").contains("Ola Nowak"));
    let plan = rig.publishing.plan(MEETING, &[]).unwrap();
    assert!(!plan.update.expect("update preview").unsent_changes);
}

// ----- decisions on status changes after publishing ------------------------------------------------

/// The click on a status card, as the command does it.
fn click(rig: &Rig, decision: Decision) {
    let repos = rig.repos.lock().unwrap().clone();
    let dir = rig.meeting_dir();
    let store = rig.store.lock().unwrap();
    crate::draft_commands::set_decision_in_store(
        &store,
        &repos,
        &Default::default(),
        &dir,
        MEETING,
        "s1",
        decision,
        None,
        1,
    )
    .unwrap();
}

fn ticked(rig: &Rig, key: &str) -> bool {
    rig.store
        .lock()
        .unwrap()
        .list_task_completions("NOMAD")
        .unwrap()
        .iter()
        .any(|c| c.task_key == key && c.done)
}

#[test]
fn in_a_published_meeting_a_task_follows_the_decision_only_when_the_update_is_queued() {
    let (rig, lab) = gated(Visibility::Private);
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let key = format!("#{number}");
    let mut d = draft();
    d.status_proposals = vec![proposal(
        "s1",
        &key,
        ProposedStatus::Done,
        Decision::Proposed,
    )];
    rig.save_draft(&d);
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    rig.tick();
    let open = || lab.github.issue(REPO, number).unwrap().open;

    click(&rig, Decision::Approved);
    assert!(!ticked(&rig, &key), "not sent yet");
    assert!(open());
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(ticked(&rig, &key));
    rig.tick();
    assert!(!open());

    click(&rig, Decision::Rejected);
    assert!(!ticked(&rig, &key), "a withdrawal does not wait");
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(!ticked(&rig, &key));
    rig.tick();
    assert!(open());

    // Approved, withdrawn and approved again is recorded again.
    click(&rig, Decision::Approved);
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    assert!(ticked(&rig, &key));
    rig.tick();
    click(&rig, Decision::Rejected);
    rig.publishing.publish_meeting_update(MEETING).unwrap();
    rig.tick();

    let link = IssueLink {
        number,
        meeting: MEETING.into(),
        item: "i1".into(),
        open: true,
    };
    let path = Repo::open(&lab.clone_dir)
        .unwrap()
        .issue_cache_path("NOMAD")
        .unwrap();
    let mut cache = IssueCache::load(&path);
    cache.links = vec![link];
    cache.save(&path).unwrap();

    // The newest status operation of the issue is the reopening, so ticking acts again.
    assert!(rig.publishing.sync_task_done("NOMAD", &key, true).unwrap());
    rig.tick();
    assert!(!open());
    assert!(!rig.publishing.sync_task_done("NOMAD", &key, true).unwrap());
}

#[test]
fn a_withdrawn_click_cancels_the_queued_status_operation() {
    let (rig, lab) = gated(Visibility::Private);
    let number = lab.github.add_issue(REPO, "Mount the camera", &[]);
    let mut d = draft();
    d.status_proposals = vec![proposal(
        "s1",
        &format!("#{number}"),
        ProposedStatus::Done,
        Decision::Approved,
    )];
    rig.save_draft(&d);
    rig.publishing.publish(MEETING, &github_only()).unwrap();

    click(&rig, Decision::Rejected);
    let op = rig
        .ops()
        .into_iter()
        .find(|o| o.op_key == "status:s1")
        .unwrap();
    assert_eq!(op.state, OpState::Cancelled);
    rig.tick();
    assert!(lab.github.issue(REPO, number).unwrap().open);
}

#[test]
fn a_task_is_recorded_only_for_a_change_queued_for_github() {
    // No GitHub link: nothing can be queued for the issue.
    let (rig, _lab) =
        Rig::with_local_remote(Some(fixture_cycle(Some(PublishMode::OnApproval), None)));
    let mut d = draft();
    d.status_proposals = vec![proposal(
        "s1",
        "#12",
        ProposedStatus::Done,
        Decision::Approved,
    )];
    rig.save_draft(&d);
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    rig.tick();
    rig.publishing.publish(MEETING, &github_only()).unwrap();
    assert!(!ticked(&rig, "#12"));
    click(&rig, Decision::Approved);
    let _ = rig.publishing.publish_meeting_update(MEETING);
    assert!(!ticked(&rig, "#12"));
}
