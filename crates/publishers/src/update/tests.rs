use std::collections::BTreeMap;

use cycle_store::{
    Cycle, DiscordBot, DiscordTarget, Draft, ItemType, Language, NotionProperties, NotionTarget,
    PublishMode,
};
use store::{OpState, OutboxKind, OutboxOp, OutboxTarget};

use super::*;
use crate::gate::RepoVisibility;
use crate::github::RepoRef;
use crate::plan::{GithubIdentity, COMMIT_KEY, DISCORD_KEY};
use crate::testing::fixtures::{cycle as fixture_cycle, draft as fixture_draft, item, task};

const MEETING: &str = "20261113-140501";

fn repo_facts(visibility: RepoVisibility, confirmed: bool) -> RepoFacts {
    RepoFacts {
        github: Some(GithubIdentity {
            repo: RepoRef::parse("owner/rover").unwrap(),
            api: "https://api.github.com".into(),
        }),
        has_remote: true,
        visibility,
        confirmed,
    }
}

fn op(id: i64, target: OutboxTarget, kind: OutboxKind, key: &str, state: OpState) -> OutboxOp {
    OutboxOp {
        id,
        meeting_id: MEETING.into(),
        target,
        kind,
        op_key: key.into(),
        payload: "{}".into(),
        state,
        attempts: 0,
        next_attempt_unix_ms: None,
        last_error: None,
        result: None,
        after_id: None,
        created_unix_ms: id,
        updated_unix_ms: id,
    }
}

fn done_commit(id: i64) -> OutboxOp {
    let mut o = op(
        id,
        OutboxTarget::Github,
        OutboxKind::CommitMeeting,
        COMMIT_KEY,
        OpState::Done,
    );
    o.result = Some(r#"{"pushed":true,"folder":"2026-11-13"}"#.into());
    o
}

fn done_issue(id: i64, item_id: &str, number: u64) -> OutboxOp {
    let mut o = op(
        id,
        OutboxTarget::Issues,
        OutboxKind::CreateIssue,
        &issue_key(item_id),
        OpState::Done,
    );
    o.result = Some(format!(
        r#"{{"number":{number},"url":"https://github.com/owner/rover/issues/{number}","title":"Task"}}"#
    ));
    o
}

fn done_discord(id: i64) -> OutboxOp {
    op(
        id,
        OutboxTarget::Discord,
        OutboxKind::PostDiscord,
        DISCORD_KEY,
        OpState::Done,
    )
}

fn done_notion(id: i64, item_id: &str) -> OutboxOp {
    op(
        id,
        OutboxTarget::Notion,
        OutboxKind::ExportNotion,
        &notion_key(item_id),
        OpState::Done,
    )
}

fn full_cycle() -> Cycle {
    let mut c = fixture_cycle(
        Some(PublishMode::OnApproval),
        Some(("cred:discord/nomad", PublishMode::OnApproval)),
    );
    c.targets.notion = Some(NotionTarget {
        token: "cred:notion/nomad".into(),
        database: "0123456789abcdef0123456789abcdef".into(),
        data_source: None,
        publish: Some(PublishMode::OnApproval),
        properties: NotionProperties::default(),
    });
    c
}

fn base_draft() -> Draft {
    let mut d = fixture_draft(
        MEETING,
        vec![
            task("i1", "Design the mount", Some("alex"), Some("2026-11-20")),
            task("i2", "Order the wheels", Some("sam"), None),
            item("i3", ItemType::Decision, "Use six wheels"),
        ],
        vec![],
    );
    d.short_title = Some("Wheel design review".into());
    d
}

fn build_with(
    cycle: &Cycle,
    repo: &RepoFacts,
    existing: &[OutboxOp],
    baseline_draft: &Draft,
    baseline_report: &str,
    current_draft: &Draft,
    current_report: &str,
) -> UpdatePlan {
    build(&UpdatePlanInput {
        meeting_id: MEETING,
        cycle,
        global_rules: GlobalPublishRules::default(),
        repo,
        discord_webhook_set: true,
        discord_bot_token_set: true,
        notion_token_set: true,
        existing,
        other_ops: &[],
        existing_refs: &[],
        baseline_draft,
        baseline_report,
        original_date: Some(&baseline_draft.date),
        original_snapshot: Some("20261113-140501/work/publish/0"),
        current_draft,
        current_report,
        snapshot_dir: "20261113-140501/work/publish/2",
        out_dir: "20261113-140501/work/corrections-out",
        in_repository: true,
        anchors: &BTreeMap::new(),
        locally_done: &[],
        report_edited: true,
        report_only: false,
        people_changed: false,
    })
}

#[test]
fn diff_detects_report_tasks_added_changed_removed_and_date_change() {
    let base = base_draft();
    let identical = diff(&base, "# Report\n", &base, "# Report\n");
    assert!(!identical.has_changes());

    // Report only changed (hand override)
    let rep = diff(&base, "# Old\n", &base, "# New\n");
    assert!(rep.report_changed);
    assert!(!rep.tasks_affected());
    assert!(!rep.other_changed);
    assert!(rep.has_changes());

    // Task changed (assignee + due), task added, task removed
    let mut curr = base.clone();
    curr.items[0].assignee = Some("sam".into());
    curr.items[0].due = Some("2026-11-25".into());
    curr.items.remove(1); // i2 removed
    curr.items
        .push(task("i4", "Test brakes", Some("alex"), None));
    let tdiff = diff(&base, "# Report\n", &curr, "# Report\n");
    assert!(!tdiff.report_changed);
    assert_eq!(tdiff.tasks_changed, ["i1"]);
    assert_eq!(tdiff.tasks_added, ["i4"]);
    assert_eq!(tdiff.tasks_removed, ["i2"]);
    assert!(!tdiff.other_changed);

    // Date change
    let mut dated = base.clone();
    dated.date = "2026-11-14".into();
    let ddiff = diff(&base, "# Report\n", &dated, "# Report\n");
    assert!(ddiff.other_changed);
    assert!(ddiff.has_changes());
}

#[test]
fn update_title_and_meeting_line_follow_language_and_date_correction() {
    let cycle = full_cycle();
    let mut d = base_draft();
    assert_eq!(
        update_title(&d, Some("2026-11-13")),
        "Update to the meeting from 2026-11-13"
    );
    assert_eq!(
        meeting_line(&cycle, &d),
        "Nomad rover - Wheel design review"
    );

    // Date corrected
    d.date = "2026-11-14".into();
    assert_eq!(
        update_title(&d, Some("2026-11-13")),
        "Update to the meeting from 2026-11-14 (published as 2026-11-13)"
    );

    // Polish + no short title fallback
    d.language = Language::Pl;
    d.short_title = None;
    assert_eq!(
        update_title(&d, Some("2026-11-14")),
        "Aktualizacja spotkania z 2026-11-14"
    );
    assert_eq!(
        meeting_line(&cycle, &d),
        "Nomad rover - Spotkanie NOMAD 2026-11-14"
    );
}

#[test]
fn update_plan_only_targets_done_ops_and_chains_after_report_update() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    let mut curr = base.clone();
    curr.items[0].text = "Design the improved mount".into();
    curr.items.remove(1); // i2 removed
    curr.items
        .push(task("i4", "Test brakes", Some("alex"), None));

    // Only GitHub + Issues + Discord + Notion are Done
    let existing = vec![
        done_commit(1),
        done_issue(2, "i1", 11),
        done_issue(3, "i2", 12),
        done_discord(4),
        done_notion(5, "i1"),
        done_notion(6, "i2"),
    ];
    let plan = build_with(&cycle, &repo, &existing, &base, "# Old\n", &curr, "# New\n");
    assert!(!plan.is_blocked(), "{:?}", plan.blocks);
    assert_eq!(plan.seq, 1);

    let keys: Vec<&str> = plan.ops.iter().map(|o| o.op_key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "report-update:1",
            "issue-update:1:i1",
            "issue:i4",
            "notion:i1:r2",
            "notion:i4",
            "discord-update:1",
        ]
    );

    // Chaining: issues and discord wait for report-update:1
    assert_eq!(plan.ops[0].after_op_key.as_deref(), Some("commit"));
    assert_eq!(plan.ops[1].after_op_key.as_deref(), Some("report-update:1"));
    assert_eq!(plan.ops[2].after_op_key.as_deref(), Some("report-update:1"));
    assert_eq!(plan.ops[5].after_op_key.as_deref(), Some("report-update:1"));

    // Every op payload carries the update snapshot
    for o in &plan.ops {
        let v: Value = serde_json::from_str(&o.payload).unwrap();
        assert_eq!(
            v.get("snapshot").and_then(Value::as_str),
            Some("20261113-140501/work/publish/2"),
            "op {} missing snapshot",
            o.op_key
        );
    }

    // Removed task notes for GitHub issue #12 and Notion
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("issue #12 stays open on GitHub")),
        "{:?}",
        plan.notes
    );
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("Notion page for removed task i2 stays in Notion")),
        "{:?}",
        plan.notes
    );
}

