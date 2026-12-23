//! Planning updates to an already published meeting across every target that was published
//! (GitHub report & issues, Discord webhook or bot, Notion tasks). Pure: no network, no files,
//! no clock.
//!
//! Order of operations within one update group `<seq>`:
//!
//! ```text
//! report-update:<seq>                 new report file in the meeting folder (target github)
//!   |-- issue-update:<seq>:<item>     updated existing GitHub issue         (target issues)
//!   |-- issue:<item>                  new task added after publication      (target issues)
//!   `-- discord-update:<seq>          Discord update message (+ bot edit)   (target discord)
//! notion:<item>[:rN]                  updated or new Notion task pages      (target notion)
//! report-update:<seq>                 also carries changed topic statuses
//!   `-- status-update:<seq>:<id>      a status change decided after publishing (target issues)
//! ```
//!
//! Only targets whose original publication operation is `done` receive updates. Explicit
//! trigger rules and the public-repository gate apply as for publishing; a target that is off
//! or unconfigured produces a note rather than an error.

use std::collections::{BTreeMap, HashMap};

use cycle_store::{Cycle, DiscordMode, Draft, Item, ItemType, Language};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use store::{ExternalRef, NewOp, OpState, OutboxKind, OutboxOp, OutboxTarget, RefTarget};

use crate::correction::{
    discord_update_key, is_discord_update_key, is_issue_update_key, is_report_update_key,
    is_update_key, issue_update_key, next_update_seq, report_update_key, report_update_stem,
    status_update_key, update_key_seq, ReportUpdatePayload,
};
pub(crate) mod status;

use crate::gate;
use crate::plan::{
    description_note, is_unpushed_local_commit, issue_key, issue_payload, notion_key,
    notion_payload, outside_assignee, to_json, Block, RepoFacts, COMMIT_KEY, DISCORD_KEY,
};
use crate::rules::{GlobalPublishRules, PublishTarget, TargetRules, Trigger};

/// Payload of a `discord-update:<seq>` operation (`OutboxKind::EditDiscord`).
/// Never holds a secret; the dispatcher resolves the webhook or bot token from `cycle.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordUpdatePayload {
    pub cycle: String,
    /// `YYYY-MM-DD`, the day of the meeting.
    pub meeting_date: String,
    /// 1-based update group sequence number.
    pub seq: u32,
    /// Light snapshot directory of this update group, relative to the snapshot root.
    pub snapshot: String,
    /// Snapshot directory of the last delivered Discord state (the newest `done`
    /// `discord-update:<n>` snapshot, or the original publication snapshot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_snapshot: Option<String>,
    /// Whether the hand-edited report text changed relative to the last delivered Discord state.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub report_changed: bool,
    /// Title line built once at enqueue time (so retries send the same text).
    pub title: String,
    /// Meeting identification line built once at enqueue time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_line: Option<String>,
    /// Optional Discord template name from `cycle.targets.discord.template`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

/// Differences between the baseline ("what is out there") and the current draft/report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDiff {
    pub report_changed: bool,
    pub tasks_changed: Vec<String>,
    pub tasks_added: Vec<String>,
    pub tasks_removed: Vec<String>,
    pub other_changed: bool,
    /// The detected people in the report header differ from the published ones. Only the report
    /// file follows it: it is not part of [`UpdateDiff::differs`], so it sends no Discord,
    /// Notion or issue operation by itself.
    pub people_changed: bool,
    /// Tasks whose description differs. Only their issue and `meeting.json` follow it: it is
    /// not part of [`UpdateDiff::differs`], so it adds no report file and sends no Discord or
    /// Notion operation.
    pub task_details_changed: Vec<String>,
    /// Status changes (proposal ids) whose decision is not out yet. Like the descriptions they
    /// send no Discord or Notion operation.
    pub statuses_changed: Vec<String>,
    /// Operations of an earlier update that never went out (queued or failed) and are carried
    /// into the next update group.
    pub pending_ops: bool,
}

impl UpdateDiff {
    /// Whether anything differs from the baseline or is still unsent from an earlier update.
    pub fn has_changes(&self) -> bool {
        self.pending_ops
            || self.people_changed
            || !self.task_details_changed.is_empty()
            || !self.statuses_changed.is_empty()
            || self.differs()
    }

    /// Whether the current material really differs from the baseline (carried-over unsent
    /// operations of earlier updates do not count).
    pub fn differs(&self) -> bool {
        self.report_changed
            || !self.tasks_changed.is_empty()
            || !self.tasks_added.is_empty()
            || !self.tasks_removed.is_empty()
            || self.other_changed
    }

    /// Whether any task item was added, changed, or removed.
    pub fn tasks_affected(&self) -> bool {
        !self.tasks_changed.is_empty()
            || !self.tasks_added.is_empty()
            || !self.tasks_removed.is_empty()
    }
}

/// Comparable tuple of the fields that matter for publishing one item.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ItemSignature {
    item_type: ItemType,
    text: String,
    assignees: Vec<String>,
    assign_everyone: bool,
    assignee_name: Option<String>,
    due: Option<String>,
    section: Option<String>,
}

impl ItemSignature {
    fn of(item: &Item) -> Self {
        Self {
            item_type: item.item_type,
            text: item.text.clone(),
            assignees: item
                .effective_assignees()
                .into_iter()
                .map(str::to_string)
                .collect(),
            assign_everyone: item.assign_everyone,
            assignee_name: outside_assignee(item),
            due: item.due.clone(),
            section: item.section.clone(),
        }
    }
}

