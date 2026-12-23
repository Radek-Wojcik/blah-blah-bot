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

fn newer_topic_op(ops: &[OutboxOp], since: &OutboxOp, topic: &str) -> bool {
    ops.iter().any(|o| {
        o.meeting_id != since.meeting_id
            && o.state != OpState::Cancelled
            && newer(o, since)
            && if o.op_key == COMMIT_KEY {
                serde_json::from_str::<CommitPayload>(&o.payload)
                    .is_ok_and(|p| p.topics_set.iter().any(|t| t.id == topic))
            } else {
                is_report_update_key(&o.op_key)
                    && serde_json::from_str::<ReportUpdatePayload>(&o.payload)
                        .is_ok_and(|p| p.topics.iter().any(|t| t.id == topic))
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
                previous_closed_in: None,
                date: p.date,
            })
        })
        .collect();
    steps.sort_by_key(|s| s.seq);
    steps
}

fn topic_steps<'a>(ops: &'a [OutboxOp], proposal_id: &str, topic: &str) -> Vec<Step<'a>> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(String::from);
    let mut steps: Vec<Step> = ops
        .iter()
        .filter_map(|op| {
            let pending = matches!(op.state, OpState::Queued | OpState::Running);
            let result = json_of(op.result.as_deref());
            let step = |seq, open, withdrawn, changed, applied, previous, date| Step {
                op,
                seq,
                open,
                withdrawn,
                changed,
                applied,
                pending,
                closed_at: ClosedAt::NotKept,
                previous_closed_in: previous,
                date,
            };
            if op.op_key == COMMIT_KEY {
                let p: CommitPayload = serde_json::from_str(&op.payload).ok()?;
                let set = p.topics_set.iter().find(|t| t.id == topic)?;
                let applied = op.state == OpState::Done && !is_unpushed_local_commit(op);
                let already = result
                    .pointer("/topics/already_so")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(topic)));
                let previous = text(
                    result
                        .pointer("/topics/previous_closed_in")
                        .and_then(|v| v.get(topic)),
                );
                Some(step(
                    0, set.open, false, !already, applied, previous, p.date,
                ))
            } else if is_report_update_key(&op.op_key) {
                let p: ReportUpdatePayload = serde_json::from_str(&op.payload).ok()?;
                let change = p.topics.iter().find(|t| t.proposal_id == proposal_id)?;
                let applied = op.state == OpState::Done;
                let done = result
                    .get("topic_changes")
                    .and_then(Value::as_array)
                    .and_then(|a| {
                        a.iter()
                            .find(|v| v.get("id").and_then(Value::as_str) == Some(topic))
                    });
                let changed = !applied
                    || text(done.and_then(|v| v.get("outcome"))).as_deref() == Some("changed");
                let previous = text(done.and_then(|v| v.get("previous_closed_in")));
                Some(step(
                    p.seq,
                    change.open,
                    change.withdrawn,
                    changed,
                    applied,
                    previous,
                    p.meeting_date.clone(),
                ))
            } else {
                None
            }
        })
        .collect();
    steps.sort_by_key(|s| s.seq);
    steps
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
    let original_failed = input
        .existing
        .iter()
        .any(|o| o.op_key == status_key(&p.id) && o.state == OpState::Failed);
    if original_failed {
        out.notes.push(format!(
            "the status change of #{number} was not sent: retry or cancel it in the outbox first"
        ));
        return false;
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
/// The change is planned from what has had its effect, not from what waits: a new report
/// update supersedes a queued one and has to take its topic changes along. It is planned also
/// when a queued one says the same; applying it twice changes nothing.
fn plan_topic(input: &StatusInput<'_>, p: &StatusProposal, out: &mut StatusPlan) -> bool {
    let desired = desired(p);
    let topic = p.target.as_str();
    let steps = topic_steps(input.existing, &p.id, topic);
    let on_the_way = action(desired, sent(&steps, true));
    if let Action::Untouched { open } = on_the_way {
        out.notes.push(format!(
            "topic {topic} was already {} before this meeting: it is left as it is",
            if open { "open" } else { "closed" }
        ));
    }
    let mut change = TopicChange {
        proposal_id: p.id.clone(),
        id: topic.to_string(),
        open: false,
        withdrawn: false,
        only_if_closed_in: None,
        closed_in: None,
    };
    match action(desired, sent(&steps, false)) {
        Action::Apply { open } => {
            change.open = open;
            change.closed_in = (!open).then(|| input.draft.date.clone());
        }
        Action::Reverse { open, step } => {
            if newer_topic_op(input.other, step.op, topic) {
                out.notes.push(format!(
                    "topic {topic} was changed by a later meeting: it is left as it is"
                ));
                return false;
            }
            change.open = open;
            change.withdrawn = true;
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