#[test]
fn discord_only_meeting_gets_discord_update_without_nothing_to_publish() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    let mut curr = base.clone();
    curr.items[0].text = "Updated task".into();

    // Only Discord is Done (no GitHub commit, no Notion)
    let existing = vec![done_discord(1)];
    let plan = build_with(&cycle, &repo, &existing, &base, "# Old\n", &curr, "# New\n");
    assert!(!plan.is_blocked(), "{:?}", plan.blocks);
    let keys: Vec<&str> = plan.ops.iter().map(|o| o.op_key.as_str()).collect();
    assert_eq!(keys, ["discord-update:1"]);
    assert_eq!(plan.ops[0].kind, OutboxKind::EditDiscord);
    assert_eq!(plan.ops[0].after_op_key, None);
    assert_eq!(plan.targets, ["discord"]);
}

#[test]
fn seq_is_shared_across_prefixes_and_superseded_groups_are_detected() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    let mut curr = base.clone();
    curr.items[0].text = "Updated again".into();

    let mut existing = vec![
        done_commit(1),
        done_issue(2, "i1", 11),
        done_discord(3),
        op(
            4,
            OutboxTarget::Discord,
            OutboxKind::EditDiscord,
            "discord-update:2",
            OpState::Cancelled,
        ),
        op(
            5,
            OutboxTarget::Issues,
            OutboxKind::CreateIssue,
            "issue-update:3:i1",
            OpState::Failed,
        ),
        op(
            6,
            OutboxTarget::Github,
            OutboxKind::CommitCorrection,
            "report-update:3",
            OpState::Queued,
        ),
    ];
    existing[5].payload = to_json(&ReportUpdatePayload {
        cycle: "NOMAD".into(),
        meeting_date: "2026-11-13".into(),
        seq: 3,
        out_dir: "out".into(),
        report_markdown: "# Mid".into(),
        title: Some("Update".into()),
        meeting_line: None,
        snapshot: Some("20261113-140501/work/publish/2".into()),
        write_report: true,
        meeting_json: false,
        topics: Vec::new(),
    });

    assert_eq!(superseded_update_ops(&existing), [5, 6]);
    assert_eq!(
        baseline_snapshot(&existing).as_deref(),
        Some("20261113-140501/work/publish/2")
    );

    let plan = build_with(&cycle, &repo, &existing, &base, "# Mid", &curr, "# Latest");
    assert_eq!(plan.seq, 4);
    assert!(plan.ops.iter().any(|o| o.op_key == "report-update:4"));
    assert!(plan.ops.iter().any(|o| o.op_key == "issue-update:4:i1"));
    assert!(plan.ops.iter().any(|o| o.op_key == "discord-update:4"));
}

