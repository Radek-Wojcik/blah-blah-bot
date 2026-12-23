//! Tests of the dispatcher over the lab: a local bare remote, a fake GitHub and a fake Discord.

use std::collections::BTreeMap;

use cycle_store::{Decision, ItemType, ProposedStatus};
use store::OpState;

use super::*;
use crate::flow;
use crate::plan::{DiscordPayload, COMMIT_KEY};
use crate::rules::{PublishTarget, Trigger};
use crate::testing::fixtures::{item, proposal, task};
use crate::testing::github::{secondary_rate_limit, Visibility};
use crate::testing::lab::{lab_draft, Lab, LabOptions, MEETING, TOKEN};
use crate::testing::{Fault, Reply};

const BOTH: [PublishTarget; 2] = [PublishTarget::Github, PublishTarget::Discord];
const GITHUB: [PublishTarget; 1] = [PublishTarget::Github];
const DISCORD: [PublishTarget; 1] = [PublishTarget::Discord];

fn anchors() -> BTreeMap<String, String> {
    BTreeMap::from([("i1".to_string(), "t-00-12-25".to_string())])
}

fn draft() -> cycle_store::Draft {
    lab_draft(
        vec![
            task("i1", "Design the mount", Some("alex"), Some("2026-11-20")),
            task("i2", "Order the wheels", Some("sam"), None),
            item("i3", ItemType::Decision, "Use six wheels"),
        ],
        vec![],
    )
}

fn publish(lab: &Lab, targets: &[PublishTarget]) {
    lab.publish(&draft(), Trigger::Explicit, targets, &anchors())
        .expect("publish");
}

fn state_of(lab: &Lab, key: &str) -> OpState {
    lab.op(key).state
}

#[test]
fn a_commit_lands_in_the_remote_and_the_publication_is_recorded() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    let report = lab.tick();
    assert_eq!(
        report.done,
        3,
        "the commit and two issues: {:?}",
        lab.states()
    );

    let paths = lab.remote_paths();
    for want in [
        "meetings/NOMAD/2026-11-13/meeting.json",
        "meetings/NOMAD/2026-11-13/report.md",
        "meetings/NOMAD/2026-11-13/transcript.md",
        "meetings/NOMAD/2026-11-13/img/0001-00-12-41.png",
    ] {
        assert!(paths.contains(&want.to_string()), "{want} in {paths:?}");
    }
    let row = lab
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .unwrap();
    assert_eq!(row.folder.as_deref(), Some("2026-11-13"));
    assert_eq!(row.commit_sha.as_deref().map(str::len), Some(40));
    assert!(row.published_unix_ms.is_some());
    let url = row.report_url.unwrap();
    assert!(
        url.ends_with("/owner/rover/blob/main/meetings/NOMAD/2026-11-13/report.md"),
        "{url}"
    );
    assert_eq!(lab.env.repo_changes.lock().unwrap().as_slice(), ["NOMAD"]);
    assert!(
        *lab.env.changes.lock().unwrap() >= 6,
        "announced at claim and at the end"
    );

    let result: Value =
        serde_json::from_str(lab.op(COMMIT_KEY).result.as_deref().unwrap()).unwrap();
    assert_eq!(result["folder"], "2026-11-13");
    assert_eq!(result["pushed"], true);
    // The new topic of the meeting is in topics.yaml on the remote.
    assert!(lab
        .remote_show("meetings/NOMAD/topics.yaml")
        .contains("Wheel size"));
}

#[test]
fn issues_carry_the_report_link_and_the_post_links_the_issues() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &BOTH);
    lab.tick();
    assert!(
        lab.states().iter().all(|(_, s)| *s == "done"),
        "{:?}",
        lab.states()
    );

    let issues = lab.github.issues("owner/rover");
    assert_eq!(issues.len(), 2);
    let first = &issues[0];
    assert_eq!(first.title, "Design the mount");
    assert_eq!(first.assignees, ["alex-gh"]);
    assert!(first.labels.is_empty(), "{:?}", first.labels);
    assert!(first.body.contains("Due: 2026-11-20"));
    assert!(first
        .body
        .contains("blob/main/meetings/NOMAD/2026-11-13/report.md"));
    assert!(first.body.contains("transcript.md#t-00-12-25"));
    assert!(first
        .body
        .contains("bbb:v1 cycle=NOMAD meeting=20261113-140501 item=i1"));

    let posts = lab.discord.messages();
    assert_eq!(posts.len(), 2, "the text and the screenshot");
    assert!(
        posts[0].content.contains("report.md"),
        "{}",
        posts[0].content
    );
    assert!(posts[0].content.contains("Issues:"), "{}", posts[0].content);
    assert!(
        posts[0].content.contains("/issues/1"),
        "{}",
        posts[0].content
    );
    assert_eq!(posts[1].files.len(), 1);
    // The issues were created before the message, which is why it can link them.
    let order: Vec<_> = lab
        .ops()
        .iter()
        .map(|o| (o.op_key.clone(), o.updated_unix_ms))
        .collect();
    assert!(order.iter().any(|(k, _)| k == "discord"));
}

#[test]
fn a_missing_token_fails_for_good_and_a_retry_after_adding_it_works() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    // The token is gone by the time the operations run. The commit goes through (the remote
    // is a folder, and the repository was confirmed as unknown); the issues need a token.
    *lab.env.token.lock().unwrap() = None;
    {
        let ctx = lab.env.context("NOMAD").unwrap();
        let store = lab.store.lock().unwrap();
        flow::confirm_public_repo(&store, lab.env.as_ref(), &ctx).unwrap();
    }
    let report = lab.tick();
    assert_eq!((report.done, report.failed), (1, 2), "{:?}", lab.states());
    let failed = lab.op("issue:i1");
    assert_eq!(failed.state, OpState::Failed);
    assert!(failed
        .last_error
        .unwrap()
        .contains("no GitHub token is stored"));

    *lab.env.token.lock().unwrap() = Some(TOKEN.to_string());
    lab.store
        .lock()
        .unwrap()
        .retry_all_ops(lab.env.now_ms())
        .unwrap();
    let report = lab.tick();
    assert_eq!(report.done, 2);
    assert_eq!(lab.github.issues("owner/rover").len(), 2);
}

