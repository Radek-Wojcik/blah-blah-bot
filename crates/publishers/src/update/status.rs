//! Decisions on status changes that are changed after the meeting was published. Pure.
//!
//! What was sent is read from the outbox (`status:<id>`, `status-update:<seq>:<id>`, the
//! topics of the commit and of the report updates), never from a draft snapshot. A change the
//! application made is taken back only when its approval is withdrawn and, as far as can be
//! told, nobody acted on the issue or topic since.

use cycle_store::{Decision, Draft, ProposedStatus, StatusProposal};
use serde_json::Value;
use store::{OpState, OutboxKind, OutboxOp};

use crate::correction::{
    is_report_update_key, is_status_update_key, update_key_seq, ReportUpdatePayload, TopicChange,
    STATUS_UPDATE_PREFIX,
};
use crate::plan::{
    is_unpushed_local_commit, issue_number, status_key, CommitPayload, StatusPayload, COMMIT_KEY,
};

/// The field of the result of a commit that lists the topics it was asked to change and
/// that no push of it carried.
pub(crate) const UNSENT_TOPICS: &str = "unsent_topics";

/// The proposal a status operation of a published meeting carries out.
pub(crate) fn proposal_of_key(op_key: &str) -> Option<&str> {
    op_key.strip_prefix("status:").or_else(|| {
        op_key
            .strip_prefix(STATUS_UPDATE_PREFIX)
            .and_then(|rest| rest.split_once(':'))
            .map(|(_, id)| id)
    })
}

fn json_of(text: Option<&str>) -> Value {
    text.and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(Value::Null)
}

/// Whether `op` acted after `since`: it was added later, or it was carried out later.
fn newer(op: &OutboxOp, since: &OutboxOp) -> bool {
    op.id > since.id || op.updated_unix_ms > since.updated_unix_ms
}

/// Whether somebody else (another meeting, or a tick in the application) has a live status
/// operation for issue `number` that is newer than `since`, the change that is to be taken
/// back. `ops` are the operations of every meeting that reaches the same repository.
pub(crate) fn newer_status_op<'a>(
    ops: impl IntoIterator<Item = &'a OutboxOp>,
    since: &OutboxOp,
    proposal_id: &str,
    number: u64,
) -> bool {
    ops.into_iter().any(|o| {
        o.kind == OutboxKind::SetIssueState
            && o.state != OpState::Cancelled
            && !(o.meeting_id == since.meeting_id
                && proposal_of_key(&o.op_key) == Some(proposal_id))
            && serde_json::from_str::<StatusPayload>(&o.payload).is_ok_and(|p| p.number == number)
            && newer(o, since)
    })
}

/// Topics belong to a project: another project of the same repository has its own.
fn newer_topic_op(ops: &[OutboxOp], since: &OutboxOp, cycle: &str, topic: &str) -> bool {
    ops.iter().any(|o| {
        o.meeting_id != since.meeting_id
            && o.state != OpState::Cancelled
            && newer(o, since)
            && if o.op_key == COMMIT_KEY {
                serde_json::from_str::<CommitPayload>(&o.payload)
                    .is_ok_and(|p| p.cycle == cycle && p.topics_set.iter().any(|t| t.id == topic))
            } else {
                is_report_update_key(&o.op_key)
                    && serde_json::from_str::<ReportUpdatePayload>(&o.payload)
                        .is_ok_and(|p| p.cycle == cycle && p.topics.iter().any(|t| t.id == topic))
            }
    })
}

/// When GitHub closed the issue by a change of the application.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ClosedAt {
    /// A change sent before the time was kept.
    NotKept,
    /// GitHub did not say.
    Unknown,
    At(String),
}

/// One operation that carried, or still carries, a status change.
struct Step<'a> {
    op: &'a OutboxOp,
    seq: u32,
    open: bool,
    withdrawn: bool,
    /// It changed something (assumed for one that has not run yet).
    changed: bool,
    /// It has had its effect.
    applied: bool,
    /// It waits or runs.
    pending: bool,
    closed_at: ClosedAt,
    /// Topics, for one not known to have had its effect: commits of attempts that may have
    /// arrived.
    pushes: Vec<String>,
    /// Topics: `closed_in` before the change.
    previous_closed_in: Option<String>,
    /// The meeting date the change was sent with.
    date: String,
}