#[test]
fn public_repo_gate_blocks_github_update_but_not_discord_only() {
    let cycle = full_cycle();
    let public_unconfirmed = repo_facts(RepoVisibility::Public, false);
    let base = base_draft();
    let mut curr = base.clone();
    curr.items[0].text = "Changed".into();

    let gh = build_with(
        &cycle,
        &public_unconfirmed,
        &[done_commit(1)],
        &base,
        "# Old",
        &curr,
        "# New",
    );
    assert!(matches!(
        gh.blocks.as_slice(),
        [Block::PublicRepoUnconfirmed { visibility }] if visibility == "public"
    ));

    // Discord-only update is not blocked by public repo gate.
    let dc = build_with(
        &cycle,
        &public_unconfirmed,
        &[done_discord(1)],
        &base,
        "# Old",
        &curr,
        "# New",
    );
    assert!(!dc.is_blocked(), "{:?}", dc.blocks);
}

#[test]
fn off_unconfigured_and_failed_original_targets_produce_notes_not_errors() {
    let mut cycle = full_cycle();
    cycle.targets.github.as_mut().unwrap().publish = Some(PublishMode::Off);
    cycle.targets.notion.as_mut().unwrap().database = String::new(); // unconfigured
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    let mut curr = base.clone();
    curr.items[0].text = "Edited".into();

    let existing = vec![
        done_commit(1),
        done_notion(2, "i1"),
        op(
            3,
            OutboxTarget::Discord,
            OutboxKind::PostDiscord,
            DISCORD_KEY,
            OpState::Failed,
        ),
    ];
    let plan = build_with(&cycle, &repo, &existing, &base, "# Old", &curr, "# New");
    assert!(!plan.is_blocked(), "{:?}", plan.blocks);
    assert!(plan.ops.is_empty());
    assert!(
        plan.notes.iter().any(|n| n.contains("github is off")),
        "{:?}",
        plan.notes
    );
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("configure a Notion database")),
        "{:?}",
        plan.notes
    );
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("Discord was not published: retry or cancel")),
        "{:?}",
        plan.notes
    );
}

#[test]
fn busy_check_distinguishes_running_update_and_original_publication() {
    let base = vec![done_commit(1), done_discord(2)];
    assert_eq!(check_busy(&base), Ok(()));

    let mut with_queued_orig = base.clone();
    with_queued_orig.push(op(
        3,
        OutboxTarget::Issues,
        OutboxKind::CreateIssue,
        "issue:i1",
        OpState::Queued,
    ));
    assert_eq!(
        check_busy(&with_queued_orig),
        Err(BusyReason::PublicationInProgress)
    );

    let mut with_running_update = base.clone();
    with_running_update.push(op(
        4,
        OutboxTarget::Discord,
        OutboxKind::EditDiscord,
        "discord-update:1",
        OpState::Running,
    ));
    assert_eq!(
        check_busy(&with_running_update),
        Err(BusyReason::UpdateInProgress)
    );

    // Failed original target does not block update (it is skipped with a note).
    let mut with_failed_orig = vec![done_commit(1)];
    with_failed_orig.push(op(
        2,
        OutboxTarget::Discord,
        OutboxKind::PostDiscord,
        DISCORD_KEY,
        OpState::Failed,
    ));
    assert_eq!(check_busy(&with_failed_orig), Ok(()));
}

#[test]
fn bot_mode_discord_update_mentions_summary_edit_when_enabled() {
    let mut cycle = full_cycle();
    cycle.targets.discord = Some(DiscordTarget {
        webhook: None,
        bot: Some(DiscordBot {
            token: "cred:discord-bot/nomad".into(),
            guild: "400000000000000001".into(),
            channel: "300000000000000001".into(),
            thread: true,
            edit_on_correction: true,
        }),
        publish: Some(PublishMode::OnApproval),
        template: None,
    });
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    let mut curr = base.clone();
    curr.items[0].text = "Changed".into();

    let plan = build_with(
        &cycle,
        &repo,
        &[done_discord(1)],
        &base,
        "# Old",
        &curr,
        "# New",
    );
    assert!(!plan.is_blocked());
    assert_eq!(plan.ops.len(), 1);
    assert_eq!(plan.ops[0].op_key, "discord-update:1");
    assert!(plan.lines[0].line.contains("edit the summary"));
}