#[test]
fn a_rate_limit_waits_as_long_as_the_server_says() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    lab.github.inject_for(
        "POST",
        "/repos/owner/rover/issues",
        Fault::Reply(secondary_rate_limit(120)),
        1,
    );
    let before = lab.env.now_ms();
    let report = lab.tick();
    assert_eq!((report.done, report.retrying), (2, 1), "{:?}", lab.states());
    let waiting = lab.op("issue:i1");
    assert_eq!(waiting.state, OpState::Queued);
    assert_eq!(waiting.attempts, 1);
    assert_eq!(waiting.next_attempt_unix_ms, Some(before + 120_000));
    assert_eq!(
        lab.github.issues("owner/rover").len(),
        1,
        "the second issue did not wait"
    );

    // Not before its time, then at its time.
    assert_eq!(lab.tick().ran(), 0);
    lab.env.advance(120_001);
    assert_eq!(lab.tick().done, 1);
    assert_eq!(lab.github.issues("owner/rover").len(), 2);
}

#[test]
fn the_dispatcher_checks_the_repository_again_before_it_sends() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    // The repository became public after the user queued the publication.
    lab.github.set_visibility("owner/rover", Visibility::Public);
    let report = lab.tick();
    assert_eq!((report.done, report.failed), (0, 1), "{:?}", lab.states());
    let commit = lab.op(COMMIT_KEY);
    assert_eq!(commit.state, OpState::Failed);
    assert!(commit
        .last_error
        .unwrap()
        .starts_with("public_repo_unconfirmed"));
    assert_eq!(lab.remote_commits(), 1, "nothing was pushed");
    assert!(lab.github.issues("owner/rover").is_empty());

    // The user confirms; the refused operations run again.
    let ctx = lab.env.context("NOMAD").unwrap();
    let (visibility, released) = {
        let store = lab.store.lock().unwrap();
        flow::confirm_public_repo(&store, lab.env.as_ref(), &ctx).unwrap()
    };
    assert_eq!(visibility, RepoVisibility::Public);
    assert_eq!(released, 1);
    assert_eq!(lab.tick().done, 3, "{:?}", lab.states());
    assert_eq!(lab.remote_commits(), 2);
}

#[test]
fn a_github_that_cannot_be_reached_is_waited_for_not_taken_for_a_public_repository() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    // The network goes away after the user queued the publication of a private repository.
    lab.github.go_offline();
    let report = lab.tick();
    assert_eq!(
        (report.done, report.retrying, report.failed),
        (0, 1, 0),
        "{:?}",
        lab.states()
    );
    let commit = lab.op(COMMIT_KEY);
    assert_eq!(commit.state, OpState::Queued, "a retry, not a refusal");
    assert!(commit
        .last_error
        .unwrap()
        .contains("cannot check whether the repository is public"));
    assert_eq!(lab.remote_commits(), 1);

    lab.github.go_online();
    lab.env.advance(31_000);
    assert_eq!(lab.tick().done, 3, "{:?}", lab.states());
}

#[test]
fn operations_left_running_by_a_crash_run_again() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    // A process that died while it ran the commit.
    let claimed = lab
        .store
        .lock()
        .unwrap()
        .claim_next_op(lab.env.now_ms(), &[])
        .unwrap()
        .unwrap();
    assert_eq!(claimed.op_key, COMMIT_KEY);
    assert_eq!(state_of(&lab, COMMIT_KEY), OpState::Running);
    assert_eq!(
        lab.tick().ran(),
        0,
        "a running operation is nobody's to take"
    );

    let reset = lab.dispatcher.recover().unwrap();
    assert_eq!(reset, [claimed.id]);
    assert_eq!(
        lab.op(COMMIT_KEY).attempts,
        0,
        "a crash is not a failed attempt"
    );
    assert_eq!(lab.tick().done, 3);
}

#[test]
fn a_dead_network_pauses_the_target_and_is_reported() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    lab.github.go_offline();
    // The visibility cannot be asked and the repository is not confirmed: confirm it as the
    // user would while offline.
    {
        let ctx = lab.env.context("NOMAD").unwrap();
        let store = lab.store.lock().unwrap();
        flow::confirm_public_repo(&store, lab.env.as_ref(), &ctx).unwrap();
    }
    let report = lab.tick();
    assert_eq!(report.done, 1, "the commit goes through the folder remote");
    assert_eq!(report.retrying, 1, "the first issue found nobody home");
    assert_eq!(lab.dispatcher.offline_targets(), [OutboxTarget::Issues]);
    assert_eq!(
        lab.op("issue:i2").state,
        OpState::Queued,
        "the other issue was not even tried in this tick"
    );
    assert_eq!(lab.op("issue:i2").attempts, 0);

    lab.github.go_online();
    lab.env.advance(31_000);
    assert_eq!(lab.tick().done, 2);
    assert!(lab.dispatcher.offline_targets().is_empty());
}

#[test]
fn errors_kept_in_the_outbox_never_hold_a_secret() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &BOTH);
    lab.discord.delete_webhook();
    *lab.env.token.lock().unwrap() = Some("ghp_WrongTokenValue0123456789xx".to_string());
    lab.tick();
    let secrets = [
        TOKEN.to_string(),
        "ghp_WrongTokenValue0123456789xx".to_string(),
        lab.discord.webhook_token(),
        lab.discord.webhook_url(),
    ];
    let mut seen_error = false;
    for op in lab.ops() {
        for text in [
            op.last_error.clone(),
            op.result.clone(),
            Some(op.payload.clone()),
        ]
        .into_iter()
        .flatten()
        {
            seen_error |= op.last_error.is_some();
            for secret in &secrets {
                assert!(
                    !text.contains(secret),
                    "{} leaks a secret: {text}",
                    op.op_key
                );
            }
        }
    }
    assert!(
        seen_error,
        "the test must produce errors: {:?}",
        lab.states()
    );
}