#[derive(Clone, Copy)]
enum Sent<'s, 'a> {
    Nothing,
    Set {
        open: bool,
        changed: bool,
        step: &'s Step<'a>,
    },
    Reversed,
}

fn sent<'s, 'a>(steps: &'s [Step<'a>], with_pending: bool) -> Sent<'s, 'a> {
    let mut state = Sent::Nothing;
    for step in steps
        .iter()
        .filter(|s| s.applied || (with_pending && s.pending))
    {
        state = match state {
            _ if step.withdrawn => Sent::Reversed,
            // A repeated change keeps what the first one did.
            Sent::Set {
                open,
                changed: true,
                step: first,
            } if open == step.open => Sent::Set {
                open,
                changed: true,
                step: first,
            },
            _ => Sent::Set {
                open: step.open,
                changed: step.changed,
                step,
            },
        };
    }
    state
}

#[derive(Clone, Copy)]
enum Action<'s, 'a> {
    None,
    Apply {
        open: bool,
    },
    Reverse {
        open: bool,
        step: &'s Step<'a>,
    },
    /// The approval was withdrawn, but the application did not change anything.
    Untouched {
        open: bool,
    },
}

impl Action<'_, '_> {
    fn sends(&self) -> bool {
        matches!(self, Action::Apply { .. } | Action::Reverse { .. })
    }
}

/// What brings `state` to `desired` (`Some(open)` for an approved change).
fn action<'s, 'a>(desired: Option<bool>, state: Sent<'s, 'a>) -> Action<'s, 'a> {
    let apply = || match desired {
        Some(open) => Action::Apply { open },
        None => Action::None,
    };
    match state {
        Sent::Nothing | Sent::Reversed => apply(),
        Sent::Set {
            open,
            changed,
            step,
        } => match desired {
            Some(wanted) if wanted == open => Action::None,
            Some(_) => apply(),
            None if changed => Action::Reverse { open: !open, step },
            None => Action::Untouched { open },
        },
    }
}

fn issue_steps<'a>(ops: &'a [OutboxOp], proposal_id: &str, number: u64) -> Vec<Step<'a>> {
    let mut steps: Vec<Step> = ops
        .iter()
        .filter(|o| {
            o.kind == OutboxKind::SetIssueState
                && (o.op_key == status_key(proposal_id)
                    || (is_status_update_key(&o.op_key)
                        && proposal_of_key(&o.op_key) == Some(proposal_id)))
        })
        .filter_map(|op| {
            let p: StatusPayload = serde_json::from_str(&op.payload).ok()?;
            if p.number != number {
                return None;
            }
            let result = json_of(op.result.as_deref());
            let changed = result.get("changed").and_then(Value::as_bool);
            // A change that GitHub confirmed counts, whatever became of the operation.
            let applied = op.state == OpState::Done || changed == Some(true);
            let closed_at = match result.get("closed_at") {
                None => ClosedAt::NotKept,
                Some(Value::String(at)) => ClosedAt::At(at.clone()),
                Some(_) => ClosedAt::Unknown,
            };
            Some(Step {
                op,
                seq: update_key_seq(&op.op_key).unwrap_or(0),
                open: p.open,
                withdrawn: p.withdrawn,
                changed: !applied || changed != Some(false),
                applied,
                pending: matches!(op.state, OpState::Queued | OpState::Running),
                closed_at,
                pushes: Vec::new(),
                previous_closed_in: None,
                date: p.date,
            })
        })
        .collect();
    steps.sort_by_key(|s| s.seq);
    steps
}

/// The entries of `list` (`ours` or `topics` of a push) about `topic`.
fn about<'v>(list: Option<&'v Value>, topic: &str) -> Option<&'v Value> {
    list?
        .as_array()?
        .iter()
        .find(|v| v.get("id").and_then(Value::as_str) == Some(topic))
}