// ----- review fixes: unsent work carried into the next group, manual re-export, notes -----------

const GROUP1_SNAPSHOT: &str = "20261113-140501/work/publish/1";

fn group_op(
    id: i64,
    target: OutboxTarget,
    kind: OutboxKind,
    key: &str,
    state: OpState,
    item_id: Option<&str>,
) -> OutboxOp {
    let mut o = op(id, target, kind, key, state);
    o.payload = match item_id {
        Some(item) => json!({"item_id": item, "snapshot": GROUP1_SNAPSHOT}).to_string(),
        None => json!({"snapshot": GROUP1_SNAPSHOT}).to_string(),
    };
    o
}

/// Group 1 as `update::build` queues it for edits of task `i1`: nothing of it was sent.
fn group1(state: OpState) -> Vec<OutboxOp> {
    vec![
        group_op(
            10,
            OutboxTarget::Github,
            OutboxKind::CommitCorrection,
            "report-update:1",
            state,
            None,
        ),
        group_op(
            11,
            OutboxTarget::Issues,
            OutboxKind::CreateIssue,
            "issue-update:1:i1",
            state,
            Some("i1"),
        ),
        group_op(
            12,
            OutboxTarget::Notion,
            OutboxKind::ExportNotion,
            "notion:i1:r2",
            state,
            Some("i1"),
        ),
        group_op(
            13,
            OutboxTarget::Discord,
            OutboxKind::EditDiscord,
            "discord-update:1",
            state,
            None,
        ),
    ]
}

fn published_ops() -> Vec<OutboxOp> {
    vec![
        done_commit(1),
        done_issue(2, "i1", 11),
        done_issue(3, "i2", 12),
        done_discord(4),
        done_notion(5, "i1"),
        done_notion(6, "i2"),
    ]
}

fn keys(plan: &UpdatePlan) -> Vec<&str> {
    plan.ops.iter().map(|o| o.op_key.as_str()).collect()
}

#[test]
fn a_queued_group_that_is_superseded_hands_its_unsent_tasks_to_the_new_group() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let original = base_draft();
    // Group 1 (queued, nothing sent) carries the edit of i1; the baseline is its snapshot.
    let mut group1_draft = original.clone();
    group1_draft.items[0].text = "Design the improved mount".into();
    let mut existing = published_ops();
    existing.extend(group1(OpState::Queued));
    // The user then edits i2 and presses Update again.
    let mut current = group1_draft.clone();
    current.items[1].text = "Order the big wheels".into();

    let plan = build_with(
        &cycle,
        &repo,
        &existing,
        &group1_draft,
        "# One\n",
        &current,
        "# One\n",
    );
    // The diff shows the real change only; i1 comes through the carried work.
    assert_eq!(plan.diff.tasks_changed, ["i2"], "{:?}", plan.diff);
    assert!(plan.diff.pending_ops);
    assert_eq!(plan.cancel_ids, [10, 11, 12, 13], "all four moved");
    let k = keys(&plan);
    // i1 is not lost: it is in the new group for GitHub and Notion, and the report and the
    // Discord message of the cancelled group are sent again.
    assert!(k.contains(&"issue-update:2:i1"), "{k:?}");
    assert!(k.contains(&"issue-update:2:i2"), "{k:?}");
    assert!(k.contains(&"notion:i1:r3"), "{k:?}");
    assert!(k.contains(&"notion:i2:r2"), "{k:?}");
    assert!(k.contains(&"report-update:2"), "{k:?}");
    assert!(k.contains(&"discord-update:2"), "{k:?}");
}

#[test]
fn a_queued_group_with_nothing_new_next_to_it_is_left_alone() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let original = base_draft();
    let mut group1_draft = original.clone();
    group1_draft.items[0].text = "Design the improved mount".into();
    let mut existing = published_ops();
    existing.extend(group1(OpState::Queued));
    let plan = build_with(
        &cycle,
        &repo,
        &existing,
        &group1_draft,
        "# One\n",
        &group1_draft,
        "# One\n",
    );
    assert!(!plan.diff.has_changes(), "{:?}", plan.diff);
    assert!(plan.ops.is_empty());
}

#[test]
fn a_failed_issue_update_is_carried_even_when_nothing_else_changed() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let mut group1_draft = base_draft();
    group1_draft.items[0].text = "Design the improved mount".into();
    let mut existing = published_ops();
    // The report went out, the issue update failed for good.
    let mut g1 = group1(OpState::Done);
    g1[1].state = OpState::Failed;
    g1.truncate(2);
    existing.extend(g1);
    let plan = build_with(
        &cycle,
        &repo,
        &existing,
        &group1_draft,
        "# One\n",
        &group1_draft,
        "# One\n",
    );
    assert!(plan.diff.has_changes(), "the failed op shows as unsent");
    assert!(
        plan.diff.tasks_changed.is_empty(),
        "the diff stays the real one"
    );
    // Only the failed work is sent again: no second report file, no second Discord message.
    assert_eq!(keys(&plan), ["issue-update:2:i1"]);
    assert_eq!(plan.cancel_ids, [11]);
}

