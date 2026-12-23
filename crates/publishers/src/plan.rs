//! The publish plan of one meeting: which operations the outbox gets, built from the draft,
//! the cycle's rules and what is already queued. Pure: no network, no files, no clock.
//!
//! Order of the operations, with `after` chaining so a link in a later one is valid:
//!
//! ```text
//! commit            the folder, report and transcript in the repository, topics.yaml
//!   |-- issue:<item>   one per task item, in the order of the draft
//!   |-- status:<id>    one per approved status change of an issue
//!   `-- discord        after the commit, and held by the store while issues are pending
//! ```
//!
//! Rules (see `rules.rs`): `auto` plans what a completed draft may publish on its own and
//! never a status change; an explicit publication plans the requested targets that are not
//! `off`. The public-repository check is part of the plan: a repository that is, or may be,
//! public and was not confirmed makes the plan [blocked](Block::PublicRepoUnconfirmed).
//!
//! The payloads hold ids, text of the meeting and the name of the frozen snapshot, never a
//! secret; the dispatcher adds the addresses (which depend on the folder the commit ends up
//! in) when it runs.

use std::collections::BTreeMap;

use cycle_store::topics::TopicsMerge;
use cycle_store::{
    Cycle, Decision, DiscordMode, Draft, ItemType, ProposedStatus, PublishMode, Topic, TopicStatus,
};
use serde::{Deserialize, Serialize};
use store::{ExternalRef, NewOp, OpState, OutboxKind, OutboxOp, OutboxTarget, RefTarget};

use crate::gate::{self, RepoVisibility};
use crate::github::RepoRef;
use crate::rules::{GlobalPublishRules, PublishTarget, TargetRules, Trigger};

/// `op_key` of the commit.
pub const COMMIT_KEY: &str = "commit";
/// Prefix of the `op_key` of a commit that only changes topics of `topics.yaml`: the approved
/// topic changes of a meeting that was committed without them.
pub const TOPICS_KEY_PREFIX: &str = "topics:";
/// `op_key` of the Discord post.
pub const DISCORD_KEY: &str = "discord";
/// `ref_key` of the Discord post in `external_refs`.
pub const DISCORD_POST_REF_KEY: &str = "post";

pub fn issue_key(item_id: &str) -> String {
    format!("issue:{item_id}")
}

pub fn status_key(proposal_id: &str) -> String {
    format!("status:{proposal_id}")
}

/// `op_key` of exporting one task to Notion.
pub fn notion_key(item_id: &str) -> String {
    format!("notion:{item_id}")
}

/// `ref_key` of one task in `external_refs` for Notion.
pub fn notion_ref_key(item_id: &str) -> String {
    format!("task:{item_id}")
}

// ----- payloads -----------------------------------------------------------------------------

/// A topic the meeting adds to `topics.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicAdd {
    pub id: String,
    pub text: String,
}

/// An approved change of a topic's status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicSet {
    pub id: String,
    /// True reopens, false closes.
    pub open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitPayload {
    pub cycle: String,
    /// `YYYY-MM-DD`, the day of the meeting.
    pub date: String,
    /// The frozen snapshot, relative to the snapshot root.
    pub snapshot: String,
    /// Files of the meeting folder, relative to the snapshot.
    pub files: Vec<String>,
    #[serde(default)]
    pub topics_add: Vec<TopicAdd>,
    #[serde(default)]
    pub topics_set: Vec<TopicSet>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuePayload {
    pub cycle: String,
    pub date: String,
    pub item_id: String,
    pub title: String,
    /// Primary GitHub login of the assignee (backward compatible).
    pub assignee: Option<String>,
    /// All mapped GitHub logins when multiple assignees or "everyone" are set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    pub due: Option<String>,
    pub time_ms: Option<u64>,
    /// Only a quote that was found in the transcript.
    pub quote: Option<String>,
    pub anchor: Option<String>,
    /// Description of the task. It goes to the GitHub issue only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPayload {
    pub cycle: String,
    pub date: String,
    pub proposal_id: String,
    pub number: u64,
    /// True reopens, false closes.
    pub open: bool,
    /// The user's comment, else the reason.
    pub reason: String,
    pub quote: Option<String>,
    pub time_ms: Option<u64>,
    pub anchor: Option<String>,
}

/// Bot settings stored in [`DiscordPayload`] when the cycle posts through a bot. Never holds
/// a secret: `token` is a `cred:` reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordBotPayload {
    /// The `cred:` reference of the bot token, never the token.
    pub token: String,
    pub guild: String,
    pub channel: String,
    pub thread: bool,
    pub edit_on_correction: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordPayload {
    pub cycle: String,
    pub date: String,
    pub snapshot: String,
    /// The `cred:` reference of the webhook (empty in bot mode), not the webhook.
    #[serde(default)]
    pub reference: String,
    /// Present when posting through a Discord bot instead of a webhook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<DiscordBotPayload>,
    pub template: Option<String>,
    /// Screenshots of the snapshot (`img/...`).
    pub files: Vec<String>,
}

/// Frozen task fields exported to Notion. Never holds a secret: `token_ref` is a `cred:`
/// reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotionPayload {
    pub cycle: String,
    pub cycle_name: String,
    pub date: String,
    pub item_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignee_names: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub assign_everyone: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_ms: Option<u64>,
    /// Only a quote that was found in the transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    /// The `cred:` reference of the Notion integration token, never the token.
    pub token_ref: String,
    pub database: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_source: Option<String>,
}