#[test]
fn a_post_resumes_after_the_messages_that_are_out() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &DISCORD);
    let discord = lab.op("discord");
    let payload: DiscordPayload = serde_json::from_str(&discord.payload).unwrap();
    assert_eq!(payload.files.len(), 1);

    // One message went out before the process stopped: the text is posted already.
    {
        let store = lab.store.lock().unwrap();
        let claimed = store.claim_next_op(lab.env.now_ms(), &[]).unwrap().unwrap();
        store
            .set_op_progress(claimed.id, r#"{"sent_chunks":1}"#, lab.env.now_ms())
            .unwrap();
        store
            .fail_op(
                claimed.id,
                Failure::Transient {
                    retry_after_ms: Some(1000),
                },
                "connection lost",
                lab.env.now_ms(),
            )
            .unwrap();
    }
    lab.env.advance(2000);
    assert_eq!(lab.tick().done, 1);
    let posts = lab.discord.messages();
    assert_eq!(posts.len(), 1, "only the rest was sent");
    assert_eq!(
        posts[0].files.len(),
        2,
        "screenshot plus report.md attached when no GitHub report URL exists"
    );
    let result: Value = serde_json::from_str(lab.op("discord").result.as_deref().unwrap()).unwrap();
    assert_eq!(result["sent_chunks"], 2);
}

#[test]
fn a_failed_post_is_sent_once_when_it_goes_through() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &DISCORD);
    lab.discord
        .inject_for("POST", "/api/webhooks", Fault::Reply(Reply::empty(500)), 1);
    assert_eq!(lab.tick().retrying, 1);
    assert!(lab.discord.messages().is_empty());
    lab.env.advance(31_000);
    assert_eq!(lab.tick().done, 1);
    assert_eq!(lab.discord.messages().len(), 2);
}

#[test]
fn a_lost_snapshot_is_a_permanent_failure_with_advice() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &GITHUB);
    let row = lab
        .store
        .lock()
        .unwrap()
        .get_publication(MEETING)
        .unwrap()
        .unwrap();
    std::fs::remove_file(
        lab.env
            .snapshot_root()
            .join(&row.snapshot_dir)
            .join("report.md"),
    )
    .unwrap();
    lab.tick();
    let commit = lab.op(COMMIT_KEY);
    assert_eq!(commit.state, OpState::Failed);
    assert!(commit.last_error.unwrap().contains("lost report.md"));
}

#[test]
fn approved_status_changes_close_issues_and_comment() {
    let lab = Lab::new(LabOptions::default());
    let number = lab.github.add_issue("owner/rover", "Old task", &[]);
    let mut d = draft();
    let mut approved = proposal(
        "s1",
        &format!("#{number}"),
        ProposedStatus::Done,
        Decision::Approved,
    );
    approved.comment = Some("Done on Friday".into());
    d.status_proposals = vec![
        approved,
        proposal("s2", "#99", ProposedStatus::Done, Decision::Proposed),
    ];
    lab.publish(&d, Trigger::Explicit, &GITHUB, &anchors())
        .unwrap();
    assert!(lab.ops().iter().any(|o| o.op_key == "status:s1"));
    assert!(!lab.ops().iter().any(|o| o.op_key == "status:s2"));
    lab.tick();
    let issue = lab.github.issue("owner/rover", number).unwrap();
    assert!(!issue.open);
    assert_eq!(issue.state_reason.as_deref(), Some("completed"));
    assert!(issue.comments[0].body.contains("Done on Friday"));
    assert!(issue.comments[0]
        .body
        .contains("bbb:v1 status meeting=20261113-140501 proposal=s1"));
}

#[test]
fn a_topic_changed_on_the_remote_and_here_reports_both_versions() {
    let lab = Lab::new(LabOptions::default());
    // A colleague rewrote the text of t-1 and pushed it; this clone has not pulled yet.
    let theirs = cycle_store::topics_to_yaml(&[
        cycle_store::Topic {
            id: "t-1".into(),
            text: "Wheel size and tyres".into(),
            status: cycle_store::TopicStatus::Open,
            opened_in: "2026-11-06".into(),
            closed_in: None,
        },
        cycle_store::Topic {
            id: "t-2".into(),
            text: "Battery".into(),
            status: cycle_store::TopicStatus::Open,
            opened_in: "2026-11-06".into(),
            closed_in: None,
        },
    ])
    .unwrap();
    lab.colleagues_push_topics(&theirs);
    let mut d = draft();
    d.status_proposals = vec![proposal(
        "s1",
        "t-1",
        ProposedStatus::Done,
        Decision::Approved,
    )];
    lab.publish(&d, Trigger::Explicit, &GITHUB, &anchors())
        .unwrap();
    lab.tick();
    let result: Value =
        serde_json::from_str(lab.op(COMMIT_KEY).result.as_deref().unwrap()).unwrap();
    let topics = &result["topics"];
    assert_eq!(topics["conflicts"], json!(["t-1"]));
    assert_eq!(
        topics["conflict_details"],
        json!([{
            "id": "t-1",
            "theirs": { "text": "Wheel size and tyres", "status": "open" },
            "ours": { "text": "Wheel size", "status": "closed" },
        }]),
        "last write wins: ours was kept, and both versions are reported"
    );
    // Ours won on the remote.
    assert!(lab
        .remote_show("meetings/NOMAD/topics.yaml")
        .contains("status: closed"));
}

#[test]
fn the_configured_folder_holds_the_meeting_and_the_links_point_to_it() {
    let lab = Lab::new(LabOptions {
        github_path: Some("docs/team-notes"),
        ..LabOptions::default()
    });
    publish(&lab, &BOTH);
    lab.run_until_settled(5);
    assert!(
        lab.ops().iter().all(|o| o.state == OpState::Done),
        "{:?}",
        lab.states()
    );
    let paths = lab.remote_paths();
    for want in [
        "docs/team-notes/NOMAD/2026-11-13/meeting.json",
        "docs/team-notes/NOMAD/2026-11-13/report.md",
        "docs/team-notes/NOMAD/2026-11-13/transcript.md",
    ] {
        assert!(paths.contains(&want.to_string()), "{want} in {paths:?}");
    }
    assert!(
        paths.iter().all(|p| !p.starts_with("meetings/")),
        "nothing in the default folder: {paths:?}"
    );
    let result: Value =
        serde_json::from_str(lab.op(COMMIT_KEY).result.as_deref().unwrap()).unwrap();
    let url = result["report_url"].as_str().unwrap();
    assert!(
        url.ends_with("/blob/main/docs/team-notes/NOMAD/2026-11-13/report.md"),
        "{url}"
    );
    let posts = lab.discord.messages();
    assert!(
        posts[0]
            .content
            .contains("docs/team-notes/NOMAD/2026-11-13/report.md"),
        "{}",
        posts[0].content
    );
}