#[test]
fn a_failed_report_update_alone_is_carried_and_a_removed_task_is_dropped() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let mut group1_draft = base_draft();
    group1_draft.items[0].text = "Design the improved mount".into();
    let mut existing = published_ops();
    let mut g1 = group1(OpState::Done);
    g1[0].state = OpState::Failed;
    g1.truncate(2);
    g1[1].state = OpState::Failed;
    existing.extend(g1);
    // i1 was deleted in the meantime: its issue update has nothing left to send.
    let mut current = group1_draft.clone();
    current.items.remove(0);
    let plan = build_with(
        &cycle,
        &repo,
        &existing,
        &group1_draft,
        "# One\n",
        &current,
        "# One\n",
    );
    let k = keys(&plan);
    assert!(k.contains(&"report-update:2"), "{k:?}");
    assert!(
        !k.iter().any(|key| key.starts_with("issue-update:")),
        "{k:?}"
    );

    // With i1 still there, only the report failed: the report comes again, no issue update.
    let mut existing = published_ops();
    let mut g1 = group1(OpState::Done);
    g1[0].state = OpState::Failed;
    g1.truncate(2);
    existing.extend(g1);
    let plan = build_with(
        &cycle,
        &repo,
        &existing,
        &group1_draft,
        "# One\n",
        &group1_draft,
        "# One\n",
    );
    assert_eq!(keys(&plan)[0], "report-update:2");
    assert!(!keys(&plan)
        .iter()
        .any(|key| key.starts_with("issue-update:")));
}

#[test]
fn a_manual_notion_re_export_is_not_an_update_operation() {
    let mut manual = op(
        20,
        OutboxTarget::Notion,
        OutboxKind::ExportNotion,
        "notion:i1:r2",
        OpState::Queued,
    );
    manual.payload = json!({"item_id": "i1"}).to_string();
    assert!(!is_update_op(&manual));
    assert!(superseded_update_ops(&[manual.clone()]).is_empty());
    // A queued re-export does not stop an update; a running one says "sending", not "publishing".
    assert_eq!(check_busy(&[manual.clone()]), Ok(()));
    manual.state = OpState::Running;
    assert_eq!(check_busy(&[manual]), Err(BusyReason::Sending));
    // The same key written by an update carries the snapshot and does count.
    let mut by_update = op(
        21,
        OutboxTarget::Notion,
        OutboxKind::ExportNotion,
        "notion:i1:r2",
        OpState::Queued,
    );
    by_update.payload = json!({"item_id": "i1", "snapshot": GROUP1_SNAPSHOT}).to_string();
    assert!(is_update_op(&by_update));
    assert_eq!(superseded_update_ops(&[by_update]), [21]);
}

#[test]
fn skipped_tasks_leave_a_note() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    let mut current = base.clone();
    current.items[0].text = "Changed one".into();
    current.items[1].text = "Changed two".into();
    // i1: the original Notion page failed. i2 was ticked locally.
    let mut existing = published_ops();
    existing.retain(|o| o.op_key != "notion:i1");
    let mut failed_page = done_notion(7, "i1");
    failed_page.state = OpState::Failed;
    existing.push(failed_page);
    let input_locally_done = vec!["i2".to_string()];
    let plan = build(&UpdatePlanInput {
        meeting_id: MEETING,
        cycle: &cycle,
        global_rules: GlobalPublishRules::default(),
        repo: &repo,
        discord_webhook_set: true,
        discord_bot_token_set: true,
        notion_token_set: true,
        existing: &existing,
        other_ops: &[],
        existing_refs: &[],
        baseline_draft: &base,
        baseline_report: "# Old\n",
        original_date: Some(&base.date),
        original_snapshot: Some("x/work/publish/0"),
        current_draft: &current,
        current_report: "# Old\n",
        snapshot_dir: "x/work/publish/2",
        out_dir: "x/out",
        in_repository: true,
        anchors: &BTreeMap::new(),
        locally_done: &input_locally_done,
        report_edited: true,
        report_only: false,
        people_changed: false,
    });
    let k = keys(&plan);
    assert!(!k.contains(&"notion:i1:r2"), "{k:?}");
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("Notion page for task i1 was not published")),
        "{:?}",
        plan.notes
    );
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("task i2 is marked done in the app")),
        "{:?}",
        plan.notes
    );
}

#[test]
fn a_new_task_without_a_published_commit_and_a_task_without_an_issue_get_notes() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    let mut current = base.clone();
    current.items[0].text = "Changed".into();
    current
        .items
        .push(task("i9", "A new task", Some("alex"), None));
    // Only the issues were published (no commit), and i1 never got an issue.
    let existing = vec![done_issue(2, "i2", 12)];
    let plan = build_with(
        &cycle, &repo, &existing, &base, "# Old\n", &current, "# Old\n",
    );
    let notes = plan.notes.join("\n");
    assert!(
        notes.contains("new task i9 gets no GitHub issue"),
        "{notes}"
    );
    assert!(
        notes.contains("task i1 has no published GitHub issue"),
        "{notes}"
    );
}