/// Pure comparison between the baseline draft/report ("what is out there") and the current
/// local draft/report.
pub fn diff(
    baseline_draft: &Draft,
    baseline_report: &str,
    current_draft: &Draft,
    current_report: &str,
) -> UpdateDiff {
    let report_changed = baseline_report != current_report;

    let base_tasks: HashMap<&str, ItemSignature> = baseline_draft
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
        .map(|i| (i.id.as_str(), ItemSignature::of(i)))
        .collect();
    let curr_tasks: HashMap<&str, ItemSignature> = current_draft
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
        .map(|i| (i.id.as_str(), ItemSignature::of(i)))
        .collect();

    let mut tasks_added = Vec::new();
    let mut tasks_changed = Vec::new();
    for item in current_draft
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
    {
        match base_tasks.get(item.id.as_str()) {
            None => tasks_added.push(item.id.clone()),
            Some(base_sig) => {
                if base_sig != &curr_tasks[item.id.as_str()] {
                    tasks_changed.push(item.id.clone());
                }
            }
        }
    }

    let base_details: HashMap<&str, Option<&str>> = baseline_draft
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
        .map(|i| (i.id.as_str(), i.details.as_deref()))
        .collect();
    let task_details_changed = current_draft
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
        .filter(|i| {
            base_details
                .get(i.id.as_str())
                .is_some_and(|before| *before != i.details.as_deref())
        })
        .map(|i| i.id.clone())
        .collect();

    let mut tasks_removed = Vec::new();
    for item in baseline_draft
        .items
        .iter()
        .filter(|i| i.item_type == ItemType::Task)
    {
        if !curr_tasks.contains_key(item.id.as_str()) {
            tasks_removed.push(item.id.clone());
        }
    }

    let base_other: Vec<(&str, ItemSignature)> = baseline_draft
        .items
        .iter()
        .filter(|i| i.item_type != ItemType::Task)
        .map(|i| (i.id.as_str(), ItemSignature::of(i)))
        .collect();
    let curr_other: Vec<(&str, ItemSignature)> = current_draft
        .items
        .iter()
        .filter(|i| i.item_type != ItemType::Task)
        .map(|i| (i.id.as_str(), ItemSignature::of(i)))
        .collect();

    let other_changed = baseline_draft.date != current_draft.date
        || baseline_draft.summary != current_draft.summary
        || baseline_draft.short_title != current_draft.short_title
        || baseline_draft.sections != current_draft.sections
        || baseline_draft.mode != current_draft.mode
        || base_other != curr_other;

    UpdateDiff {
        report_changed,
        tasks_changed,
        tasks_added,
        tasks_removed,
        other_changed,
        people_changed: false,
        task_details_changed,
        statuses_changed: Vec::new(),
        pending_ops: false,
    }
}

/// Title of an update group, built once at enqueue time (D8).
/// If the meeting date itself was corrected compared with the originally published date,
/// appends ` (published as <old date>)`.
pub fn update_title(draft: &Draft, original_date: Option<&str>) -> String {
    let base = match draft.language {
        Language::En => format!("Update to the meeting from {}", draft.date),
        Language::Pl => format!("Aktualizacja spotkania z {}", draft.date),
    };
    match original_date.filter(|old| !old.is_empty() && *old != draft.date) {
        Some(old) => format!("{base} (published as {old})"),
        None => base,
    }
}

/// Single-line meeting identifier used in updated GitHub reports and Discord updates (D8).
pub fn meeting_line(cycle: &Cycle, draft: &Draft) -> String {
    let short = draft
        .short_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let name = match short {
        Some(t) => t.to_string(),
        None => {
            let word = match draft.language {
                Language::Pl => "Spotkanie",
                Language::En => "Meeting",
            };
            format!("{word} {} {}", draft.cycle, draft.date)
        }
    };
    format!("{} - {name}", cycle.name)
}

// ----- outbox inspection helpers -------------------------------------------------------------

/// Reads the optional `"snapshot"` string stored in an operation's JSON payload.
pub fn op_snapshot(op: &OutboxOp) -> Option<String> {
    serde_json::from_str::<Value>(&op.payload)
        .ok()
        .and_then(|v| v.get("snapshot").and_then(Value::as_str).map(String::from))
        .filter(|s| !s.is_empty())
}

/// Whether `op` belongs to an update group (report-update, discord-update, issue-update, or a
/// new issue or a Notion page written during an update). Issue and Notion operations count only
/// when their payload carries an update snapshot: a manual Notion "Re-export tasks" operation
/// (`notion:<item>:rN` without a snapshot) belongs to the user, not to an update.
pub fn is_update_op(op: &OutboxOp) -> bool {
    is_update_key(&op.op_key)
        || (matches!(op.kind, OutboxKind::CreateIssue | OutboxKind::ExportNotion)
            && op_snapshot(op).is_some())
}

/// Whether `op` is an original publication operation (not an update or correction).
pub fn is_original_pub_op(op: &OutboxOp) -> bool {
    if is_update_op(op) {
        return false;
    }
    // A manual Notion re-export (`notion:<item>:rN`) is the user's own operation, not a publication.
    if crate::correction::is_notion_reexport_key(&op.op_key) {
        return false;
    }
    op.op_key == COMMIT_KEY
        || op.op_key == DISCORD_KEY
        || op.op_key.starts_with("issue:")
        || op.op_key.starts_with("status:")
        || op.op_key.starts_with("notion:")
}

/// Why an update cannot start right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyReason {
    /// An operation of an earlier update group is currently running.
    UpdateInProgress,
    /// An original publication operation is running or still queued.
    PublicationInProgress,
    /// Some other operation of the meeting (a correction, a task change, a re-export) is running.
    Sending,
}

impl BusyReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::UpdateInProgress => "update_in_progress",
            Self::PublicationInProgress => "publication_in_progress",
            Self::Sending => "publishing_now",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::UpdateInProgress => "an update is already being sent; wait for it to finish",
            Self::PublicationInProgress => {
                "the meeting is still being published; wait for it to finish"
            }
            Self::Sending => "something is being sent for this meeting; wait for it to finish",
        }
    }
}

/// Whether any operation of the meeting is running (the shared rule of
/// [`crate::flow::ops_are_sending`], on an already loaded list of operations).
pub fn is_sending(ops: &[OutboxOp]) -> bool {
    crate::flow::ops_are_sending(ops)
}

/// Checks D5 busy preconditions against the outbox operations of a meeting.
pub fn check_busy(existing: &[OutboxOp]) -> Result<(), BusyReason> {
    if existing
        .iter()
        .any(|o| o.state == OpState::Running && is_update_op(o))
    {
        return Err(BusyReason::UpdateInProgress);
    }
    if existing
        .iter()
        .any(|o| o.state == OpState::Running && is_original_pub_op(o))
    {
        return Err(BusyReason::PublicationInProgress);
    }
    if is_sending(existing) {
        return Err(BusyReason::Sending);
    }
    if existing
        .iter()
        .any(|o| o.state == OpState::Queued && is_original_pub_op(o))
    {
        return Err(BusyReason::PublicationInProgress);
    }
    Ok(())
}