/// Whether the finished commit `op` says that it was asked to change `topic` and did not: an
/// earlier attempt had arrived already, without this change.
pub(crate) fn left_unsent(op: &OutboxOp, topic: &str) -> bool {
    op.state == OpState::Done
        && json_of(op.result.as_deref())
            .get(UNSENT_TOPICS)
            .and_then(Value::as_array)
            .is_some_and(|ids| ids.iter().any(|id| id == topic))
}

/// The steps of one topic. A done operation says which changes were its own (`ours`); any
/// other one may have changed the topic when a push of it that did was tried (`pushes`).
fn topic_steps<'a>(ops: &'a [OutboxOp], proposal_id: &str, topic: &str) -> Vec<Step<'a>> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
    let mut steps: Vec<Step> = ops
        .iter()
        .filter_map(|op| {
            // What the payload still asks for: `(seq, open, withdrawn, date)`.
            let (asked, seq, date) = if op.op_key == COMMIT_KEY {
                let p: CommitPayload = serde_json::from_str(&op.payload).ok()?;
                let set = p.topics_set.iter().find(|t| t.id == topic);
                (set.map(|t| (t.open, false)), 0, p.date)
            } else if is_report_update_key(&op.op_key) {
                let p: ReportUpdatePayload = serde_json::from_str(&op.payload).ok()?;
                let change = p.topics.iter().find(|t| t.proposal_id == proposal_id);
                (change.map(|t| (t.open, t.withdrawn)), p.seq, p.meeting_date)
            } else {
                return None;
            };
            // What a commit was asked for and no push of it carried says nothing about the
            // topic: only what did arrive counts.
            let asked = asked.filter(|_| !left_unsent(op, topic));
            let result = json_of(op.result.as_deref());
            let done = op.state == OpState::Done && !is_unpushed_local_commit(op);
            let pending = matches!(op.state, OpState::Queued | OpState::Running);
            let mut pushes = Vec::new();
            let mut pushed = None;
            for push in result
                .get("pushes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(entry) = about(push.get("topics"), topic) {
                    pushes.extend(text(push.get("commit")));
                    pushed = Some(entry);
                }
            }
            let ours = about(result.get("ours"), topic);
            // A commit finished by an earlier version did not say which changes were its own.
            let legacy = done
                && op.op_key == COMMIT_KEY
                && asked.is_some()
                && result.get("ours").is_none()
                && result
                    .pointer("/topics/changed")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n > 0);
            let open = asked.map(|(open, _)| open).or_else(|| {
                ours.or(pushed)
                    .and_then(|v| v.get("open"))
                    .and_then(Value::as_bool)
            })?;
            if !done && !pending && pushes.is_empty() {
                return None;
            }
            Some(Step {
                op,
                seq,
                open,
                withdrawn: asked.is_some_and(|(_, withdrawn)| withdrawn),
                changed: !done || ours.is_some() || legacy,
                applied: done,
                pending: pending && asked.is_some(),
                closed_at: ClosedAt::NotKept,
                pushes: if done { Vec::new() } else { pushes },
                previous_closed_in: text(ours.or(pushed).and_then(|v| v.get("previous_closed_in"))),
                date,
            })
        })
        .collect();
    steps.sort_by_key(|s| s.seq);
    steps
}

/// The attempts after the last finished operation that may have changed the topic.
fn unconfirmed<'s, 'a>(steps: &'s [Step<'a>]) -> Vec<&'s Step<'a>> {
    let mut out = Vec::new();
    for step in steps {
        if step.applied {
            out.clear();
        } else if !step.pushes.is_empty() {
            out.push(step);
        }
    }
    out
}

/// [`action`] for a topic, where an attempt that may have arrived has to be reckoned with.
/// The second value is set for a reversal that must first prove that something arrived.
fn topic_action<'s, 'a>(
    desired: Option<bool>,
    state: Sent<'s, 'a>,
    maybe: &[&'s Step<'a>],
) -> (Action<'s, 'a>, bool) {
    let plain = action(desired, state);
    let unsure = maybe.iter().rev().find(|s| !s.withdrawn).copied();
    match desired {
        Some(open) if maybe.iter().any(|s| s.open != open) => (Action::Apply { open }, false),
        None if !plain.sends() => match unsure {
            Some(step) => (
                Action::Reverse {
                    open: !step.open,
                    step,
                },
                true,
            ),
            None => (plain, false),
        },
        _ => (plain, false),
    }
}