fn plan_with(
    cycle: &Cycle,
    existing: &[OutboxOp],
    baseline: &Draft,
    current: &Draft,
    current_report: &str,
    report_edited: bool,
    report_only: bool,
) -> UpdatePlan {
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    build(&UpdatePlanInput {
        meeting_id: MEETING,
        cycle,
        global_rules: GlobalPublishRules::default(),
        repo: &repo,
        discord_webhook_set: true,
        discord_bot_token_set: true,
        notion_token_set: true,
        existing,
        other_ops: &[],
        existing_refs: &[],
        baseline_draft: baseline,
        baseline_report: "# Old\n",
        original_date: Some(&baseline.date),
        original_snapshot: Some("x/work/publish/0"),
        current_draft: current,
        current_report,
        snapshot_dir: if report_only { "" } else { "x/work/publish/2" },
        out_dir: "x/out",
        in_repository: true,
        anchors: &BTreeMap::new(),
        locally_done: &[],
        report_edited,
        report_only,
        people_changed: false,
    })
}

#[test]
fn a_failed_notion_op_alone_gives_one_op_and_no_second_report_or_discord_message() {
    let cycle = full_cycle();
    let mut group1_draft = base_draft();
    group1_draft.items[0].text = "Design the improved mount".into();
    let mut existing = published_ops();
    let mut g1 = group1(OpState::Done);
    g1[2].state = OpState::Failed;
    existing.extend(g1);
    let plan = plan_with(
        &cycle,
        &existing,
        &group1_draft,
        &group1_draft,
        "# Old\n",
        true,
        false,
    );
    assert_eq!(keys(&plan), ["notion:i1:r3"]);
    assert_eq!(plan.cancel_ids, [12]);
    assert!(plan.diff.has_changes() && !plan.diff.differs());
}

#[test]
fn superseded_work_for_a_target_that_cannot_be_planned_is_not_cancelled() {
    let mut cycle = full_cycle();
    // Discord is switched off for now; a queued discord-update of group 1 is still waiting.
    cycle.targets.discord.as_mut().unwrap().publish = Some(PublishMode::Off);
    let mut group1_draft = base_draft();
    group1_draft.items[0].text = "Design the improved mount".into();
    let mut existing = published_ops();
    existing.extend(group1(OpState::Queued));
    let mut current = group1_draft.clone();
    current.items[1].text = "Order the big wheels".into();
    let plan = plan_with(
        &cycle,
        &existing,
        &group1_draft,
        &current,
        "# Old\n",
        true,
        false,
    );
    let k = keys(&plan);
    assert!(
        !k.iter().any(|key| key.starts_with("discord-update:")),
        "{k:?}"
    );
    assert!(
        !plan.cancel_ids.contains(&13),
        "the Discord update stays queued: {:?}",
        plan.cancel_ids
    );
    assert!(plan.cancel_ids.contains(&11) && plan.cancel_ids.contains(&12));
}

#[test]
fn a_re_rendered_report_is_not_a_change_but_a_hand_edit_is() {
    let cycle = full_cycle();
    let base = base_draft();
    let existing = published_ops();
    let rendered = plan_with(
        &cycle,
        &existing,
        &base,
        &base,
        "# Re-rendered\n",
        false,
        false,
    );
    assert!(!rendered.diff.has_changes());
    assert!(rendered.ops.is_empty());
    let edited = plan_with(
        &cycle,
        &existing,
        &base,
        &base,
        "# Re-rendered\n",
        true,
        false,
    );
    assert_eq!(edited.ops[0].op_key, "report-update:1");
}

#[test]
fn a_report_only_plan_sends_the_report_file_and_nothing_else() {
    let cycle = full_cycle();
    let base = base_draft();
    let mut current = base.clone();
    current.items[0].text = "Changed".into();
    let existing = published_ops();
    let plan = plan_with(&cycle, &existing, &base, &current, "# Edited\n", true, true);
    assert_eq!(keys(&plan), ["report-update:1"]);
    let payload: ReportUpdatePayload = serde_json::from_str(&plan.ops[0].payload).unwrap();
    assert!(payload.snapshot.is_none(), "not a version of the tasks");
}