/// Queued or failed operations of earlier update groups that a new update supersedes.
fn superseded_ops(existing: &[OutboxOp]) -> Vec<&OutboxOp> {
    existing
        .iter()
        .filter(|o| is_update_op(o) && matches!(o.state, OpState::Queued | OpState::Failed))
        .collect()
}

/// Ids of queued or failed operations of earlier update groups that a new update supersedes.
pub fn superseded_update_ops(existing: &[OutboxOp]) -> Vec<i64> {
    superseded_ops(existing).into_iter().map(|o| o.id).collect()
}

/// What the superseded operations of earlier update groups still owe the targets. A superseded
/// operation is cancelled, so its work has to move into the new group or it is lost.
#[derive(Debug, Default)]
struct Carried {
    report: bool,
    meeting_json: bool,
    discord: bool,
    /// Items of superseded `issue-update:<n>:<item>` operations (existing issues to update).
    issues_updated: Vec<String>,
    /// Items of superseded `issue:<item>` operations created by an update (issues to create).
    issues_created: Vec<String>,
    /// Items of superseded Notion operations written by an update.
    notion: Vec<String>,
}

fn op_item_id(op: &OutboxOp) -> Option<String> {
    serde_json::from_str::<Value>(&op.payload)
        .ok()
        .and_then(|v| v.get("item_id").and_then(Value::as_str).map(String::from))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let key = op.op_key.as_str();
            if let Some(rest) = key.strip_prefix(crate::correction::ISSUE_UPDATE_PREFIX) {
                return rest.split_once(':').map(|(_, item)| item.to_string());
            }
            if let Some(rest) = key.strip_prefix("issue:") {
                return Some(rest.to_string());
            }
            key.strip_prefix("notion:")
                .map(|rest| rest.split(':').next().unwrap_or(rest).to_string())
        })
}

fn push_unique(list: &mut Vec<String>, id: String) {
    if !list.contains(&id) {
        list.push(id);
    }
}

/// Whether a `report-update:<n>` operation adds a report file and whether it replaces
/// `meeting.json`. A payload that cannot be read counts as a report.
fn report_update_work(op: &OutboxOp) -> (bool, bool) {
    serde_json::from_str::<ReportUpdatePayload>(&op.payload)
        .map_or((true, false), |p| (p.write_report, p.meeting_json))
}

fn carried_from(superseded: &[&OutboxOp]) -> Carried {
    let mut c = Carried::default();
    for op in superseded {
        if is_report_update_key(&op.op_key) {
            let (report, meeting_json) = report_update_work(op);
            c.report |= report;
            c.meeting_json |= meeting_json;
        } else if is_discord_update_key(&op.op_key) {
            c.discord = true;
        } else if is_issue_update_key(&op.op_key) {
            let item = op_item_id(op).or_else(|| {
                op.op_key
                    .strip_prefix(crate::correction::ISSUE_UPDATE_PREFIX)
                    .and_then(|rest| rest.split_once(':'))
                    .map(|(_, item)| item.to_string())
            });
            if let Some(item) = item {
                push_unique(&mut c.issues_updated, item);
            }
        } else if op.kind == OutboxKind::CreateIssue {
            let item =
                op_item_id(op).or_else(|| op.op_key.strip_prefix("issue:").map(String::from));
            if let Some(item) = item {
                push_unique(&mut c.issues_created, item);
            }
        } else if op.kind == OutboxKind::ExportNotion {
            let item = op_item_id(op).or_else(|| {
                op.op_key
                    .strip_prefix("notion:")
                    .map(|rest| rest.split(':').next().unwrap_or(rest).to_string())
            });
            if let Some(item) = item {
                push_unique(&mut c.notion, item);
            }
        }
    }
    c
}

/// Whether `op` waits for an operation the user cancelled: it will not run, so what it
/// carries did not go out and is not on its way.
fn held_by_cancelled(existing: &[OutboxOp], op: &OutboxOp) -> bool {
    op.state == OpState::Queued
        && op.after_id.is_some_and(|after| {
            existing
                .iter()
                .any(|o| o.id == after && o.state == OpState::Cancelled)
        })
}

/// Id and snapshot directory of the newest live (queued, running, or done) update operation
/// that carries a snapshot, if any. Cancelled and failed operations are ignored so the baseline
/// moves back cleanly.
pub fn baseline_snapshot_op(existing: &[OutboxOp]) -> Option<(i64, String)> {
    existing
        .iter()
        .filter(|o| {
            is_update_op(o)
                && matches!(o.state, OpState::Queued | OpState::Running | OpState::Done)
                && !held_by_cancelled(existing, o)
        })
        .filter_map(|o| op_snapshot(o).map(|snap| (o.id, snap)))
        .max_by_key(|(id, _)| *id)
}

/// Snapshot directory of the newest live update group, if any.
pub fn baseline_snapshot(existing: &[OutboxOp]) -> Option<String> {
    baseline_snapshot_op(existing).map(|(_, snap)| snap)
}

/// Snapshot directory of the newest delivered (`done`) `discord-update:<n>` operation, if any.
pub fn delivered_discord_snapshot(existing: &[OutboxOp]) -> Option<String> {
    existing
        .iter()
        .filter(|o| {
            o.state == OpState::Done && is_discord_update_key(&o.op_key) && !result_is_skipped(o)
        })
        .filter_map(|o| op_snapshot(o).map(|snap| (o.id, snap)))
        .max_by_key(|(id, _)| *id)
        .map(|(_, snap)| snap)
}

/// Whether a done operation did nothing (`{"skipped": ...}`, e.g. Discord was not configured
/// when it ran): it delivered nothing, so it cannot be a baseline of what the people saw.
fn result_is_skipped(op: &OutboxOp) -> bool {
    op.result
        .as_deref()
        .and_then(|r| serde_json::from_str::<Value>(r).ok())
        .is_some_and(|v| v.get("skipped").is_some())
}