// ----- input and output ---------------------------------------------------------------------

/// The GitHub repository a cycle repository publishes to, and the API it is reached through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubIdentity {
    pub repo: RepoRef,
    pub api: String,
}

/// What is known about the repository the commit goes to.
#[derive(Debug, Clone)]
pub struct RepoFacts {
    /// Where issues go; `None` for a repository that is not linked to GitHub.
    pub github: Option<GithubIdentity>,
    /// A commit is pushed to a remote (false: it stays in this clone).
    pub has_remote: bool,
    pub visibility: RepoVisibility,
    /// The user confirmed publishing to this repository.
    pub confirmed: bool,
}

/// The frozen files of the meeting.
#[derive(Debug, Clone, Default)]
pub struct SnapshotRef {
    /// Relative to the snapshot root.
    pub dir: String,
    /// Relative to `dir`: `meeting.json`, `report.md`, `transcript.md`, `img/...`.
    pub files: Vec<String>,
}

pub struct PlanInput<'a> {
    pub meeting_id: &'a str,
    pub draft: &'a Draft,
    pub cycle: &'a Cycle,
    /// The topics of the cycle as they are in this clone.
    pub local_topics: &'a [Topic],
    pub repo: &'a RepoFacts,
    /// The global rules of the preferences, which a target without its own rule follows.
    pub global_rules: GlobalPublishRules,
    /// A webhook is stored under the cycle's Discord reference.
    pub discord_webhook_set: bool,
    /// A bot token is stored under the cycle's Discord bot reference.
    pub discord_bot_token_set: bool,
    /// A Notion integration token is stored under the cycle's Notion reference.
    pub notion_token_set: bool,
    /// External references already stored for this meeting (existing Notion pages, Discord post).
    pub existing_refs: &'a [ExternalRef],
    /// Anchor in the published transcript, by item id and by proposal id.
    pub anchors: &'a BTreeMap<String, String>,
    pub snapshot: &'a SnapshotRef,
    /// What the outbox already holds for the meeting.
    pub existing: &'a [OutboxOp],
    pub trigger: Trigger,
    /// The targets the user asked for (an explicit publication).
    pub targets: &'a [PublishTarget],
    /// Whether all speakers of the meeting are confirmed (manually or at >= threshold).
    pub speakers_confirmed: bool,
    /// Ids of the task items of this meeting that the user already ticked as done in the
    /// application before publishing: no GitHub issue is created for them.
    pub locally_done: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedIssue {
    pub item_id: String,
    pub title: String,
    pub assignee: Option<String>,
    pub due: Option<String>,
    /// The issue includes the description of the task.
    pub has_details: bool,
}

/// One task that exporting to Notion creates a page for, or updates when it is already there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedNotionPage {
    pub item_id: String,
    pub title: String,
    /// The page of an earlier export, when there is one.
    pub existing_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedStatus {
    pub proposal_id: String,
    pub target: String,
    pub open: bool,
}

/// A topic as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicView {
    pub text: String,
    /// `open` or `closed`.
    pub status: &'static str,
    pub opened_in: String,
    pub closed_in: Option<String>,
}

impl From<&Topic> for TopicView {
    fn from(t: &Topic) -> Self {
        Self {
            text: t.text.clone(),
            status: match t.status {
                TopicStatus::Open => "open",
                TopicStatus::Closed => "closed",
            },
            opened_in: t.opened_in.clone(),
            closed_in: t.closed_in.clone(),
        }
    }
}