/// What the status changes of an update group need.
#[derive(Debug, Default)]
pub(crate) struct StatusPlan {
    /// Proposals whose decision is not out yet.
    pub changed: Vec<String>,
    /// `(proposal id, payload)` of the issue changes.
    pub issues: Vec<(String, StatusPayload)>,
    pub topics: Vec<TopicChange>,
    pub notes: Vec<String>,
    /// Queued or failed update operations that no longer match the decision.
    pub cancel: Vec<i64>,
}

pub(crate) struct StatusInput<'a> {
    pub cycle: &'a str,
    pub draft: &'a Draft,
    pub baseline: &'a Draft,
    pub existing: &'a [OutboxOp],
    /// Operations of other meetings that reach the same repository.
    pub other: &'a [OutboxOp],
    pub anchors: &'a std::collections::BTreeMap<String, String>,
    pub seq: u32,
    /// Issues of the repository can be changed.
    pub issues: bool,
    /// `topics.yaml` of the repository can be changed.
    pub topics: bool,
}

fn desired(p: &StatusProposal) -> Option<bool> {
    (p.decision == Decision::Approved).then_some(p.status == ProposedStatus::Open)
}

/// The queued or failed update operations of `steps` to cancel: all of them when a new one is
/// planned, else those that would do something the decision no longer says.
fn outdated(steps: &[Step], desired: Option<bool>, replaced: bool, cancel: &mut Vec<i64>) {
    for s in steps.iter().filter(|s| {
        is_status_update_key(&s.op.op_key)
            && matches!(s.op.state, OpState::Queued | OpState::Failed)
    }) {
        let fits = if s.withdrawn {
            desired.is_none()
        } else {
            desired == Some(s.open)
        };
        if replaced || !fits {
            cancel.push(s.op.id);
        }
    }
}

pub(crate) fn plan(input: &StatusInput<'_>) -> StatusPlan {
    let mut out = StatusPlan::default();
    for p in &input.draft.status_proposals {
        let before = input
            .baseline
            .status_proposals
            .iter()
            .find(|b| b.id == p.id)
            .map_or(Decision::Proposed, |b| b.decision);
        // `meeting.json` follows every decision.
        let mut unsent = before != p.decision;
        match issue_number(&p.target) {
            Some(number) if input.issues => unsent |= plan_issue(input, p, number, &mut out),
            None if input.topics => unsent |= plan_topic(input, p, &mut out),
            _ if unsent => out.notes.push(format!(
                "{} is not changed on GitHub (its issues or the repository are off or not connected): only the decision is saved",
                p.target
            )),
            _ => {}
        }
        if unsent {
            out.changed.push(p.id.clone());
        }
    }
    out
}