/// Whether the items of one type (ids, order, text, people, dates, sections) differ between two
/// drafts. Used to name what changed in a Discord update.
pub(crate) fn items_of_type_changed(baseline: &Draft, current: &Draft, kind: ItemType) -> bool {
    let sigs = |d: &Draft| -> Vec<(String, ItemSignature)> {
        d.items
            .iter()
            .filter(|i| i.item_type == kind)
            .map(|i| (i.id.clone(), ItemSignature::of(i)))
            .collect()
    };
    sigs(baseline) != sigs(current)
}

/// For report-only `report-update:<n>` operations that have no `snapshot` field (older ones, and
/// those of the report-only command), the id and `report_markdown` of the newest live one.
pub fn legacy_report_baseline_op(existing: &[OutboxOp]) -> Option<(i64, String)> {
    existing
        .iter()
        .filter(|o| {
            is_report_update_key(&o.op_key)
                && matches!(o.state, OpState::Queued | OpState::Running | OpState::Done)
        })
        .max_by_key(|o| update_key_seq(&o.op_key).unwrap_or(0))
        .and_then(|o| {
            serde_json::from_str::<ReportUpdatePayload>(&o.payload)
                .ok()
                .filter(|p| p.snapshot.is_none())
                .map(|p| (o.id, p.report_markdown))
        })
}

/// The report text of the newest live report-only update, if any.
pub fn legacy_report_baseline(existing: &[OutboxOp]) -> Option<String> {
    legacy_report_baseline_op(existing).map(|(_, report)| report)
}

// ----- update planning -----------------------------------------------------------------------

/// One human-readable target summary line for the update preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTargetLine {
    /// `github`, `issues`, `discord`, or `notion`.
    pub target: &'static str,
    pub line: String,
}

pub struct UpdatePlanInput<'a> {
    pub meeting_id: &'a str,
    pub cycle: &'a Cycle,
    pub global_rules: GlobalPublishRules,
    pub repo: &'a RepoFacts,
    pub discord_webhook_set: bool,
    pub discord_bot_token_set: bool,
    pub notion_token_set: bool,
    pub existing: &'a [OutboxOp],
    /// Operations of other meetings that reach the same repository.
    pub other_ops: &'a [OutboxOp],
    pub existing_refs: &'a [ExternalRef],
    pub baseline_draft: &'a Draft,
    pub baseline_report: &'a str,
    /// Date of the original publication snapshot (`publication.snapshot_dir/meeting.json`),
    /// used to detect whether the date itself was corrected.
    pub original_date: Option<&'a str>,
    /// Snapshot directory of the original publication (`publication.snapshot_dir`), used as the
    /// Discord changelog baseline when no earlier `discord-update:<n>` has been delivered.
    pub original_snapshot: Option<&'a str>,
    pub current_draft: &'a Draft,
    pub current_report: &'a str,
    /// Relative path to the light snapshot frozen for this update (empty string during preview).
    pub snapshot_dir: &'a str,
    /// Directory where report-update files are rendered before commit, relative to snapshot root.
    pub out_dir: &'a str,
    pub in_repository: bool,
    pub anchors: &'a BTreeMap<String, String>,
    pub locally_done: &'a [String],
    /// The report is a hand edit (the report override exists). Only then does the report text
    /// itself count as a change; a re-rendered report (new template, renamed people) does not.
    pub report_edited: bool,
    /// Plan the report file only (the older "update published report" command).
    pub report_only: bool,
    /// The detected people of the report header differ from those of the baseline snapshot.
    /// Ignored for a hand-edited report (its text does not follow them) and `report_only`.
    pub people_changed: bool,
}

#[derive(Debug, Clone)]
pub struct UpdatePlan {
    pub rules: TargetRules,
    pub diff: UpdateDiff,
    pub seq: u32,
    pub title: String,
    pub meeting_line: String,
    /// Display targets receiving operations (`"github"`, `"discord"`, `"notion"`).
    pub targets: Vec<&'static str>,
    pub lines: Vec<UpdateTargetLine>,
    pub ops: Vec<NewOp>,
    pub blocks: Vec<Block>,
    pub notes: Vec<String>,
    /// Queued or failed operations of earlier groups whose work moved into `ops`. Only these
    /// are cancelled when the group is queued; work for a target that cannot be planned now
    /// stays where it is and is carried next time.
    pub cancel_ids: Vec<i64>,
}

impl UpdatePlan {
    pub fn is_blocked(&self) -> bool {
        !self.blocks.is_empty()
    }
}

fn payload_with_snapshot<T: Serialize>(payload: &T, snapshot_dir: &str) -> String {
    let mut val = serde_json::to_value(payload).unwrap_or_else(|_| json!({}));
    if !snapshot_dir.is_empty() {
        if let Some(obj) = val.as_object_mut() {
            obj.insert("snapshot".to_string(), Value::String(snapshot_dir.into()));
        }
    }
    serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_string())
}

fn push_target(targets: &mut Vec<&'static str>, name: &'static str) {
    if !targets.contains(&name) {
        targets.push(name);
    }
}

fn target_display_name(target: PublishTarget) -> &'static str {
    match target {
        PublishTarget::Github => "GitHub",
        PublishTarget::Discord => "Discord",
        PublishTarget::Notion => "Notion",
    }
}

fn done_issue_number(existing: &[OutboxOp], item_id: &str) -> Option<u64> {
    let orig_key = issue_key(item_id);
    let suffix = format!(":{item_id}");
    existing
        .iter()
        .filter(|o| {
            o.kind == OutboxKind::CreateIssue
                && o.state == OpState::Done
                && (o.op_key == orig_key
                    || (crate::correction::is_issue_update_key(&o.op_key)
                        && o.op_key.ends_with(&suffix)))
        })
        .max_by_key(|o| o.id)
        .and_then(|o| o.result.as_deref())
        .and_then(|r| serde_json::from_str::<Value>(r).ok())
        .and_then(|v| v.get("number").and_then(Value::as_u64))
}