#[test]
fn a_local_only_repository_plans_no_ops_and_stays_unlocked() {
    let lab = Lab::new(LabOptions {
        remote: false,
        linked: false,
        discord: None,
        ..LabOptions::default()
    });
    let err = lab
        .publish(&draft(), Trigger::Explicit, &GITHUB, &anchors())
        .err()
        .expect("local-only project without remote or GitHub link cannot publish to GitHub");
    assert!(
        matches!(err, crate::flow::StartError::Blocked(ref b) if b == &[crate::plan::Block::NothingToPublish]),
        "{err:?}"
    );
    assert!(lab.ops().is_empty());
    assert!(!crate::flow::is_locked(&lab.store.lock().unwrap(), MEETING).unwrap());
    assert_eq!(
        lab.github.request_count(),
        0,
        "GitHub was not asked anything"
    );
}

#[test]
fn discord_without_github_url_attaches_report_and_has_no_relative_links() {
    let lab = Lab::new(LabOptions::default());
    publish(&lab, &DISCORD);
    lab.run_until_settled(5);
    let posts = lab.discord.messages();
    assert!(!posts.is_empty());
    for post in &posts {
        assert!(
            !post.content.contains("](report.md)"),
            "relative markdown link must not appear in Discord output: {}",
            post.content
        );
    }
    assert!(
        posts[0].content.contains("Full report attached."),
        "plain text footer expected: {}",
        posts[0].content
    );
    let attached_names: Vec<&str> = posts
        .iter()
        .flat_map(|p| p.files.iter().map(|f| f.filename.as_str()))
        .collect();
    assert!(
        attached_names.contains(&"report.md"),
        "report.md should be attached when there is no remote URL: {attached_names:?}"
    );
}

#[test]
fn commit_fails_loudly_when_github_is_linked_without_git_remote() {
    // Reproduces N-15: a project linked to GitHub whose local Git repo has no `origin` remote
    // must fail loudly rather than reporting CommitMeeting as succeeded with `pushed: false`.
    let lab = Lab::new(LabOptions {
        remote: false,
        linked: true,
        discord: None,
        ..LabOptions::default()
    });
    publish(&lab, &GITHUB);
    lab.run_until_settled(5);
    let commit = lab.op(COMMIT_KEY);
    assert_eq!(
        commit.state,
        OpState::Failed,
        "commit without remote must fail loudly, not report success: {commit:?}"
    );
    let err = commit.last_error.as_deref().unwrap_or_default();
    assert!(
        err.contains("no remote configured"),
        "unexpected error: {err}"
    );
}

#[test]
fn discord_bot_without_github_url_attaches_report_and_has_no_relative_links() {
    let lab = Lab::new(LabOptions {
        discord_bot: true,
        ..LabOptions::default()
    });
    publish(&lab, &DISCORD);
    lab.run_until_settled(5);
    let mut posts = lab.discord_bot.messages(&lab.discord_bot.channel_id());
    for thread in lab.discord_bot.threads() {
        posts.extend(lab.discord_bot.messages(&thread.id));
    }
    assert!(!posts.is_empty(), "expected Discord bot post");
    for post in &posts {
        assert!(
            !post.content.contains("](report.md)"),
            "relative markdown link must not appear in Discord bot output: {}",
            post.content
        );
    }
    assert!(
        posts
            .iter()
            .any(|p| p.content.contains("Full report attached.")),
        "expected 'Full report attached.' note: {posts:?}"
    );
    let attached_names: Vec<&str> = posts
        .iter()
        .flat_map(|p| p.files.iter().map(|f| f.filename.as_str()))
        .collect();
    assert!(
        attached_names.contains(&"report.md"),
        "report.md should be attached in Discord bot mode: {attached_names:?}"
    );
}

// ----- meeting updates (WP2b) ---------------------------------------------------------------

fn publish_update_in_lab(
    lab: &Lab,
    updated_draft: &cycle_store::Draft,
    report_md: &str,
) -> flow::UpdateOutcome {
    let ctx = lab.env.context("NOMAD").unwrap();
    let store = lab.store.lock().unwrap();
    flow::publish_meeting_update(
        lab.env.as_ref(),
        &store,
        &flow::PreparedMeetingUpdate {
            meeting_id: MEETING,
            meeting_rel: MEETING,
            draft: updated_draft,
            ctx: &ctx,
            report_md,
            header_people: &[],
            anchors: &anchors(),
            report_edited: true,
            report_only: false,
        },
    )
    .expect("publish_meeting_update")
}