#[test]
fn a_partly_posted_discord_update_that_is_superseded_is_noted() {
    let cycle = full_cycle();
    let mut group1_draft = base_draft();
    group1_draft.items[0].text = "Design the improved mount".into();
    let mut existing = published_ops();
    let mut g1 = group1(OpState::Failed);
    g1[3].result = Some(r#"{"sent_chunks":1,"text":"x"}"#.into());
    existing.extend(g1);
    let plan = plan_with(
        &cycle,
        &existing,
        &group1_draft,
        &group1_draft,
        "# Old\n",
        true,
        false,
    );
    assert!(
        plan.notes
            .iter()
            .any(|n| n.contains("partly posted to Discord")),
        "{:?}",
        plan.notes
    );
}

#[test]
fn another_running_operation_is_reported_as_sending_not_publishing() {
    let running = op(
        30,
        OutboxTarget::Issues,
        OutboxKind::SetIssueState,
        "task-status:1:1:close",
        OpState::Running,
    );
    assert_eq!(check_busy(&[running]), Err(BusyReason::Sending));
    let mut publishing = op(
        31,
        OutboxTarget::Github,
        OutboxKind::CommitMeeting,
        COMMIT_KEY,
        OpState::Running,
    );
    assert_eq!(
        check_busy(&[publishing.clone()]),
        Err(BusyReason::PublicationInProgress)
    );
    publishing.state = OpState::Queued;
    assert_eq!(
        check_busy(&[publishing]),
        Err(BusyReason::PublicationInProgress)
    );
}

#[test]
fn discord_update_baseline_uses_last_delivered_snapshot_not_superseded() {
    let cycle = full_cycle();
    let base = base_draft();
    let mut g1_draft = base.clone();
    g1_draft.items[0].text = "First edit".into();

    // Group 1 queued (not delivered) with report_changed=true.
    let mut existing = published_ops();
    let mut queued_discord = op(
        20,
        OutboxTarget::Discord,
        OutboxKind::EditDiscord,
        "discord-update:1",
        OpState::Queued,
    );
    queued_discord.payload = serde_json::to_string(&DiscordUpdatePayload {
        cycle: cycle.id.clone(),
        meeting_date: base.date.clone(),
        seq: 1,
        snapshot: "x/work/publish/1".into(),
        baseline_snapshot: Some("x/work/publish/0".into()),
        report_changed: true,
        title: "Update".into(),
        meeting_line: None,
        template: None,
    })
    .unwrap();
    existing.push(queued_discord.clone());

    let mut g2_draft = g1_draft.clone();
    g2_draft.items[1].text = "Second edit".into();
    let plan = plan_with(
        &cycle, &existing, &g1_draft, &g2_draft, "# Old\n", true, false,
    );
    let dp: DiscordUpdatePayload = serde_json::from_str(
        &plan
            .ops
            .iter()
            .find(|o| o.op_key == "discord-update:2")
            .expect("discord-update:2")
            .payload,
    )
    .unwrap();
    assert_eq!(
        dp.baseline_snapshot.as_deref(),
        Some("x/work/publish/0"),
        "superseded queued update must not advance the Discord baseline"
    );
    assert!(
        dp.report_changed,
        "report_changed from superseded update must carry forward"
    );

    // Once discord-update:1 is Done, the next update uses its snapshot as baseline.
    let mut done_existing = published_ops();
    queued_discord.state = OpState::Done;
    done_existing.push(queued_discord);
    let plan2 = plan_with(
        &cycle,
        &done_existing,
        &g1_draft,
        &g2_draft,
        "# Old\n",
        true,
        false,
    );
    let dp2: DiscordUpdatePayload = serde_json::from_str(
        &plan2
            .ops
            .iter()
            .find(|o| o.op_key == "discord-update:2")
            .expect("discord-update:2")
            .payload,
    )
    .unwrap();
    assert_eq!(dp2.baseline_snapshot.as_deref(), Some("x/work/publish/1"));
    assert!(!dp2.report_changed);
}

#[test]
fn legacy_discord_update_payload_deserializes_with_defaults() {
    let legacy = r#"{
        "cycle": "NOMAD",
        "meeting_date": "2026-11-13",
        "seq": 1,
        "snapshot": "20261113-140501/work/publish/1",
        "title": "Update to the meeting from 2026-11-13"
    }"#;
    let dp: DiscordUpdatePayload = serde_json::from_str(legacy).unwrap();
    assert_eq!(dp.baseline_snapshot, None);
    assert!(!dp.report_changed);
}

#[test]
fn delivered_discord_snapshot_ignores_skipped_ops_and_ops_without_snapshot() {
    let mk = |id: i64, key: &str, snapshot: Option<&str>, result: Option<&str>| {
        let mut o = op(
            id,
            OutboxTarget::Discord,
            OutboxKind::EditDiscord,
            key,
            OpState::Done,
        );
        o.payload = match snapshot {
            Some(s) => json!({ "snapshot": s }).to_string(),
            None => "{}".to_string(),
        };
        o.result = result.map(String::from);
        o
    };
    let delivered = mk(
        10,
        "discord-update:1",
        Some("snap/1"),
        Some("{\"sent_chunks\":1}"),
    );
    let skipped = mk(
        11,
        "discord-update:2",
        Some("snap/2"),
        Some("{\"skipped\":\"Discord target is not configured\"}"),
    );
    let no_snapshot = mk(12, "discord-update:3", None, None);
    assert_eq!(
        delivered_discord_snapshot(&[delivered, skipped, no_snapshot]).as_deref(),
        Some("snap/1")
    );
}

#[test]
fn a_failed_data_only_update_is_carried_without_creating_a_report_file() {
    let cycle = full_cycle();
    let base = base_draft();
    let mut existing = published_ops();
    let mut data = op(
        20,
        OutboxTarget::Github,
        OutboxKind::CommitCorrection,
        "report-update:1",
        OpState::Failed,
    );
    data.payload = serde_json::json!({
        "cycle": "NOMAD",
        "meeting_date": "2026-11-13",
        "seq": 1,
        "out_dir": "out",
        "report_markdown": "# R",
        "write_report": false,
        "meeting_json": true,
    })
    .to_string();
    existing.push(data);

    let plan = plan_with(&cycle, &existing, &base, &base, "# R", false, false);
    assert_eq!(keys(&plan), ["report-update:2"]);
    let payload: ReportUpdatePayload = serde_json::from_str(&plan.ops[0].payload).unwrap();
    assert!(!payload.write_report && payload.meeting_json);
    assert_eq!(
        plan.lines[0].line,
        "Update meeting.json in the repository and push"
    );
    assert_eq!(plan.cancel_ids, [20]);

    // A report-only update cannot write meeting.json: that work stays where it is.
    let report_only = plan_with(&cycle, &existing, &base, &base, "# Edited", true, true);
    assert!(!report_only.cancel_ids.contains(&20));
}