/// Picks the next unused Notion export op key for `item_id`:
/// - `notion:<item>` when no earlier op exists (or only a superseded update-created op exists),
/// - otherwise the lowest `notion:<item>:r<n>` (`n >= 2`) never used before (even if cancelled).
fn next_notion_update_key(existing: &[OutboxOp], item_id: &str) -> String {
    let base = notion_key(item_id);
    let base_op = existing.iter().find(|o| o.op_key == base);
    match base_op {
        None => base,
        Some(op) if is_update_op(op) && matches!(op.state, OpState::Queued | OpState::Failed) => {
            base
        }
        Some(_) => {
            let mut run = 2u32;
            loop {
                let candidate = format!("{base}:r{run}");
                if !existing.iter().any(|o| o.op_key == candidate) {
                    return candidate;
                }
                run += 1;
            }
        }
    }
}

/// Plans an update across every target that was originally published (`OpState::Done`). Pure.
pub fn build(input: &UpdatePlanInput<'_>) -> UpdatePlan {
    let github_configured = input.repo.has_remote || input.repo.github.is_some();
    let rules = TargetRules::for_repo(
        input.cycle,
        &input.global_rules,
        github_configured,
        input.discord_webhook_set,
    );
    let mut diff = diff(
        input.baseline_draft,
        input.baseline_report,
        input.current_draft,
        input.current_report,
    );
    // Queued or failed operations of earlier groups are cancelled when this group is queued, so
    // whatever they still owe the targets moves into this group. Operations that are merely
    // queued and have nothing new next to them are left alone: they go out by themselves.
    // Without a hand edit the report text follows the draft: it counts as a change only through
    // the task and meeting differences below.
    if !input.report_edited {
        diff.report_changed = false;
    }
    diff.people_changed = input.people_changed && !input.report_edited && !input.report_only;
    let superseded = superseded_ops(input.existing);
    let existing = input.existing;
    let commit_done = existing.iter().any(|o| {
        o.op_key == COMMIT_KEY && o.state == OpState::Done && !is_unpushed_local_commit(o)
    });
    let any_issue_done = existing
        .iter()
        .any(|o| o.kind == OutboxKind::CreateIssue && o.state == OpState::Done);
    let github_allowed = rules.allows(PublishTarget::Github, Trigger::Explicit);
    let seq = next_update_seq(input.existing);
    let status = if input.report_only {
        status::StatusPlan::default()
    } else {
        status::plan(&status::StatusInput {
            cycle: &input.cycle.id,
            draft: input.current_draft,
            baseline: input.baseline_draft,
            existing,
            other: input.other_ops,
            anchors: input.anchors,
            seq,
            issues: (commit_done || any_issue_done)
                && github_allowed
                && rules.issues
                && input.repo.github.is_some(),
            topics: commit_done && github_allowed && input.in_repository,
        })
    };
    diff.statuses_changed = status.changed.clone();
    // A report-only update touches no task.
    let details_changed = !input.report_only && !diff.task_details_changed.is_empty();
    let mut carried = if diff.differs()
        || diff.people_changed
        || details_changed
        || !diff.statuses_changed.is_empty()
        || superseded.iter().any(|o| o.state == OpState::Failed)
    {
        carried_from(&superseded)
    } else {
        Carried::default()
    };
    if input.report_only {
        // An operation that also replaces `meeting.json` stays in the outbox and sends its own
        // report: this group has no snapshot to take that work over with.
        let report = carried.report
            && superseded.iter().any(|op| {
                is_report_update_key(&op.op_key) && report_update_work(op) == (true, false)
            });
        carried = Carried {
            report,
            ..Carried::default()
        };
    }
    let current_task = |id: &str| {
        input
            .current_draft
            .items
            .iter()
            .any(|i| i.item_type == ItemType::Task && i.id == id)
    };
    // Carried work stays per target: it never turns on the report or the Discord message of this
    // group by itself. Work for a task that no longer exists is dropped.
    carried.issues_updated.retain(|id| current_task(id));
    carried.issues_created.retain(|id| current_task(id));
    carried.notion.retain(|id| current_task(id));
    diff.pending_ops = carried.report
        || carried.meeting_json
        || carried.discord
        || !carried.issues_updated.is_empty()
        || !carried.issues_created.is_empty()
        || !carried.notion.is_empty();
    let title = update_title(
        input.current_draft,
        input
            .original_date
            .or(Some(input.baseline_draft.date.as_str())),
    );
    let mline = meeting_line(input.cycle, input.current_draft);

    let mut plan = UpdatePlan {
        rules,
        diff,
        seq,
        title: title.clone(),
        meeting_line: mline.clone(),
        targets: Vec::new(),
        lines: Vec::new(),
        ops: Vec::new(),
        blocks: Vec::new(),
        notes: Vec::new(),
        cancel_ids: Vec::new(),
    };

    if !plan.diff.has_changes() {
        return plan;
    }
    plan.notes.extend(status.notes.clone());

    let commit_failed = existing
        .iter()
        .any(|o| o.op_key == COMMIT_KEY && o.state == OpState::Failed);
    let discord_done = existing
        .iter()
        .any(|o| o.op_key == DISCORD_KEY && o.state == OpState::Done);
    let discord_failed = existing
        .iter()
        .any(|o| o.op_key == DISCORD_KEY && o.state == OpState::Failed);
    let notion_done = existing
        .iter()
        .any(|o| o.kind == OutboxKind::ExportNotion && o.state == OpState::Done)
        || input
            .existing_refs
            .iter()
            .any(|r| r.target == RefTarget::Notion);
    let notion_failed = !notion_done
        && existing
            .iter()
            .any(|o| o.kind == OutboxKind::ExportNotion && o.state == OpState::Failed);

    // ----- GitHub repository (report update)
    let mut report_op_key: Option<String> = None;
    let write_report = plan.diff.report_changed
        || carried.report
        || plan.diff.people_changed
        || (!input.report_only && (plan.diff.tasks_affected() || plan.diff.other_changed));
    // A report-only update has no snapshot, so it cannot replace `meeting.json`.
    let meeting_json = !input.report_only;
    if commit_failed {
        plan.notes.push(
            "GitHub was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)"
                .into(),
        );
    } else if commit_done
        && (write_report
            || details_changed
            || carried.meeting_json
            || !plan.diff.statuses_changed.is_empty())
    {
        if !github_allowed {
            plan.notes
                .push(if rules.is_configured(PublishTarget::Github) {
                    "github is off in project settings: the updated report stays on this computer"
                        .into()
                } else {
                    "connect a GitHub repository first: the updated report stays on this computer"
                        .into()
                });
        } else if !input.in_repository {
            plan.notes.push(
                "the meeting is not in the repository: report update stays on this computer".into(),
            );
        } else {
            let after_op_key = existing
                .iter()
                .filter(|o| {
                    is_report_update_key(&o.op_key)
                        && matches!(o.state, OpState::Running | OpState::Done)
                })
                .max_by_key(|o| update_key_seq(&o.op_key).unwrap_or(0))
                .map(|o| o.op_key.clone())
                .or_else(|| Some(COMMIT_KEY.to_string()));
            let key = report_update_key(seq);
            let stem = report_update_stem(seq);
            plan.ops.push(NewOp {
                meeting_id: input.meeting_id.to_string(),
                target: OutboxTarget::Github,
                kind: OutboxKind::CommitCorrection,
                op_key: key.clone(),
                payload: to_json(&ReportUpdatePayload {
                    cycle: input.cycle.id.clone(),
                    meeting_date: input.current_draft.date.clone(),
                    seq,
                    out_dir: input.out_dir.to_string(),
                    report_markdown: input.current_report.to_string(),
                    title: Some(title.clone()),
                    meeting_line: Some(mline.clone()),
                    snapshot: (!input.snapshot_dir.is_empty())
                        .then(|| input.snapshot_dir.to_string()),
                    write_report,
                    meeting_json,
                    topics: status.topics.clone(),
                }),
                after_op_key,
            });
            report_op_key = Some(key);
            push_target(&mut plan.targets, "github");
            plan.lines.push(UpdateTargetLine {
                target: "github",
                line: format!(
                    "{} {} the repository{}",
                    match (write_report, meeting_json) {
                        (true, true) => format!("Add {stem}.md and update meeting.json"),
                        (true, false) => format!("Add {stem}.md"),
                        (false, _) => "Update meeting.json".to_string(),
                    },
                    if write_report && !meeting_json {
                        "to"
                    } else {
                        "in"
                    },
                    if input.repo.has_remote {
                        " and push"
                    } else {
                        ""
                    }
                ),
            });
            for topic in &status.topics {
                plan.lines.push(UpdateTargetLine {
                    target: "github",
                    line: format!(
                        "{} topic {}",
                        if topic.open { "Reopen" } else { "Close" },
                        topic.id
                    ),
                });
            }
        }
    }

    // ----- GitHub issues (updated, added, and removed tasks)
    let issues_eligible = (commit_done || any_issue_done)
        && github_allowed
        && rules.issues
        && input.repo.github.is_some();
    let carried_issues = !carried.issues_updated.is_empty() || !carried.issues_created.is_empty();
    if !input.report_only
        && issues_eligible
        && (plan.diff.tasks_affected() || details_changed || carried_issues)
    {
        let mut described = 0usize;
        let mut updated_issues: Vec<String> = Vec::new();
        let mut created_issues: Vec<String> = Vec::new();

        for item in input
            .current_draft
            .items
            .iter()
            .filter(|i| i.item_type == ItemType::Task)
        {
            let is_changed = plan.diff.tasks_changed.contains(&item.id)
                || plan.diff.task_details_changed.contains(&item.id)
                || carried.issues_updated.contains(&item.id);
            let is_added = plan.diff.tasks_added.contains(&item.id)
                || carried.issues_created.contains(&item.id);
            if !is_changed && !is_added {
                continue;
            }
            if input.locally_done.contains(&item.id) {
                plan.notes.push(format!(
                    "task {} is marked done in the app: its GitHub issue is not updated",
                    item.id
                ));
                continue;
            }
            let orig_key = issue_key(&item.id);
            let orig_op = existing.iter().find(|o| o.op_key == orig_key);
            let orig_done = orig_op.is_some_and(|o| o.state == OpState::Done);
            let orig_failed =
                orig_op.is_some_and(|o| o.state == OpState::Failed && !is_update_op(o));
            let update_created_pending = orig_op.is_some_and(|o| {
                is_update_op(o) && matches!(o.state, OpState::Queued | OpState::Failed)
            });
            let anchor = input.anchors.get(&item.id).cloned();

            if orig_failed {
                plan.notes.push(format!(
                    "issue for task {} was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)",
                    item.id
                ));
            } else if orig_done && is_changed {
                // An issue that exists is updated in place (its state is kept).
                let payload = issue_payload(
                    input.cycle,
                    input.current_draft,
                    item,
                    anchor,
                    "updated",
                    &mut plan.notes,
                );
                described += usize::from(payload.details.is_some());
                updated_issues.push(payload.title.clone());
                plan.ops.push(NewOp {
                    meeting_id: input.meeting_id.to_string(),
                    target: OutboxTarget::Issues,
                    kind: OutboxKind::CreateIssue,
                    op_key: issue_update_key(seq, &item.id),
                    payload: payload_with_snapshot(&payload, input.snapshot_dir),
                    after_op_key: report_op_key.clone(),
                });
            } else if orig_done {
                // A new task whose issue exists already: nothing to send.
            } else if update_created_pending
                || (is_added
                    && commit_done
                    && orig_op.is_none_or(|o| o.state == OpState::Cancelled))
            {
                // A new task (or one whose issue an earlier update never created) gets its issue
                // under the key publishing uses.
                let payload = issue_payload(
                    input.cycle,
                    input.current_draft,
                    item,
                    anchor,
                    "created",
                    &mut plan.notes,
                );
                described += usize::from(payload.details.is_some());
                created_issues.push(payload.title.clone());
                plan.ops.push(NewOp {
                    meeting_id: input.meeting_id.to_string(),
                    target: OutboxTarget::Issues,
                    kind: OutboxKind::CreateIssue,
                    op_key: orig_key,
                    payload: payload_with_snapshot(&payload, input.snapshot_dir),
                    after_op_key: report_op_key.clone(),
                });
            } else if is_added && !commit_done {
                plan.notes.push(format!(
                    "new task {} gets no GitHub issue: the meeting was not published to the repository",
                    item.id
                ));
            } else if is_changed {
                plan.notes.push(format!(
                    "task {} has no published GitHub issue: nothing to update",
                    item.id
                ));
            }
        }

        plan.notes
            .extend(description_note(described, input.repo.visibility));
        if !updated_issues.is_empty() {
            push_target(&mut plan.targets, "github");
            let line = if updated_issues.len() == 1 {
                format!("Update 1 GitHub issue: {}", updated_issues[0])
            } else {
                format!("Update {} GitHub issues", updated_issues.len())
            };
            plan.lines.push(UpdateTargetLine {
                target: "issues",
                line,
            });
        }
        if !created_issues.is_empty() {
            push_target(&mut plan.targets, "github");
            let line = if created_issues.len() == 1 {
                format!("Create 1 GitHub issue: {}", created_issues[0])
            } else {
                format!("Create {} GitHub issues", created_issues.len())
            };
            plan.lines.push(UpdateTargetLine {
                target: "issues",
                line,
            });
        }
    }
    // Removed tasks never close/delete issues on GitHub; always inform the user when an issue exists.
    if commit_done || any_issue_done {
        for removed_id in &plan.diff.tasks_removed {
            if let Some(number) = done_issue_number(existing, removed_id) {
                plan.notes
                    .push(format!("issue #{number} stays open on GitHub"));
            }
        }
    }

    // ----- status changes of issues
    for (proposal_id, payload) in &status.issues {
        plan.ops.push(NewOp {
            meeting_id: input.meeting_id.to_string(),
            target: OutboxTarget::Issues,
            kind: OutboxKind::SetIssueState,
            op_key: status_update_key(seq, proposal_id),
            payload: to_json(payload),
            after_op_key: report_op_key.clone(),
        });
        push_target(&mut plan.targets, "github");
        plan.lines.push(UpdateTargetLine {
            target: "issues",
            line: format!(
                "{} issue #{}",
                if payload.open { "Reopen" } else { "Close" },
                payload.number
            ),
        });
    }

    // ----- Notion tasks
    if notion_failed {
        plan.notes.push(
            "Notion was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)"
                .into(),
        );
    } else if !input.report_only
        && notion_done
        && (plan.diff.tasks_affected() || !carried.notion.is_empty())
    {
        if !rules.allows(PublishTarget::Notion, Trigger::Explicit) {
            plan.notes.push(match rules.mode(PublishTarget::Notion) {
                None => "this project has no Notion target: Notion is not updated".into(),
                Some(_) if !rules.is_configured(PublishTarget::Notion) => {
                    "configure a Notion database first: Notion is not updated".into()
                }
                Some(_) => "notion is off in project settings: Notion is not updated".into(),
            });
        } else if let Some(target) = input.cycle.targets.notion.as_ref() {
            if !input.notion_token_set {
                plan.blocks.push(Block::NotionTokenMissing);
            } else {
                let mut notion_updated = 0usize;
                let mut notion_added = 0usize;
                for item in input
                    .current_draft
                    .items
                    .iter()
                    .filter(|i| i.item_type == ItemType::Task)
                {
                    let is_changed = plan.diff.tasks_changed.contains(&item.id)
                        || carried.notion.contains(&item.id);
                    let is_added = plan.diff.tasks_added.contains(&item.id);
                    if !is_changed && !is_added {
                        continue;
                    }
                    // A retry of the failed original page would overwrite this update later.
                    let original_failed = existing.iter().any(|o| {
                        o.op_key == notion_key(&item.id)
                            && o.state == OpState::Failed
                            && !is_update_op(o)
                    });
                    if original_failed {
                        plan.notes.push(format!(
                            "Notion page for task {} was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)",
                            item.id
                        ));
                        continue;
                    }
                    let payload = notion_payload(
                        input.cycle,
                        input.current_draft,
                        item,
                        target,
                        input.anchors.get(&item.id).cloned(),
                    );
                    let key = next_notion_update_key(existing, &item.id);
                    plan.ops.push(NewOp {
                        meeting_id: input.meeting_id.to_string(),
                        target: OutboxTarget::Notion,
                        kind: OutboxKind::ExportNotion,
                        op_key: key,
                        payload: payload_with_snapshot(&payload, input.snapshot_dir),
                        after_op_key: None,
                    });
                    if is_changed {
                        notion_updated += 1;
                    } else {
                        notion_added += 1;
                    }
                }
                if notion_updated + notion_added > 0 {
                    push_target(&mut plan.targets, "notion");
                    let total = notion_updated + notion_added;
                    let line = match (notion_updated, notion_added) {
                        (u, 0) => format!(
                            "Update {u} {} in Notion",
                            if u == 1 { "task" } else { "tasks" }
                        ),
                        (0, a) => format!(
                            "Export {a} new {} to Notion",
                            if a == 1 { "task" } else { "tasks" }
                        ),
                        _ => format!("Update {total} tasks in Notion"),
                    };
                    plan.lines.push(UpdateTargetLine {
                        target: "notion",
                        line,
                    });
                }
                for removed_id in &plan.diff.tasks_removed {
                    plan.notes.push(format!(
                        "Notion page for removed task {removed_id} stays in Notion"
                    ));
                }
            }
        }
    }

    // ----- Discord update (webhook or bot)
    if discord_failed {
        plan.notes.push(
            "Discord was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)"
                .into(),
        );
    } else if !input.report_only && discord_done && (plan.diff.differs() || carried.discord) {
        if !rules.allows(PublishTarget::Discord, Trigger::Explicit) {
            plan.notes.push(match rules.mode(PublishTarget::Discord) {
                None => "this project has no Discord target: Discord is not updated".into(),
                Some(_) if !rules.is_configured(PublishTarget::Discord) => {
                    "configure a Discord webhook or bot channel first: Discord is not updated"
                        .into()
                }
                Some(_) => "discord is off in project settings: Discord is not updated".into(),
            });
        } else {
            let discord_baseline_snapshot = delivered_discord_snapshot(existing).or_else(|| {
                input
                    .original_snapshot
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            });
            let discord_report_changed = plan.diff.report_changed
                || superseded.iter().any(|o| {
                    is_discord_update_key(&o.op_key)
                        && serde_json::from_str::<DiscordUpdatePayload>(&o.payload)
                            .is_ok_and(|dp| dp.report_changed)
                });
            let mode = input
                .cycle
                .targets
                .discord
                .as_ref()
                .and_then(|t| t.mode().map(|m| (t, m)));
            match mode {
                Some((target, DiscordMode::Webhook(_))) if input.discord_webhook_set => {
                    plan.ops.push(NewOp {
                        meeting_id: input.meeting_id.to_string(),
                        target: OutboxTarget::Discord,
                        kind: OutboxKind::EditDiscord,
                        op_key: discord_update_key(seq),
                        payload: to_json(&DiscordUpdatePayload {
                            cycle: input.cycle.id.clone(),
                            meeting_date: input.current_draft.date.clone(),
                            seq,
                            snapshot: input.snapshot_dir.to_string(),
                            baseline_snapshot: discord_baseline_snapshot,
                            report_changed: discord_report_changed,
                            title: title.clone(),
                            meeting_line: Some(mline.clone()),
                            template: target.template.clone(),
                        }),
                        after_op_key: report_op_key.clone(),
                    });
                    push_target(&mut plan.targets, "discord");
                    plan.lines.push(UpdateTargetLine {
                        target: "discord",
                        line: "Post update message to Discord".into(),
                    });
                }
                Some((target, DiscordMode::Bot(bot))) if input.discord_bot_token_set => {
                    plan.ops.push(NewOp {
                        meeting_id: input.meeting_id.to_string(),
                        target: OutboxTarget::Discord,
                        kind: OutboxKind::EditDiscord,
                        op_key: discord_update_key(seq),
                        payload: to_json(&DiscordUpdatePayload {
                            cycle: input.cycle.id.clone(),
                            meeting_date: input.current_draft.date.clone(),
                            seq,
                            snapshot: input.snapshot_dir.to_string(),
                            baseline_snapshot: discord_baseline_snapshot,
                            report_changed: discord_report_changed,
                            title: title.clone(),
                            meeting_line: Some(mline.clone()),
                            template: target.template.clone(),
                        }),
                        after_op_key: report_op_key.clone(),
                    });
                    push_target(&mut plan.targets, "discord");
                    plan.lines.push(UpdateTargetLine {
                        target: "discord",
                        line: if bot.edit_on_correction {
                            "Post update to Discord and edit the summary message".into()
                        } else {
                            "Post update message to Discord".into()
                        },
                    });
                }
                Some((_, DiscordMode::Bot(_))) => {
                    plan.blocks.push(Block::DiscordBotTokenMissing);
                }
                Some((_, DiscordMode::Webhook(_))) => {
                    plan.notes.push(
                        "no Discord webhook is stored for this project: Discord is not updated"
                            .into(),
                    );
                }
                None => {}
            }
        }
    }

    // ----- Partially published note (edge case: target configured & allowed, never published yet)
    for (target, done, failed) in [
        (PublishTarget::Github, commit_done, commit_failed),
        (PublishTarget::Discord, discord_done, discord_failed),
        (PublishTarget::Notion, notion_done, notion_failed),
    ] {
        if !done && !failed && rules.allows(target, Trigger::Explicit) {
            plan.notes.push(format!(
                "{} was not published yet: publish to it first, then Update published",
                target_display_name(target)
            ));
        }
    }

    // ----- Public-repository gate for everything going to the repository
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

    // Only the superseded operations whose work this group re-plans are cancelled.
    let planned_item = |target: OutboxTarget, item: &str| {
        plan.ops
            .iter()
            .any(|o| o.target == target && op_item_id_of_new(o).is_some_and(|id| id == item))
    };
    let new_report = plan
        .ops
        .iter()
        .find(|o| is_report_update_key(&o.op_key))
        .and_then(|o| serde_json::from_str::<ReportUpdatePayload>(&o.payload).ok());
    let has_discord = plan.ops.iter().any(|o| is_discord_update_key(&o.op_key));
    let mut cancel_ids = Vec::new();
    let mut partly_posted = false;
    for op in &superseded {
        let item = op_item_id(op);
        let moved = if is_report_update_key(&op.op_key) {
            let (report, data) = report_update_work(op);
            new_report
                .as_ref()
                .is_some_and(|n| (n.write_report || !report) && (n.meeting_json || !data))
        } else if is_discord_update_key(&op.op_key) {
            has_discord
        } else if op.kind == OutboxKind::CreateIssue {
            item.as_deref()
                .is_some_and(|i| planned_item(OutboxTarget::Issues, i))
        } else if op.kind == OutboxKind::ExportNotion {
            item.as_deref()
                .is_some_and(|i| planned_item(OutboxTarget::Notion, i))
        } else {
            // A status change goes when its decision does.
            status.cancel.contains(&op.id)
        };
        if moved {
            cancel_ids.push(op.id);
            if is_discord_update_key(&op.op_key) && has_partial_progress(op) {
                partly_posted = true;
            }
        }
    }
    if partly_posted {
        plan.notes.push(
            "an earlier update was partly posted to Discord: part of it may appear twice".into(),
        );
    }
    // A failed operation of publishing whose decision changed is not among them.
    cancel_ids.extend(
        status
            .cancel
            .iter()
            .filter(|id| !superseded.iter().any(|o| o.id == **id)),
    );
    plan.cancel_ids = cancel_ids;

    plan
}

fn op_item_id_of_new(op: &NewOp) -> Option<String> {
    serde_json::from_str::<Value>(&op.payload)
        .ok()
        .and_then(|v| v.get("item_id").and_then(Value::as_str).map(String::from))
}

/// Whether a Discord update already posted something (webhook chunks or bot messages).
fn has_partial_progress(op: &OutboxOp) -> bool {
    op.result
        .as_deref()
        .and_then(|r| serde_json::from_str::<Value>(r).ok())
        .is_some_and(|v| {
            v.get("sent_chunks").and_then(Value::as_u64).unwrap_or(0) > 0
                || v.get("message_ids")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty())
        })
}

#[cfg(test)]
mod tests;