/// One topic that publishing changes in `topics.yaml`. `before` is what the remote has
/// (`None` for a topic that is added), `after` what the commit writes (`None` for one that
/// is removed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicDelta {
    pub id: String,
    /// `added`, `changed` or `removed`.
    pub change: &'static str,
    pub before: Option<TopicView>,
    pub after: Option<TopicView>,
    /// Somebody changed this topic on the remote since this clone last pulled, and the last
    /// write wins: `after` replaces `before`, which is what the remote has now.
    pub overrides_remote: bool,
}

/// `topics.yaml` before and after the commit, per topic, as far as it can be known without
/// the network: the clone against the remote branch as last fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicsPlan {
    /// Compared with the remote branch as last fetched. False: there is none here, the
    /// comparison is with this clone's own branch and the remote may differ.
    pub against_remote: bool,
    pub changes: Vec<TopicDelta>,
    /// Topics the commit leaves as they are.
    pub unchanged: usize,
}

impl TopicsPlan {
    /// The deltas of a merge, ordered added, changed, removed.
    pub fn of(merge: &TopicsMerge, against_remote: bool) -> Self {
        let overrides = |id: &str| merge.conflicts.iter().any(|c| c.id == id);
        let mut changes = Vec::new();
        for t in &merge.diff.added {
            changes.push(TopicDelta {
                id: t.id.clone(),
                change: "added",
                before: None,
                after: Some(t.into()),
                overrides_remote: overrides(&t.id),
            });
        }
        for c in &merge.diff.changed {
            changes.push(TopicDelta {
                id: c.id.clone(),
                change: "changed",
                before: Some((&c.before).into()),
                after: Some((&c.after).into()),
                overrides_remote: overrides(&c.id),
            });
        }
        for t in &merge.diff.removed {
            changes.push(TopicDelta {
                id: t.id.clone(),
                change: "removed",
                before: Some(t.into()),
                after: None,
                overrides_remote: overrides(&t.id),
            });
        }
        let unchanged = merge
            .topics
            .len()
            .saturating_sub(merge.diff.added.len() + merge.diff.changed.len());
        Self {
            against_remote,
            changes,
            unchanged,
        }
    }
}

/// What publishing would do, for the screen that asks before it does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanSummary {
    /// The report and transcript are committed.
    pub commit: bool,
    /// The commit is pushed to a remote.
    pub pushes: bool,
    pub files: Vec<String>,
    pub issues: Vec<PlannedIssue>,
    pub statuses: Vec<PlannedStatus>,
    pub topics_added: Vec<String>,
    pub topics_set: Vec<TopicSet>,
    /// `topics.yaml` before and after, per topic. `None` when the commit leaves the file alone
    /// or the comparison is not possible (the plan then says so in its notes and the screen
    /// falls back to `topics_added` and `topics_set`).
    pub topics: Option<TopicsPlan>,
    pub discord: bool,
    /// How the message is sent (`webhook` or `bot`); `None` when Discord is not part of the plan.
    pub discord_mode: Option<&'static str>,
    /// Bot mode: the rest of the message goes into a thread under the summary.
    pub discord_thread: bool,
    /// The tasks exported to Notion, one page each.
    pub notion: Vec<PlannedNotionPage>,
    /// Status changes that were not approved: they are not written back.
    pub proposals_pending: usize,
    /// Ids of the approved status changes this plan writes back that are not in the outbox yet
    /// (all of them before the first publication).
    pub status_unsent: Vec<String>,
}

/// Why a plan cannot be carried out as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Block {
    /// The repository is public or its visibility is unknown, and not confirmed.
    PublicRepoUnconfirmed { visibility: String },
    /// A Discord bot post or edit was asked for and no bot token is stored for the reference.
    DiscordBotTokenMissing,
    /// A Notion export was asked for and no integration token is stored for the reference.
    NotionTokenMissing,
    /// Nothing is left to publish.
    NothingToPublish,
    /// A correction needs the meeting in the repository, and it is not there (its commit has
    /// not been queued, or it was cancelled).
    MeetingNotInRepository,
    /// Automatic publishing is waiting because some speakers of the meeting are not confirmed.
    SpeakersUnconfirmed,
}