#[test]
fn meeting_update_commits_titled_report_updates_issue_in_place_and_posts_discord_webhook() {
    let lab = Lab::new(LabOptions::default());
    let mut initial = draft();
    initial.short_title = Some("Wheel design".into());
    lab.publish(&initial, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    assert_eq!(lab.github.issues("owner/rover").len(), 2);
    // Close issue #1 on GitHub before the update: issue-update must preserve its closed state.
    lab.github.close_issue("owner/rover", 1);
    let before_discord = lab.discord.messages().len();

    let mut updated = initial.clone();
    updated.items[0].text = "Design the reinforced mount".into();
    updated.items[0].assignee = Some("sam".into());
    let outcome = publish_update_in_lab(&lab, &updated, "## Updated notes\n\nReinforced mount.\n");
    assert_eq!(outcome.plan.seq, 1);
    lab.run_until_settled(5);

    // 1. Report update file has heading + meeting line + report URL, and commit message == title.
    let report_update = lab.remote_show("meetings/NOMAD/2026-11-13/report-update.md");
    assert!(
        report_update.starts_with("# Update to the meeting from 2026-11-13\n\n"),
        "missing update heading:\n{report_update}"
    );
    assert!(
        report_update.contains("Meeting: Nomad rover - Wheel design, report: "),
        "missing meeting + report link line:\n{report_update}"
    );
    assert!(report_update.contains("Reinforced mount."));
    let commit_msg = crate::testing::lab::git(&lab.remote, &["log", "-1", "--pretty=%s", "main"]);
    assert_eq!(commit_msg, "Update to the meeting from 2026-11-13");

    // 2. Existing GitHub issue #1 updated in place (still 2 issues total, state remains closed).
    let issues = lab.github.issues("owner/rover");
    assert_eq!(issues.len(), 2, "must not duplicate issue on update");
    let i1 = issues.iter().find(|i| i.number == 1).unwrap();
    assert_eq!(i1.title, "Design the reinforced mount");
    assert_eq!(i1.assignees, ["sam-gh"]);
    assert!(!i1.open, "issue-update must keep closed state");

    // 3. Discord webhook received update message with title first line, meeting line, and
    //    link to report-update.md; issue links deduplicated (#1 appears once with new title).
    let msgs = lab.discord.messages();
    assert!(msgs.len() > before_discord);
    let update_msg = &msgs[before_discord];
    assert!(
        update_msg.content.starts_with(
            "**Update to the meeting from 2026-11-13**\nNomad rover - Wheel design\n\n"
        ),
        "unexpected Discord update start:\n{}",
        update_msg.content
    );
    assert!(
        update_msg.content.contains("report-update.md"),
        "expected link to report-update.md:\n{}",
        update_msg.content
    );
    let links = lab.dispatcher.issue_links(MEETING).unwrap();
    assert_eq!(
        links.matches("[#1 ").count(),
        1,
        "issue_links must dedupe #1:\n{links}"
    );
    assert!(
        links.contains("Design the reinforced mount"),
        "issue_links must use latest updated title:\n{links}"
    );
}

#[test]
fn meeting_update_finds_its_issue_by_number_when_the_repository_has_many_newer_issues() {
    let lab = Lab::new(LabOptions::default());
    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    assert_eq!(lab.github.issues("owner/rover").len(), 2);
    // More open issues of other people than any listing scan reads (5 pages of 100).
    for n in 0..520 {
        lab.github
            .add_issue("owner/rover", &format!("Unrelated {n}"), &[]);
    }
    let mut updated = initial.clone();
    updated.items[0].text = "Design the reinforced mount".into();
    publish_update_in_lab(&lab, &updated, "## Updated notes\n\nReinforced mount.\n");
    lab.run_until_settled(5);

    let issues = lab.github.issues("owner/rover");
    assert_eq!(
        issues.len(),
        2 + 520,
        "an update must not create a duplicate"
    );
    let i1 = issues.iter().find(|i| i.number == 1).unwrap();
    assert_eq!(i1.title, "Design the reinforced mount");
}

#[test]
fn commit_report_update_does_not_duplicate_existing_heading() {
    let lab = Lab::new(LabOptions::default());
    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &GITHUB, &anchors())
        .unwrap();
    lab.run_until_settled(5);

    let already_headed = "# Update to the meeting from 2026-11-13\n\nCustom body.\n";
    publish_update_in_lab(&lab, &initial, already_headed);
    lab.run_until_settled(5);

    let written = lab.remote_show("meetings/NOMAD/2026-11-13/report-update.md");
    assert_eq!(
        written
            .matches("# Update to the meeting from 2026-11-13")
            .count(),
        1,
        "heading should not be duplicated:\n{written}"
    );
}

#[test]
fn discord_update_webhook_resumes_from_sent_chunks_without_duplicating() {
    let lab = Lab::new(LabOptions {
        discord: Some(cycle_store::PublishMode::OnApproval),
        ..LabOptions::default()
    });
    // Use a cycle Discord template that prints the full summary without cutting to 1 message,
    // so a long summary produces 2 webhook chunks.
    let ctx = lab.env.context("NOMAD").unwrap();
    ctx.repo
        .write_template(
            "NOMAD",
            &cycle_store::Template {
                name: "long-discord".into(),
                body: "# {title}\n\n{summary}\n".into(),
                sections: Vec::new(),
            },
        )
        .unwrap();
    let mut cycle = ctx.cycle.clone();
    cycle.targets.discord.as_mut().unwrap().template = Some("long-discord".into());
    ctx.repo.save_cycle(&cycle).unwrap();

    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &DISCORD, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let before = lab.discord.messages().len();

    let mut updated = initial.clone();
    updated.summary = "Long update paragraph sentence. ".repeat(90);
    publish_update_in_lab(&lab, &updated, "# Report\n");

    // Chunk 0 succeeds (returns 200 with id), chunk 1 fails with 500 -> op retries from chunk 1.
    lab.discord
        .inject(Fault::Reply(Reply::json(200, &json!({"id": "chunk-1"}))), 1);
    lab.discord.inject(Fault::Reply(Reply::empty(500)), 1);
    lab.tick();
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Queued);
    let progress: Value =
        serde_json::from_str(lab.op("discord-update:1").result.as_deref().unwrap()).unwrap();
    assert_eq!(progress["sent_chunks"], 1);

    // Retry resumes at chunk 2 (FakeDiscord records only the remaining chunks, not chunk 1 again).
    lab.run_until_settled(5);
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Done);
    let done_result: Value =
        serde_json::from_str(lab.op("discord-update:1").result.as_deref().unwrap()).unwrap();
    let total = done_result["messages"].as_u64().unwrap() as usize;
    assert!(total >= 2, "expected multi-chunk update: {done_result}");
    assert_eq!(done_result["sent_chunks"], total);
    assert_eq!(
        lab.discord.messages().len() - before,
        total - 1,
        "retry must resume from chunk 2 without re-sending chunk 1"
    );
}

#[test]
fn discord_update_bot_posts_in_thread_edits_summary_and_corrections_skip_update_ops() {
    let lab = Lab::new(LabOptions {
        discord_bot: true,
        discord_thread: true,
        discord_edit_on_correction: true,
        ..LabOptions::default()
    });
    let mut initial = draft();
    initial.short_title = Some("Bot sync".into());
    lab.publish(&initial, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);

    let threads = lab.discord_bot.threads();
    assert_eq!(threads.len(), 1);
    let thread_id = threads[0].id.clone();
    let thread_before = lab.discord_bot.messages(&thread_id).len();

    let mut updated = initial.clone();
    updated.summary = "Updated summary for bot test.".into();
    publish_update_in_lab(&lab, &updated, "# Updated report\n");
    lab.run_until_settled(5);

    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Done);
    let thread_msgs = lab.discord_bot.messages(&thread_id);
    assert!(
        thread_msgs.len() > thread_before,
        "expected update reply in thread"
    );
    assert!(
        thread_msgs
            .last()
            .unwrap()
            .content
            .starts_with("**Update to the meeting from 2026-11-13**\nNomad rover - Bot sync\n\n"),
        "unexpected thread reply: {}",
        thread_msgs.last().unwrap().content
    );
    // Original summary in channel was edited to the new render.
    let chan_msgs = lab.discord_bot.messages(&lab.discord_bot.channel_id());
    assert!(
        chan_msgs[0]
            .content
            .contains("Updated summary for bot test."),
        "summary message should be edited: {}",
        chan_msgs[0].content
    );

    // A correction published AFTER discord-update:1 must skip discord-update ops in
    // meeting_corrections_up_to and succeed cleanly.
    let corr = cycle_store::Correction {
        id: "c1".into(),
        date: "2026-11-15".into(),
        text: "Budget note corrected.".into(),
        item: None,
        issue: None,
    };
    lab.publish_correction(&corr, Trigger::Explicit).unwrap();
    lab.run_until_settled(5);
    assert_eq!(state_of(&lab, "discord-edit:c1"), OpState::Done);
    let chan_after = lab.discord_bot.messages(&lab.discord_bot.channel_id());
    assert!(
        chan_after[0].content.contains("Budget note corrected."),
        "correction edit should succeed after discord-update: {}",
        chan_after[0].content
    );
    // ... and it renders from the newest update, not from the published version.
    assert!(
        chan_after[0]
            .content
            .contains("Updated summary for bot test."),
        "the correction must not revert the summary to the published text: {}",
        chan_after[0].content
    );
}