/// Returns whether something of the decision on `#number` still has to be sent.
fn plan_issue(
    input: &StatusInput<'_>,
    p: &StatusProposal,
    number: u64,
    out: &mut StatusPlan,
) -> bool {
    let desired = desired(p);
    let failed = input
        .existing
        .iter()
        .find(|o| o.op_key == status_key(&p.id) && o.state == OpState::Failed);
    if let Some(op) = failed {
        let asked = serde_json::from_str::<StatusPayload>(&op.payload).map(|s| s.open);
        if asked.ok() == desired && desired.is_some() {
            out.notes.push(format!(
                "the status change of #{number} was not sent: retry or cancel it in the outbox first"
            ));
            return false;
        }
        // The decision changed: a retry must not carry out the old one.
        out.cancel.push(op.id);
    }
    let steps = issue_steps(input.existing, &p.id, number);
    let on_the_way = action(desired, sent(&steps, true));
    let now = action(desired, sent(&steps, false));
    if let Action::Untouched { open } = on_the_way {
        out.notes.push(format!(
            "#{number} was already {} before this meeting: it is left as it is",
            if open { "open" } else { "closed" }
        ));
    }
    if !on_the_way.sends() {
        outdated(&steps, desired, false, &mut out.cancel);
        return false;
    }
    let mut payload = StatusPayload {
        cycle: input.cycle.to_string(),
        date: input.draft.date.clone(),
        // The marker of the comment: the first one of this proposal would count as posted.
        proposal_id: format!("{}-u{}", p.id, input.seq),
        number,
        open: false,
        reason: p.comment.clone().unwrap_or_else(|| p.reason.clone()),
        quote: p
            .source
            .as_ref()
            .filter(|s| s.verified)
            .map(|s| s.quote.clone()),
        time_ms: p.source.as_ref().map(|s| s.t_start_ms),
        anchor: input.anchors.get(&p.id).cloned(),
        withdrawn: false,
        expected_closed_at: None,
        since_op: None,
    };
    match now {
        Action::Apply { open } => payload.open = open,
        Action::Reverse { open, step } => {
            let all = input.other.iter().chain(input.existing);
            let problem = if newer_status_op(all, step.op, &p.id, number) {
                Some("was changed again after this meeting")
            } else if open && step.closed_at == ClosedAt::Unknown {
                Some("cannot be checked for later changes (GitHub did not say when it was closed)")
            } else {
                None
            };
            if let Some(problem) = problem {
                out.notes.push(format!(
                    "#{number} {problem}: it is not {}",
                    if open { "reopened" } else { "closed" }
                ));
                outdated(&steps, desired, false, &mut out.cancel);
                return false;
            }
            payload.open = open;
            payload.reason = String::new();
            payload.quote = None;
            payload.withdrawn = true;
            payload.since_op = Some(step.op.id);
            if let ClosedAt::At(at) = &step.closed_at {
                payload.expected_closed_at = Some(at.clone());
            }
        }
        // Only a queued operation disagrees with the decision: cancelling it is enough.
        Action::None | Action::Untouched { .. } => {
            outdated(&steps, desired, false, &mut out.cancel);
            return true;
        }
    }
    outdated(&steps, desired, true, &mut out.cancel);
    out.issues.push((p.id.clone(), payload));
    true
}

/// Returns whether something of the decision on a topic still has to be sent.
///
/// The change is planned from what is known to have had its effect, not from what waits: a
/// new report update supersedes a queued one and has to take its topic changes along. It is
/// planned also when a queued one says the same; applying it twice changes nothing.
fn plan_topic(input: &StatusInput<'_>, p: &StatusProposal, out: &mut StatusPlan) -> bool {
    let desired = desired(p);
    let topic = p.target.as_str();
    let steps = topic_steps(input.existing, &p.id, topic);
    let maybe = unconfirmed(&steps);
    let (on_the_way, _) = topic_action(desired, sent(&steps, true), &maybe);
    if let Action::Untouched { open } = on_the_way {
        out.notes.push(format!(
            "topic {topic} was already {} before this meeting: it is left as it is",
            if open { "open" } else { "closed" }
        ));
    }
    let commits = |open: bool| -> Vec<String> {
        maybe
            .iter()
            .filter(|s| s.open == open)
            .flat_map(|s| s.pushes.clone())
            .collect()
    };
    let mut change = TopicChange {
        proposal_id: p.id.clone(),
        id: topic.to_string(),
        open: false,
        withdrawn: false,
        only_if_closed_in: None,
        closed_in: None,
        earlier: Vec::new(),
        only_if_landed: Vec::new(),
    };
    let (now, needs_proof) = topic_action(desired, sent(&steps, false), &maybe);
    match now {
        Action::Apply { open } => {
            change.open = open;
            change.closed_in = (!open).then(|| input.draft.date.clone());
            change.earlier = commits(open);
        }
        Action::Reverse { open, step } => {
            if newer_topic_op(input.other, step.op, input.cycle, topic) {
                out.notes.push(format!(
                    "topic {topic} was changed by a later meeting: it is left as it is"
                ));
                return false;
            }
            change.open = open;
            change.withdrawn = true;
            if needs_proof {
                change.only_if_landed = commits(!open);
            }
            if open {
                change.only_if_closed_in = Some(step.date.clone());
            } else {
                change.closed_in = step.previous_closed_in.clone();
            }
        }
        // Only a queued operation disagrees: the next report update replaces it.
        Action::None | Action::Untouched { .. } => return on_the_way.sends(),
    }
    out.topics.push(change);
    on_the_way.sends()
}