impl Block {
    pub fn code(&self) -> &'static str {
        match self {
            Self::PublicRepoUnconfirmed { .. } => gate::PUBLIC_REPO_CODE,
            Self::DiscordBotTokenMissing => "discord_bot_token_missing",
            Self::NotionTokenMissing => "notion_token_missing",
            Self::NothingToPublish => "nothing_to_publish",
            Self::MeetingNotInRepository => "not_in_repository",
            Self::SpeakersUnconfirmed => "speakers_unconfirmed",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::PublicRepoUnconfirmed { visibility } => format!(
                "the repository is {visibility}, so what is published is visible to everybody: confirm publishing to it first"
            ),
            Self::DiscordBotTokenMissing => {
                "no Discord bot token is stored for this project: add it in the publishing settings"
                    .into()
            }
            Self::NotionTokenMissing => {
                "no Notion token is stored for this project: add it in the publishing settings"
                    .into()
            }
            Self::NothingToPublish => {
                "there is nothing to publish with the rules of this project".into()
            }
            Self::MeetingNotInRepository => {
                "the meeting is not in the repository: publish it to GitHub first, then its corrections can follow"
                    .into()
            }
            Self::SpeakersUnconfirmed => {
                "some speakers are not confirmed: confirm speakers before automatic publishing can proceed"
                    .into()
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct PublishPlan {
    pub rules: TargetRules,
    pub ops: Vec<NewOp>,
    pub summary: PlanSummary,
    pub blocks: Vec<Block>,
    /// Things worth telling the user that do not stop anything.
    pub notes: Vec<String>,
}

impl PublishPlan {
    pub fn is_blocked(&self) -> bool {
        !self.blocks.is_empty()
    }

    /// The commit operation's payload: what the commit does to the topics. `None` when the
    /// plan has no commit.
    pub fn commit_payload(&self) -> Option<CommitPayload> {
        self.ops
            .iter()
            .find(|o| o.op_key == COMMIT_KEY)
            .and_then(|o| serde_json::from_str(&o.payload).ok())
    }
}

// ----- building -----------------------------------------------------------------------------

/// The spoken assignee outside the project people, trimmed; `None` when it is blank.
pub(crate) fn outside_assignee(item: &cycle_store::Item) -> Option<String> {
    item.assignee_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

/// The payload of the GitHub issue of one task. Shared by publishing and by meeting updates, so
/// assignee rules and titles cannot drift apart. `verb` ("created" or "updated") only words the
/// note about an assignee outside the project people.
pub(crate) fn issue_payload(
    cycle: &Cycle,
    draft: &Draft,
    item: &cycle_store::Item,
    anchor: Option<String>,
    verb: &str,
    notes: &mut Vec<String>,
) -> IssuePayload {
    let mut github_logins: Vec<String> = Vec::new();
    if item.assign_everyone {
        for p in &cycle.participants {
            if let Some(gh) = p.github.as_ref() {
                if !github_logins.contains(gh) {
                    github_logins.push(gh.clone());
                }
            }
        }
    } else {
        for id in item.effective_assignees() {
            if let Some(gh) = cycle.participant(id).and_then(|p| p.github.as_ref()) {
                if !github_logins.contains(gh) {
                    github_logins.push(gh.clone());
                }
            }
        }
    }
    let assignee = github_logins.first().cloned();
    let assignees = if github_logins.len() > 1 {
        github_logins
    } else {
        Vec::new()
    };
    let outside = if item.assign_everyone {
        None
    } else {
        outside_assignee(item)
    };
    if let Some(name) = outside.as_deref() {
        if assignee.is_none() {
            notes.push(format!(
                "task {} is assigned to \"{name}\" (not in project people): the GitHub issue will be {verb} unassigned",
                item.id
            ));
        }
    }
    // GitHub can only assign real accounts, so a person outside the project people
    // is named in the issue title (mentions are defused when the issue is written).
    let title = match outside.as_deref() {
        Some(name) => format!("{} (@{name})", item.text),
        None => item.text.clone(),
    };
    let source = item.source.as_ref();
    IssuePayload {
        cycle: cycle.id.clone(),
        date: draft.date.clone(),
        item_id: item.id.clone(),
        title,
        assignee,
        assignees,
        due: item.due.clone(),
        time_ms: source.map(|s| s.t_start_ms),
        quote: source.filter(|s| s.verified).map(|s| s.quote.clone()),
        anchor,
        details: item.details.clone(),
    }
}

/// The note shown before descriptions from the meeting go to a repository everybody may see.
pub(crate) fn description_note(count: usize, visibility: RepoVisibility) -> Option<String> {
    let subject = match count {
        0 => return None,
        1 => "1 issue includes".to_string(),
        n => format!("{n} issues include"),
    };
    visibility
        .needs_confirmation()
        .then(|| format!("{subject} a description from the meeting"))
}

/// The payload of the Notion page of one task. Shared by publishing, the re-export and meeting
/// updates.
pub(crate) fn notion_payload(
    cycle: &Cycle,
    draft: &Draft,
    item: &cycle_store::Item,
    target: &cycle_store::NotionTarget,
    anchor: Option<String>,
) -> NotionPayload {
    let (assignee_id, assignee_name, assignee_names) = if item.assign_everyone {
        (
            None,
            Some("Everyone".to_string()),
            vec!["Everyone".to_string()],
        )
    } else {
        let ids = item.effective_assignees();
        let outside = outside_assignee(item);
        if ids.is_empty() {
            let names: Vec<String> = outside.into_iter().collect();
            let combined = (!names.is_empty()).then(|| names.join(", "));
            (None, combined, names)
        } else {
            let resolved: Vec<(&str, String)> = ids
                .iter()
                .filter_map(|id| {
                    cycle
                        .participant(id)
                        .map(|p| (p.id.as_str(), p.name.clone()))
                })
                .collect();
            let primary_id = resolved.first().map(|(id, _)| (*id).to_string());
            let mut names: Vec<String> = resolved.into_iter().map(|(_, name)| name).collect();
            // A person outside the project people stays next to the participants.
            if let Some(name) = outside {
                if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                    names.push(name);
                }
            }
            let combined_name = (!names.is_empty()).then(|| names.join(", "));
            (primary_id, combined_name, names)
        }
    };
    let source = item.source.as_ref();
    NotionPayload {
        cycle: cycle.id.clone(),
        cycle_name: cycle.name.clone(),
        date: draft.date.clone(),
        item_id: item.id.clone(),
        title: item.text.clone(),
        assignee_id,
        assignee_name,
        assignee_names,
        assign_everyone: item.assign_everyone,
        due: item.due.clone(),
        time_ms: source.map(|s| s.t_start_ms),
        quote: source.filter(|s| s.verified).map(|s| s.quote.clone()),
        anchor,
        token_ref: target.token.clone(),
        database: target.database.clone(),
        data_source: target.data_source.clone(),
    }
}

fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// `#12` -> 12.
fn issue_number(target: &str) -> Option<u64> {
    target
        .strip_prefix('#')?
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
}

fn is_live(op: &OutboxOp) -> bool {
    op.state != OpState::Cancelled
}

/// A finished commit that stayed on this computer (`pushed: false`): it sent nothing anywhere.
pub fn is_unpushed_local_commit(op: &OutboxOp) -> bool {
    op.state == OpState::Done
        && matches!(
            op.kind,
            OutboxKind::CommitMeeting | OutboxKind::CommitCorrection
        )
        && op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok())
            .and_then(|v| v.get("pushed").and_then(serde_json::Value::as_bool))
            == Some(false)
}

pub fn build(input: &PlanInput<'_>) -> PublishPlan {
    let github_configured = input.repo.has_remote || input.repo.github.is_some();
    let rules = TargetRules::for_repo(
        input.cycle,
        &input.global_rules,
        github_configured,
        input.discord_webhook_set,
    );
    let mut plan = PublishPlan {
        rules,
        ops: Vec::new(),
        summary: PlanSummary::default(),
        blocks: Vec::new(),
        notes: Vec::new(),
    };
    let explicit = input.trigger == Trigger::Explicit;
    let wants = |t: PublishTarget| match input.trigger {
        Trigger::Auto => rules.allows(t, Trigger::Auto),
        Trigger::Explicit => input.targets.contains(&t) && rules.allows(t, Trigger::Explicit),
    };
    if explicit {
        for t in input.targets {
            if !rules.allows(*t, Trigger::Explicit) {
                plan.notes.push(match rules.mode(*t) {
                    None => format!("this project has no {} target", t.as_str()),
                    Some(_) if !rules.is_configured(*t) => match t {
                        PublishTarget::Github => "connect a GitHub repository first".into(),
                        PublishTarget::Discord => {
                            "configure a Discord webhook or bot channel first".into()
                        }
                        PublishTarget::Notion => "configure a Notion database first".into(),
                    },
                    Some(_) => {
                        format!("{} is off in project settings and was left out", t.as_str())
                    }
                });
            }
        }
    }
    let draft = input.draft;
    let date = draft.date.clone();
    let cycle_id = input.cycle.id.clone();
    let live_commit = input.existing.iter().any(|o| {
        o.op_key == COMMIT_KEY
                && is_live(o)
                // A commit that only stayed local is queued again once a remote exists.
                && !(input.repo.has_remote && is_unpushed_local_commit(o))
    });
    let anchor = |id: &str| input.anchors.get(id).cloned();

    plan.summary.proposals_pending = draft
        .status_proposals
        .iter()
        .filter(|p| p.decision == Decision::Proposed)
        .count();

    // ----- the commit, the issues and the status changes (target `github`)
    let github = wants(PublishTarget::Github);
    if github {
        // Topics the meeting adds, and the approved changes of topics.
        let mut topics_add = Vec::new();
        for item in draft
            .items
            .iter()
            .filter(|i| i.item_type == ItemType::Topic && i.relates_to.is_none())
        {
            let known = input
                .local_topics
                .iter()
                .any(|t| normalized(&t.text) == normalized(&item.text));
            if !known {
                topics_add.push(TopicAdd {
                    id: format!("{}-{}", input.meeting_id, item.id),
                    text: item.text.clone(),
                });
            }
        }
        let mut topics_set = Vec::new();
        if explicit {
            for p in draft
                .status_proposals
                .iter()
                .filter(|p| p.decision == Decision::Approved && issue_number(&p.target).is_none())
            {
                if input.local_topics.iter().any(|t| t.id == p.target) {
                    topics_set.push(TopicSet {
                        id: p.target.clone(),
                        open: p.status == ProposedStatus::Open,
                    });
                } else {
                    plan.notes.push(format!(
                        "the topic {} of {} is not in topics.yaml here: not changed",
                        p.target, p.id
                    ));
                }
            }
        }
        plan.summary.commit = true;
        plan.summary.pushes = input.repo.has_remote;
        plan.summary.files = input.snapshot.files.clone();
        plan.summary.topics_added = topics_add.iter().map(|t| t.text.clone()).collect();
        plan.summary.topics_set = topics_set.clone();
        let sent: Vec<String> = input
            .existing
            .iter()
            .filter(|o| {
                is_live(o)
                    && ((live_commit && o.op_key == COMMIT_KEY)
                        || o.op_key.starts_with(TOPICS_KEY_PREFIX))
            })
            .filter_map(|o| serde_json::from_str::<CommitPayload>(&o.payload).ok())
            .flat_map(|p| p.topics_set.into_iter().map(|t| t.id))
            .collect();
        let unsent: Vec<TopicSet> = topics_set
            .iter()
            .filter(|t| !sent.contains(&t.id))
            .cloned()
            .collect();
        plan.summary.status_unsent.extend(
            draft
                .status_proposals
                .iter()
                .filter(|p| unsent.iter().any(|t| t.id == p.target))
                .filter(|p| p.decision == Decision::Approved)
                .map(|p| p.id.clone()),
        );
        plan.ops.push(NewOp {
            meeting_id: input.meeting_id.to_string(),
            target: OutboxTarget::Github,
            kind: OutboxKind::CommitMeeting,
            op_key: COMMIT_KEY.to_string(),
            payload: to_json(&CommitPayload {
                cycle: cycle_id.clone(),
                date: date.clone(),
                snapshot: input.snapshot.dir.clone(),
                files: input.snapshot.files.clone(),
                topics_add,
                topics_set,
            }),
            after_op_key: None,
        });
        // A commit that is there already does not run again: what it does not carry goes in
        // a commit of its own, which touches `topics.yaml` only.
        if live_commit && !unsent.is_empty() {
            let ids: Vec<&str> = unsent.iter().map(|t| t.id.as_str()).collect();
            plan.ops.push(NewOp {
                meeting_id: input.meeting_id.to_string(),
                target: OutboxTarget::Github,
                kind: OutboxKind::CommitMeeting,
                op_key: format!("{TOPICS_KEY_PREFIX}{}", ids.join(",")),
                payload: to_json(&CommitPayload {
                    cycle: cycle_id.clone(),
                    date: date.clone(),
                    snapshot: input.snapshot.dir.clone(),
                    files: Vec::new(),
                    topics_add: Vec::new(),
                    topics_set: unsent,
                }),
                after_op_key: Some(COMMIT_KEY.to_string()),
            });
        }
    }
    let after_commit = (github || live_commit).then(|| COMMIT_KEY.to_string());

    if github && rules.issues {
        if input.repo.github.is_none() {
            plan.notes.push(
                "this repository is not linked to GitHub: no issues are created and no issue is changed"
                    .into(),
            );
        } else {
            let skipped = draft
                .items
                .iter()
                .filter(|i| i.item_type == ItemType::Task && input.locally_done.contains(&i.id))
                .count();
            if skipped > 0 {
                plan.notes.push(format!(
                    "{skipped} done {} will not get a GitHub issue (marked done in the app before publishing)",
                    if skipped == 1 { "task" } else { "tasks" }
                ));
            }
            for item in draft.items.iter().filter(|i| i.item_type == ItemType::Task) {
                if input.locally_done.contains(&item.id) {
                    continue;
                }
                let payload = issue_payload(
                    input.cycle,
                    draft,
                    item,
                    anchor(&item.id),
                    "created",
                    &mut plan.notes,
                );
                let title = payload.title.clone();
                let assignee = payload.assignee.clone();
                let has_details = payload.details.is_some();
                plan.summary.issues.push(PlannedIssue {
                    item_id: item.id.clone(),
                    title,
                    assignee,
                    due: item.due.clone(),
                    has_details,
                });
                plan.ops.push(NewOp {
                    meeting_id: input.meeting_id.to_string(),
                    target: OutboxTarget::Issues,
                    kind: OutboxKind::CreateIssue,
                    op_key: issue_key(&item.id),
                    payload: to_json(&payload),
                    after_op_key: after_commit.clone(),
                });
            }
            let described = plan.summary.issues.iter().filter(|i| i.has_details).count();
            plan.notes
                .extend(description_note(described, input.repo.visibility));
            if explicit {
                for p in draft
                    .status_proposals
                    .iter()
                    .filter(|p| p.decision == Decision::Approved)
                {
                    let Some(number) = issue_number(&p.target) else {
                        continue;
                    };
                    let payload = StatusPayload {
                        cycle: cycle_id.clone(),
                        date: date.clone(),
                        proposal_id: p.id.clone(),
                        number,
                        open: p.status == ProposedStatus::Open,
                        reason: p.comment.clone().unwrap_or_else(|| p.reason.clone()),
                        quote: p
                            .source
                            .as_ref()
                            .filter(|s| s.verified)
                            .map(|s| s.quote.clone()),
                        time_ms: p.source.as_ref().map(|s| s.t_start_ms),
                        anchor: anchor(&p.id),
                    };
                    let key = status_key(&p.id);
                    if !input.existing.iter().any(|o| o.op_key == key && is_live(o)) {
                        plan.summary.status_unsent.push(p.id.clone());
                    }
                    plan.summary.statuses.push(PlannedStatus {
                        proposal_id: p.id.clone(),
                        target: p.target.clone(),
                        open: payload.open,
                    });
                    plan.ops.push(NewOp {
                        meeting_id: input.meeting_id.to_string(),
                        target: OutboxTarget::Issues,
                        kind: OutboxKind::SetIssueState,
                        op_key: status_key(&p.id),
                        payload: to_json(&payload),
                        after_op_key: after_commit.clone(),
                    });
                }
            }
        }
    }

    // ----- the Notion task export
    if wants(PublishTarget::Notion) {
        match input.cycle.targets.notion.as_ref() {
            Some(target) if input.notion_token_set => {
                let mut exported = 0usize;
                for item in draft.items.iter().filter(|i| i.item_type == ItemType::Task) {
                    let ref_key = notion_ref_key(&item.id);
                    let existing_url = input
                        .existing_refs
                        .iter()
                        .find(|r| r.target == RefTarget::Notion && r.ref_key == ref_key)
                        .and_then(|r| r.url.clone());
                    let payload =
                        notion_payload(input.cycle, draft, item, target, anchor(&item.id));
                    plan.summary.notion.push(PlannedNotionPage {
                        item_id: item.id.clone(),
                        title: item.text.clone(),
                        existing_url,
                    });
                    plan.ops.push(NewOp {
                        meeting_id: input.meeting_id.to_string(),
                        target: OutboxTarget::Notion,
                        kind: OutboxKind::ExportNotion,
                        op_key: notion_key(&item.id),
                        payload: to_json(&payload),
                        after_op_key: after_commit.clone(),
                    });
                    exported += 1;
                }
                if exported == 0 {
                    plan.notes
                        .push("there are no tasks in the draft to export to Notion".into());
                }
            }
            Some(_) if explicit => plan.blocks.push(Block::NotionTokenMissing),
            Some(_) => plan
                .notes
                .push("no Notion token is stored: tasks are not exported to Notion".into()),
            None => {}
        }
    }

    // ----- the Discord post
    if wants(PublishTarget::Discord) {
        let mode = input
            .cycle
            .targets
            .discord
            .as_ref()
            .and_then(|t| t.mode().map(|m| (t, m)));
        match mode {
            Some((target, DiscordMode::Webhook(webhook_ref))) if input.discord_webhook_set => {
                if !github && !live_commit && rules.github != PublishMode::Off {
                    plan.notes.push(
                        "the report is not published yet: the link in the message points to report.md"
                            .into(),
                    );
                }
                plan.summary.discord = true;
                plan.summary.discord_mode = Some("webhook");
                plan.summary.discord_thread = false;
                let files = input
                    .snapshot
                    .files
                    .iter()
                    .filter(|f| f.starts_with("img/"))
                    .cloned()
                    .collect();
                plan.ops.push(NewOp {
                    meeting_id: input.meeting_id.to_string(),
                    target: OutboxTarget::Discord,
                    kind: OutboxKind::PostDiscord,
                    op_key: DISCORD_KEY.to_string(),
                    payload: to_json(&DiscordPayload {
                        cycle: cycle_id,
                        date,
                        snapshot: input.snapshot.dir.clone(),
                        reference: webhook_ref.to_string(),
                        bot: None,
                        template: target.template.clone(),
                        files,
                    }),
                    after_op_key: after_commit,
                });
            }
            // A webhook without a stored secret is an unconfigured target: `wants` is false.
            Some((_, DiscordMode::Webhook(_))) => {}
            Some((target, DiscordMode::Bot(bot))) if input.discord_bot_token_set => {
                if !github && !live_commit && rules.github != PublishMode::Off {
                    plan.notes.push(
                        "the report is not published yet: the link in the message points to report.md"
                            .into(),
                    );
                }
                plan.summary.discord = true;
                plan.summary.discord_mode = Some("bot");
                plan.summary.discord_thread = bot.thread;
                let files = input
                    .snapshot
                    .files
                    .iter()
                    .filter(|f| f.starts_with("img/"))
                    .cloned()
                    .collect();
                plan.ops.push(NewOp {
                    meeting_id: input.meeting_id.to_string(),
                    target: OutboxTarget::Discord,
                    kind: OutboxKind::PostDiscord,
                    op_key: DISCORD_KEY.to_string(),
                    payload: to_json(&DiscordPayload {
                        cycle: cycle_id,
                        date,
                        snapshot: input.snapshot.dir.clone(),
                        reference: String::new(),
                        bot: Some(DiscordBotPayload {
                            token: bot.token.clone(),
                            guild: bot.guild.clone(),
                            channel: bot.channel.clone(),
                            thread: bot.thread,
                            edit_on_correction: bot.edit_on_correction,
                        }),
                        template: target.template.clone(),
                        files,
                    }),
                    after_op_key: after_commit,
                });
            }
            Some((_, DiscordMode::Bot(_))) if explicit => {
                plan.blocks.push(Block::DiscordBotTokenMissing);
            }
            Some((_, DiscordMode::Bot(_))) => plan
                .notes
                .push("no Discord bot token is stored: the message is not posted".into()),
            None => {}
        }
    }

    // ----- the public-repository check, for everything that goes to the repository
    let to_repository = plan
        .ops
        .iter()
        .any(|o| matches!(o.target, OutboxTarget::Github | OutboxTarget::Issues));
    if to_repository && input.repo.has_remote {
        if let Err(e) = gate::require(input.repo.visibility, input.repo.confirmed) {
            plan.blocks.push(Block::PublicRepoUnconfirmed {
                visibility: e.visibility.as_str().to_string(),
            });
        }
    }
    if !input.speakers_confirmed && !explicit && !plan.ops.is_empty() {
        plan.blocks.push(Block::SpeakersUnconfirmed);
    }
    if plan.ops.is_empty() && explicit && plan.blocks.is_empty() {
        plan.blocks.push(Block::NothingToPublish);
    }
    plan
}

pub(crate) fn to_json<T: Serialize>(payload: &T) -> String {
    serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string())
}

/// The topics of the cycle as they should be after this commit: the local list with the
/// topics the meeting adds and the approved changes applied. Everything the payload does
/// not mention stays as it is here.
pub fn apply_topics(
    local: &[Topic],
    add: &[TopicAdd],
    set: &[TopicSet],
    opened_in: &str,
) -> Vec<Topic> {
    let mut out: Vec<Topic> = local.to_vec();
    for a in add {
        if !out.iter().any(|t| t.id == a.id) {
            out.push(Topic {
                id: a.id.clone(),
                text: a.text.clone(),
                status: TopicStatus::Open,
                opened_in: opened_in.to_string(),
                closed_in: None,
            });
        }
    }
    for s in set {
        if let Some(t) = out.iter_mut().find(|t| t.id == s.id) {
            if s.open {
                t.status = TopicStatus::Open;
                t.closed_in = None;
            } else {
                t.status = TopicStatus::Closed;
                t.closed_in = Some(opened_in.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