#[test]
fn a_discord_update_sends_the_text_fixed_at_the_first_attempt() {
    let lab = Lab::new(LabOptions {
        discord: Some(cycle_store::PublishMode::OnApproval),
        ..LabOptions::default()
    });
    let ctx = lab.env.context("NOMAD").unwrap();
    ctx.repo
        .write_template(
            "NOMAD",
            &cycle_store::Template {
                name: "long-discord".into(),
                body: "# {title}\n\n{summary}\n".into(),
                sections: Vec::new(),
            },
        )
        .unwrap();
    let mut cycle = ctx.cycle.clone();
    cycle.targets.discord.as_mut().unwrap().template = Some("long-discord".into());
    ctx.repo.save_cycle(&cycle).unwrap();

    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &DISCORD, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let before = lab.discord.messages().len();

    let mut updated = initial.clone();
    updated.summary = "Long update sentence. ".repeat(90);
    publish_update_in_lab(&lab, &updated, "# Report\n");

    lab.discord
        .inject(Fault::Reply(Reply::json(200, &json!({"id": "chunk-1"}))), 1);
    lab.discord.inject(Fault::Reply(Reply::empty(500)), 1);
    lab.tick();
    let progress: Value =
        serde_json::from_str(lab.op("discord-update:1").result.as_deref().unwrap()).unwrap();
    let text = progress["text"]
        .as_str()
        .expect("the text is stored")
        .to_string();
    assert_eq!(progress["sent_chunks"], 1);

    // Between the attempts the snapshot changes on disk: the retry still sends the stored text.
    let snapshot = lab
        .env
        .snapshot_root()
        .join(format!("{MEETING}/work/publish"));
    for entry in std::fs::read_dir(&snapshot).unwrap() {
        let meeting_json = entry.unwrap().path().join("meeting.json");
        if let Ok(raw) = std::fs::read_to_string(&meeting_json) {
            if raw.contains("Long update sentence.") {
                std::fs::write(
                    &meeting_json,
                    raw.replace("Long update sentence.", "Other."),
                )
                .unwrap();
            }
        }
    }
    lab.run_until_settled(5);
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Done);
    let sent = lab.discord.messages();
    let chunks = discord::split_content(text.trim(), discord::MAX_CONTENT_UNITS);
    assert!(chunks.len() >= 2);
    assert_eq!(sent.len() - before, chunks.len() - 1);
    assert_eq!(
        sent[before].content, chunks[1],
        "the retry continues the stored text"
    );
}

#[test]
fn issue_links_of_an_update_leave_out_removed_tasks() {
    let lab = Lab::new(LabOptions::default());
    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let all = lab.dispatcher.issue_links(MEETING).unwrap();
    assert_eq!(all.matches("[#").count(), 2, "{all}");
    let kept: std::collections::HashSet<String> = ["i1".to_string()].into();
    let some = lab.dispatcher.issue_links_of(MEETING, Some(&kept)).unwrap();
    assert_eq!(some.matches("[#").count(), 1, "{some}");
}

#[test]
fn a_discord_update_shows_the_assignees_but_pings_nobody() {
    let lab = Lab::new(LabOptions {
        discord: Some(cycle_store::PublishMode::OnApproval),
        ..LabOptions::default()
    });
    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &DISCORD, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let before = lab.discord.messages();
    // The first post names alex with a real mention and is allowed to ping that user.
    assert!(
        before[0].content.contains("<@111111111111111111>"),
        "{}",
        before[0].content
    );
    assert_eq!(
        before[0]
            .allowed_mentions
            .as_ref()
            .and_then(|m| m.get("users")),
        Some(&json!(["111111111111111111"]))
    );

    let mut updated = initial.clone();
    updated.items[0].text = "Design the reinforced mount".into();
    publish_update_in_lab(&lab, &updated, "# Report\n");
    lab.run_until_settled(5);
    let sent = lab.discord.messages();
    assert!(sent.len() > before.len());
    let update = &sent[before.len()];
    assert!(
        update.content.starts_with("**Update to the meeting from"),
        "{}",
        update.content
    );
    assert!(
        update.content.contains("<@111111111111111111>"),
        "the assignee is still shown: {}",
        update.content
    );
    for message in &sent[before.len()..] {
        assert_eq!(
            message.allowed_mentions,
            Some(json!({"parse": []})),
            "an update pings nobody: {}",
            message.content
        );
    }
}

#[test]
fn a_second_update_before_the_first_one_went_out_still_sends_the_first_edit() {
    let lab = Lab::new(LabOptions::default());
    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);

    // Update 1 is queued and does not run yet (GitHub is slow or offline); then the user edits
    // another task and presses Update again.
    let mut first = initial.clone();
    first.items[0].text = "Design the reinforced mount".into();
    publish_update_in_lab(&lab, &first, "# Report\n");
    let mut second = first.clone();
    second.items[1].text = "Order the big wheels".into();
    let outcome = publish_update_in_lab(&lab, &second, "# Report\n");
    assert_eq!(outcome.plan.seq, 2);
    assert_eq!(state_of(&lab, "issue-update:1:i1"), OpState::Cancelled);
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Cancelled);

    lab.run_until_settled(5);
    let issues = lab.github.issues("owner/rover");
    let title = |n: u64| issues.iter().find(|i| i.number == n).unwrap().title.clone();
    assert_eq!(
        title(1),
        "Design the reinforced mount",
        "the first edit is not lost"
    );
    assert_eq!(title(2), "Order the big wheels");
    assert_eq!(state_of(&lab, "issue-update:2:i1"), OpState::Done);
    assert_eq!(state_of(&lab, "issue-update:2:i2"), OpState::Done);
}