fn plan_people(existing: &[OutboxOp], report_edited: bool, report_only: bool) -> UpdatePlan {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let base = base_draft();
    build(&UpdatePlanInput {
        meeting_id: MEETING,
        cycle: &cycle,
        global_rules: GlobalPublishRules::default(),
        repo: &repo,
        discord_webhook_set: true,
        discord_bot_token_set: true,
        notion_token_set: true,
        existing,
        other_ops: &[],
        existing_refs: &[],
        baseline_draft: &base,
        baseline_report: "# Old\n",
        original_date: Some(&base.date),
        original_snapshot: Some("x/work/publish/0"),
        current_draft: &base,
        current_report: "# New\n",
        snapshot_dir: "x/work/publish/2",
        out_dir: "x/out",
        in_repository: true,
        anchors: &BTreeMap::new(),
        locally_done: &[],
        report_edited,
        report_only,
        people_changed: true,
    })
}

#[test]
fn changed_people_alone_add_a_report_file_and_no_discord_notion_or_issue_operation() {
    let plan = plan_people(&published_ops(), false, false);
    assert!(plan.diff.people_changed);
    assert!(plan.diff.has_changes());
    assert!(!plan.diff.differs());
    assert_eq!(keys(&plan), ["report-update:1"]);

    // A hand-edited report keeps its own text, and the report-only command never follows them.
    assert!(
        !plan_people(&published_ops(), true, false)
            .diff
            .people_changed
    );
    assert!(plan_people(&published_ops(), false, true).ops.is_empty());
}

#[test]
fn changed_people_take_over_the_unsent_work_of_an_earlier_update() {
    for state in [OpState::Queued, OpState::Failed] {
        let mut existing = published_ops();
        existing.extend(group1(state));
        let plan = plan_people(&existing, false, false);
        let mut planned = keys(&plan);
        planned.sort_unstable();
        assert!(planned.contains(&"report-update:2"), "{planned:?}");
        assert!(planned.contains(&"issue-update:2:i1"), "{planned:?}");
        assert!(planned.contains(&"discord-update:2"), "{planned:?}");
        assert_eq!(plan.cancel_ids.len(), 4, "{planned:?}");
    }
}

fn described(existing: &[OutboxOp], cycle: &Cycle, repo: &RepoFacts, edit: &Draft) -> UpdatePlan {
    let base = base_draft();
    build_with(cycle, repo, existing, &base, "# R", edit, "# R")
}

#[test]
fn a_description_alone_updates_the_issue_and_meeting_json_only() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::Public, true);
    let mut edited = base_draft();
    edited.items[0].details = Some("Four 40x40 profiles.".into());
    let plan = described(&published_ops(), &cycle, &repo, &edited);
    assert_eq!(plan.diff.task_details_changed, ["i1"]);
    assert!(plan.diff.has_changes());
    assert!(!plan.diff.differs() && !plan.diff.tasks_affected());
    assert_eq!(keys(&plan), ["report-update:1", "issue-update:1:i1"]);
    let report: ReportUpdatePayload = serde_json::from_str(&plan.ops[0].payload).unwrap();
    assert!(!report.write_report && report.meeting_json);
    assert!(plan
        .notes
        .iter()
        .any(|n| n == "1 issue includes a description from the meeting"));
    assert_eq!(
        serde_json::to_value(&plan.diff).unwrap()["taskDetailsChanged"],
        serde_json::json!(["i1"])
    );

    // A removed description is a change too: the issue loses it.
    let removed = build_with(
        &cycle,
        &repo,
        &published_ops(),
        &edited,
        "# R",
        &base_draft(),
        "# R",
    );
    assert_eq!(keys(&removed), ["report-update:1", "issue-update:1:i1"]);
    let issue: serde_json::Value = serde_json::from_str(&removed.ops[1].payload).unwrap();
    assert!(issue.get("details").is_none());

    // Without issues only `meeting.json` changes.
    let mut no_issues = full_cycle();
    no_issues.targets.github.as_mut().unwrap().issues = false;
    let plan = described(&published_ops(), &no_issues, &repo, &edited);
    assert_eq!(keys(&plan), ["report-update:1"]);

    // Never published to the repository: a note and nothing sent.
    let plan = described(&[done_discord(1)], &cycle, &repo, &edited);
    assert!(plan.ops.is_empty(), "{:?}", keys(&plan));
    assert!(plan
        .notes
        .iter()
        .any(|n| n.contains("GitHub was not published yet")));
}

#[test]
fn a_description_takes_over_the_unsent_work_of_an_earlier_update() {
    let cycle = full_cycle();
    let repo = repo_facts(RepoVisibility::NotPublic, false);
    let mut edited = base_draft();
    edited.items[1].details = Some("Six wheels.".into());
    let mut existing = published_ops();
    existing.extend(group1(OpState::Queued));
    let plan = described(&existing, &cycle, &repo, &edited);
    let mut planned = keys(&plan);
    planned.sort_unstable();
    assert!(planned.contains(&"issue-update:2:i1"), "{planned:?}");
    assert!(planned.contains(&"issue-update:2:i2"), "{planned:?}");
    assert_eq!(plan.cancel_ids.len(), 4, "{planned:?}");
}