#[test]
fn a_superseded_partly_posted_update_continues_where_it_stopped_when_the_text_is_the_same() {
    let lab = Lab::new(LabOptions {
        discord: Some(cycle_store::PublishMode::OnApproval),
        ..LabOptions::default()
    });
    let ctx = lab.env.context("NOMAD").unwrap();
    ctx.repo
        .write_template(
            "NOMAD",
            &cycle_store::Template {
                name: "long-discord".into(),
                body: "# {title}\n\n{summary}\n".into(),
                sections: Vec::new(),
            },
        )
        .unwrap();
    let mut cycle = ctx.cycle.clone();
    cycle.targets.discord.as_mut().unwrap().template = Some("long-discord".into());
    ctx.repo.save_cycle(&cycle).unwrap();

    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &DISCORD, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let before = lab.discord.messages().len();

    let mut updated = initial.clone();
    updated.summary = "Long update sentence. ".repeat(90);
    publish_update_in_lab(&lab, &updated, "# Report\n");
    // Chunk 1 goes out, chunk 2 is refused for good: the update fails after posting part of it.
    lab.discord
        .inject(Fault::Reply(Reply::json(200, &json!({"id": "chunk-1"}))), 1);
    lab.discord.inject(Fault::Reply(Reply::empty(400)), 1);
    lab.tick();
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Failed);

    // The failed update is carried into the next one; the text is the same, so it resumes.
    let outcome = publish_update_in_lab(&lab, &updated, "# Report\n");
    assert!(outcome
        .plan
        .notes
        .iter()
        .any(|n| n.contains("partly posted to Discord")));
    lab.run_until_settled(5);
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Cancelled);
    assert_eq!(state_of(&lab, "discord-update:2"), OpState::Done);
    let done: Value =
        serde_json::from_str(lab.op("discord-update:2").result.as_deref().unwrap()).unwrap();
    let total = done["messages"].as_u64().unwrap() as usize;
    assert!(total >= 2);
    assert_eq!(
        lab.discord.messages().len() - before,
        total - 1,
        "chunk 1 (injected, not recorded) was posted once, the rest by the second update"
    );
}

#[test]
fn discord_update_large_meeting_shows_newly_added_task_and_issue_link() {
    let lab = Lab::new(LabOptions::default());
    let mut items = Vec::new();
    for idx in 1..=13 {
        let who = if idx % 2 == 1 { "alex" } else { "sam" };
        items.push(task(
            &format!("t{idx:02}"),
            &format!(
                "Long engineering task number {idx:02} with detailed verification requirements and acceptance criteria for the rover subsystem"
            ),
            Some(who),
            Some("2026-11-25"),
        ));
    }
    let mut initial = lab_draft(items, vec![]);
    initial.summary = "Detailed engineering review covering thirteen workstreams across mechanical, electrical, and firmware subsystems for the rover.".into();
    let ctx = lab.env.context("NOMAD").unwrap();
    // Prove the 13-task summary exceeds Discord's 2000 UTF-16 unit limit before truncation.
    let rendered_full = cycle_store::render(
        &initial,
        &ctx.cycle.participants,
        cycle_store::SHORT_TEMPLATE_TEXT,
        &cycle_store::RenderOptions {
            title: discord::meeting_title(&initial),
            variant: cycle_store::Variant::Chat,
            report_link:
                "https://github.com/owner/rover/blob/main/meetings/NOMAD/2026-11-13/report.md"
                    .into(),
            discord_mentions: true,
            ..cycle_store::RenderOptions::default()
        },
    )
    .unwrap();
    assert!(
        discord::content_units(&rendered_full) > discord::MAX_CONTENT_UNITS,
        "fixture must exceed 2000 UTF-16 units (was {})",
        discord::content_units(&rendered_full)
    );

    lab.publish(&initial, Trigger::Explicit, &BOTH, &BTreeMap::new())
        .unwrap();
    lab.run_until_settled(5);
    assert_eq!(lab.github.issues("owner/rover").len(), 13);
    let before = lab.discord.messages().len();

    // Append 1 new task at the end of draft.items (where fit_in_one_message used to cut it).
    let mut updated = initial.clone();
    updated.items.push(task(
        "t14",
        "Inspect rover solar array wiring",
        Some("alex"),
        Some("2026-11-30"),
    ));
    publish_update_in_lab(&lab, &updated, "# Updated report\n");
    lab.run_until_settled(5);

    assert_eq!(state_of(&lab, "issue:t14"), OpState::Done);
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Done);
    let issue_result: Value =
        serde_json::from_str(lab.op("issue:t14").result.as_deref().unwrap()).unwrap();
    let issue_num = issue_result["number"].as_u64().unwrap();
    let issue_url = issue_result["url"].as_str().unwrap();
    let sent = lab.discord.messages();
    assert!(sent.len() > before);
    let posted_body: String = sent[before..]
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(posted_body.contains("**Added tasks**"), "{posted_body}");
    assert!(
        posted_body.contains("Inspect rover solar array wiring"),
        "new task text must appear in Discord update: {posted_body}"
    );
    assert!(
        posted_body.contains("<@111111111111111111>"),
        "assignee mention must be preserved: {posted_body}"
    );
    assert!(
        posted_body.contains("due 2026-11-30"),
        "due date must appear: {posted_body}"
    );
    assert!(
        posted_body.contains(&format!("[#{issue_num}]({issue_url})")),
        "inline issue link must appear: {posted_body}"
    );
    assert!(
        !posted_body.contains("Long engineering task number 01"),
        "unchanged tasks must not bloat the changelog: {posted_body}"
    );
    for msg in &sent[before..] {
        assert!(discord::content_units(&msg.content) <= discord::MAX_CONTENT_UNITS);
        assert_eq!(msg.allowed_mentions, Some(json!({"parse": []})));
    }
}

#[test]
fn discord_update_reports_edited_and_removed_tasks_with_open_issue_note() {
    let lab = Lab::new(LabOptions::default());
    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let before = lab.discord.messages().len();

    let mut updated = initial.clone();
    updated.items[0].text = "Design the reinforced mount".into();
    updated.items[0].due = Some("2026-11-28".into());
    updated.items.retain(|i| i.id != "i2");
    publish_update_in_lab(&lab, &updated, "# Updated report\n");
    lab.run_until_settled(5);

    let sent = lab.discord.messages();
    assert_eq!(sent.len(), before + 1);
    let body = &sent[before].content;
    assert!(body.contains("**Updated tasks**"), "{body}");
    assert!(body.contains("Design the reinforced mount"), "{body}");
    assert!(body.contains("<@111111111111111111>"), "{body}");
    assert!(body.contains("[#1]("), "{body}");
    assert!(body.contains("**Removed tasks**"), "{body}");
    assert!(body.contains("Order the wheels"), "{body}");
    assert!(body.contains("[#2]("), "{body}");
    assert!(body.contains("stays open on GitHub"), "{body}");
    assert_eq!(sent[before].allowed_mentions, Some(json!({"parse": []})));
}

#[test]
fn discord_update_superseded_queued_group_includes_both_changes() {
    let lab = Lab::new(LabOptions::default());
    let initial = draft();
    lab.publish(&initial, Trigger::Explicit, &BOTH, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let before = lab.discord.messages().len();

    // Group 1 queued (not dispatched yet): edits i1.
    let mut first = initial.clone();
    first.items[0].text = "Design the reinforced mount".into();
    publish_update_in_lab(&lab, &first, "# Report\n");

    // Group 2 supersedes group 1: adds i9.
    let mut second = first.clone();
    second.items.push(task(
        "i9",
        "Calibrate wheel encoders",
        Some("sam"),
        Some("2026-12-01"),
    ));
    let outcome = publish_update_in_lab(&lab, &second, "# Report\n");
    assert_eq!(outcome.plan.seq, 2);
    assert_eq!(state_of(&lab, "discord-update:1"), OpState::Cancelled);

    lab.run_until_settled(5);
    assert_eq!(state_of(&lab, "discord-update:2"), OpState::Done);

    let sent = lab.discord.messages();
    assert_eq!(sent.len(), before + 1);
    let body = &sent[before].content;
    assert!(
        body.contains("Design the reinforced mount"),
        "group 1 edit must not be lost when superseded: {body}"
    );
    assert!(
        body.contains("Calibrate wheel encoders"),
        "group 2 added task must appear: {body}"
    );
    assert!(body.contains("**Added tasks**"), "{body}");
    assert!(body.contains("**Updated tasks**"), "{body}");
    assert_eq!(sent[before].allowed_mentions, Some(json!({"parse": []})));
}

#[test]
fn discord_update_without_baseline_snapshot_falls_back_to_current_summary() {
    let body = fallback_update_body(cycle_store::Language::En, &DISCORD, false);
    assert!(body.starts_with("**Update to the meeting from"), "{body}");
    assert!(body.contains("Fallback mount text"), "{body}");
    // An unchanged task shows only in the full summary, not in a changelog.
    assert!(body.contains("Order the wheels"), "{body}");
    assert!(!body.contains("**Updated tasks**"), "{body}");
}

#[test]
fn discord_update_fallback_link_text_is_polish_for_a_polish_meeting() {
    let body = fallback_update_body(cycle_store::Language::Pl, &BOTH, true);
    assert!(body.contains("[Zaktualizowany raport]("), "{body}");
    assert!(!body.contains("[Updated report]("), "{body}");
}

fn fallback_update_body(
    language: cycle_store::Language,
    targets: &[PublishTarget],
    template_without_link: bool,
) -> String {
    let lab = Lab::new(LabOptions {
        discord: Some(cycle_store::PublishMode::OnApproval),
        ..LabOptions::default()
    });
    if template_without_link {
        // A template that never prints the report link: the update adds it itself.
        let ctx = lab.env.context("NOMAD").unwrap();
        ctx.repo
            .write_template(
                "NOMAD",
                &cycle_store::Template {
                    name: "no-link".into(),
                    body: "{summary}\n".into(),
                    sections: Vec::new(),
                },
            )
            .unwrap();
        let mut cycle = ctx.cycle.clone();
        cycle.targets.discord.as_mut().unwrap().template = Some("no-link".into());
        ctx.repo.save_cycle(&cycle).unwrap();
    }
    let mut initial = draft();
    initial.language = language;
    lab.publish(&initial, Trigger::Explicit, targets, &anchors())
        .unwrap();
    lab.run_until_settled(5);
    let before = lab.discord.messages().len();

    let mut updated = initial.clone();
    updated.items[0].text = "Fallback mount text".into();
    publish_update_in_lab(&lab, &updated, "# Report\n");

    // Enqueue a pre-fix style discord-update payload with baseline_snapshot = None using the
    // snapshot written by publish_update_in_lab, and cancel the newly queued discord-update:1.
    let snap_rel = {
        let op = lab.op("discord-update:1");
        let p: crate::update::DiscordUpdatePayload = serde_json::from_str(&op.payload).unwrap();
        let store = lab.store.lock().unwrap();
        store.cancel_op(op.id, 1).unwrap();
        p.snapshot
    };
    {
        let legacy_payload = json!({
            "cycle": "NOMAD",
            "meeting_date": initial.date,
            "seq": 99,
            "snapshot": snap_rel,
            "title": format!("Update to the meeting from {}", initial.date),
            "template": template_without_link.then_some("no-link"),
        })
        .to_string();
        let store = lab.store.lock().unwrap();
        store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: MEETING.into(),
                    target: store::OutboxTarget::Discord,
                    kind: store::OutboxKind::EditDiscord,
                    op_key: "discord-update:99".into(),
                    payload: legacy_payload,
                    after_op_key: None,
                },
                2,
            )
            .unwrap();
    }

    lab.run_until_settled(5);
    assert_eq!(state_of(&lab, "discord-update:99"), OpState::Done);
    let sent = lab.discord.messages();
    assert_eq!(sent.len(), before + 1);
    assert_eq!(sent[before].allowed_mentions, Some(json!({"parse": []})));
    sent[before].content.clone()
}
