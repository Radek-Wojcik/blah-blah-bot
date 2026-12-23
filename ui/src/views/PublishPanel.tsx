import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useBackend } from "../backend-context";
import { ExternalLink } from "./ExternalLink";
import { errorMessage, useCycleFacts, useOutbox } from "../hooks";
import { isIpcError } from "../ipc/tauri";
import type {
  ApproveResult,
  LocalApproval,
  MeetingUpdateResult,
  OutboxOp,
  PublishPlan,
  PublishTargetName,
  Topic,
  UpdatePreview,
} from "../ipc/types";
import {
  OP_STATE_LABELS,
  OP_TARGET_LABELS,
  TARGET_LABELS,
  canCancel,
  canRetry,
  chosenTargets,
  committedOp,
  conflictRows,
  filterConnectNotes,
  isCorrectionOp,
  meetingJsonWarning,
  notConnectedLine,
  offlineText,
  opBadgeClass,
  opLink,
  opStatusLine,
  opsOf,
  otherBlocks,
  outboxHeadline,
  pendingStatusNote,
  planTargetBlocks,
  publicRepoBlock,
  publishedByOps,
  repoWarning,
  sendingByOps,
  targetsSent,
  targetsStarted,
  topicDifference,
  topicLine,
  topicsSummary,
  undecidedStatusQuestion,
} from "../publish";
import { Modal } from "./Modal";
import { UpdateConfirmDialog, UpdatePublishedSection } from "./UpdatePublishedSection";

/**
 * Publishing a meeting: where it goes and by which rule, what exactly will happen, the Publish
 * button, and the outbox of what was queued with its retries. The outbox is the truth about
 * what was sent: a failed or waiting operation can be retried or cancelled, and cancelling all of
 * them gives the draft back.
 */
/** How long the plan waits for further changes before it is asked for again. */
export const PLAN_DEBOUNCE_MS = 300;

export function PublishPanel(props: {
  meetingId: string;
  cycleId: string;
  /** Changes whenever the draft does, so the plan is made again. */
  draftVersion: unknown;
  /** A newer draft waits for a decision. */
  hasNewDraft: boolean;
  /** Notifies the parent editor when the update preview changes (e.g. unsent changes chip). */
  onUpdatePreviewChange?: (update: UpdatePreview | null) => void;
}) {
  const { meetingId, cycleId, draftVersion, hasNewDraft, onUpdatePreviewChange } = props;
  const backend = useBackend();
  const outbox = useOutbox();
  const { topics, discordGuildId, reload: reloadFacts } = useCycleFacts(cycleId);
  const [plan, setPlan] = useState<PublishPlan | null>(null);
  const [planError, setPlanError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState<null | "publish" | "update">(null);
  const [confirmingUpdate, setConfirmingUpdate] = useState(false);
  const [confirmingUndecided, setConfirmingUndecided] = useState(false);
  const [approveResult, setApproveResult] = useState<ApproveResult | null>(null);
  const [lastUpdateResult, setLastUpdateResult] = useState<MeetingUpdateResult | null>(null);
  // Where this meeting goes follows the project's settings; the boxes only narrow it down when
  // more than one target is still waiting.
  const [ticked, setTicked] = useState<Record<PublishTargetName, boolean>>({
    github: true,
    discord: true,
    notion: true,
  });

  const allOps = useMemo(() => opsOf(outbox, meetingId), [outbox, meetingId]);
  // The operations of corrections have their own panel; here is the publication and updates of the meeting.
  const ops = useMemo(() => allOps.filter((o) => !isCorrectionOp(o)), [allOps]);
  const sending = sendingByOps(allOps);
  const publishedByOutbox = publishedByOps(allOps);
  const outboxSig = allOps.map((o) => `${o.id}:${o.state}`).join(",");

  // Counts the requests for a plan: only the answer to the latest one is shown, so a slow
  // earlier answer can never overwrite a newer one.
  const planRequest = useRef(0);
  // The shown plan is older than the last change: nothing may be sent from it.
  const [planStale, setPlanStale] = useState(false);
  const loadPlan = useCallback(() => {
    planRequest.current += 1;
    const mine = planRequest.current;
    return backend
      .publishPlan(meetingId)
      .then((p) => {
        if (mine !== planRequest.current) return;
        setPlanError(null);
        setPlan(p);
        setPlanStale(false);
      })
      .catch((e) => {
        if (mine !== planRequest.current) return;
        setPlan(null);
        setPlanError(errorMessage(e));
        setPlanStale(false);
      });
  }, [backend, meetingId]);

  // The plan that came with a command's result is shown only if nothing was asked for or
  // changed since the command started; otherwise it may be the older one, so ask again.
  const applyPlan = (p: PublishPlan, startedAt: number) => {
    if (planRequest.current !== startedAt) {
      void loadPlan();
      return;
    }
    planRequest.current += 1;
    setPlanError(null);
    setPlan(p);
    setPlanStale(false);
  };

  // The plan follows the draft and outbox transitions (unsent changes, previews). The first
  // plan of a meeting is asked for at once; after that a burst of changes (typing in the
  // draft, operations changing state one after another) asks once, when it has calmed down.
  const planLoadedFor = useRef<string | null>(null);
  useEffect(() => {
    if (planLoadedFor.current !== meetingId) {
      planLoadedFor.current = meetingId;
      void loadPlan();
      return;
    }
    planRequest.current += 1;
    setPlanStale(true);
    const timer = setTimeout(() => void loadPlan(), PLAN_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [loadPlan, meetingId, draftVersion, outboxSig]);

  // The result of the last update stays until new unsent changes appear. It must not follow
  // `draftVersion`: the editor reloads its view whenever sending starts or ends, which would
  // wipe the result right after it was shown.
  const unsentNow = plan?.update?.unsentChanges === true;
  const shownUpdateResult = unsentNow ? null : lastUpdateResult;

  useEffect(() => {
    onUpdatePreviewChange?.(plan?.update ?? null);
  }, [onUpdatePreviewChange, plan?.update]);

  const publish = (targets: PublishTargetName[]) => {
    setError(null);
    setBusy(true);
    const startedAt = planRequest.current;
    backend
      .publishMeeting(meetingId, targets)
      .then((r) => applyPlan(r.plan, startedAt))
      .catch((e) => {
        if (isIpcError(e) && e.code === "public_repo_unconfirmed") {
          void loadPlan().then(() => setConfirming("publish"));
        } else {
          setError(errorMessage(e));
        }
      })
      .finally(() => setBusy(false));
  };

  const approve = () => {
    setError(null);
    setBusy(true);
    setApproveResult(null);
    const startedAt = planRequest.current;
    backend
      .approveMeeting(meetingId)
      .then((r) => {
        setApproveResult(r);
        applyPlan(r.plan, startedAt);
      })
      .catch((e) => setError(errorMessage(e)))
      .finally(() => setBusy(false));
  };

  const confirmAndPublish = (targets: PublishTargetName[]) => {
    setError(null);
    setBusy(true);
    const startedAt = planRequest.current;
    backend
      .confirmPublicRepo(cycleId)
      .then(() => backend.publishMeeting(meetingId, targets))
      .then((r) => applyPlan(r.plan, startedAt))
      .catch((e) => setError(errorMessage(e)))
      .finally(() => {
        setBusy(false);
        setConfirming(null);
      });
  };

  const sendMeetingUpdate = () => {
    setError(null);
    setBusy(true);
    const startedAt = planRequest.current;
    backend
      .publishMeetingUpdate(meetingId)
      .then((r) => {
        applyPlan(r.plan, startedAt);
        setLastUpdateResult(r);
        setConfirmingUpdate(false);
      })
      .catch((e) => {
        setConfirmingUpdate(false);
        if (isIpcError(e) && e.code === "public_repo_unconfirmed") {
          void loadPlan().then(() => setConfirming("update"));
        } else {
          setError(errorMessage(e));
        }
      })
      .finally(() => setBusy(false));
  };

  const confirmPublicAndUpdate = () => {
    setError(null);
    setBusy(true);
    const startedAt = planRequest.current;
    backend
      .confirmPublicRepo(cycleId)
      .then(() => backend.publishMeetingUpdate(meetingId))
      .then((r) => {
        applyPlan(r.plan, startedAt);
        setLastUpdateResult(r);
      })
      .catch((e) => setError(errorMessage(e)))
      .finally(() => {
        setBusy(false);
        setConfirming(null);
      });
  };

  const act = (work: Promise<unknown>) => {
    setError(null);
    work.then(() => loadPlan()).catch((e) => setError(errorMessage(e)));
  };

  const reexportNotion = () => {
    setError(null);
    setBusy(true);
    backend
      .reexportNotion(meetingId)
      .then(() => loadPlan())
      .catch((e) => setError(errorMessage(e)))
      .finally(() => setBusy(false));
  };

  // The topics change when the commit is done.
  const commitId = committedOp(ops)?.id ?? null;
  useEffect(() => {
    if (commitId !== null) reloadFacts();
  }, [commitId, reloadFacts]);

  const available = useMemo(
    () => (plan ? plan.targets.filter((t) => t.available).map((t) => t.target) : []),
    [plan],
  );
  const publicBlock = publicRepoBlock(plan);
  const updatePublicBlock =
    plan?.update?.blocks.find((b) => b.code === "public_repo_unconfirmed") ?? null;
  const blockers = otherBlocks(plan);
  const planBlocks = plan ? planTargetBlocks(plan) : [];
  const filteredNotes = plan ? filterConnectNotes(plan.notes, plan.notConnected) : [];
  const offline = offlineText(outbox);
  const pending = pendingStatusNote(plan);
  const waiting = ops.some((o) => canRetry(o));
  // Publishing again is idempotent, but there is nothing to do when everything was sent.
  const sent = targetsSent(ops);
  const started = targetsStarted(ops);
  // Waiting for a target (queued, retrying, failed) is in the outbox below: Publish is for the
  // ones that were not started.
  const unsent = available.filter((t) => !started.has(t));
  const targets = chosenTargets(plan, ticked).filter((t) => !started.has(t));
  const needsConfirm = publicBlock !== null && targets.includes("github");
  // Once published, the decisions are read-only: asking about them would lead nowhere.
  const decisionsLocked = Boolean(plan?.locked) || publishedByOutbox;
  const undecided = decisionsLocked ? 0 : (plan?.summary.proposalsPending ?? 0);
  const startPublish = () => (needsConfirm ? setConfirming("publish") : publish(targets));
  const allSent = available.length > 0 && available.every((t) => sent.has(t));
  // Something went out (or is going out): a failed or cancelled attempt is still "will be".
  const published = allSent || sent.size > 0 || publishedByOutbox || Boolean(plan?.locked);
  const heading = published ? "What was published" : "What will be published";
  const notionAvailable = plan?.targets.some((t) => t.target === "notion" && t.available) ?? false;
  // After a partial publication (GitHub done, Discord newly enabled) the rest can still go out.
  const showManualPublish = plan !== null && unsent.length > 0;
  const canPublish =
    plan !== null &&
    !planStale &&
    targets.length > 0 &&
    !busy &&
    !hasNewDraft &&
    blockers.length === 0;

  if (plan?.approval) {
    return (
      <section className="panel quiet publish-panel" aria-label="Approval">
        <div className="panel-body">
          {hasNewDraft && (
            <p className="notice">
              A newer draft waits for a decision. Accept it or keep yours, then approve.
            </p>
          )}
          {error && (
            <p className="error" role="alert">
              {error}
            </p>
          )}
          <ApprovalSection
            approval={plan.approval}
            result={approveResult}
            disabled={busy || planStale || hasNewDraft}
            onApprove={approve}
          />
        </div>
      </section>
    );
  }

  return (
    <section className="panel quiet publish-panel" aria-label={heading}>
      <div className="panel-body">
        {offline && (
          <div className="banner banner-offline" role="status">
            <span>{offline}</span>
          </div>
        )}
        {hasNewDraft && (
          <p className="notice">
            A newer draft waits for a decision. Accept it or keep yours, then publish.
          </p>
        )}
        {planError && (
          <p className="error" role="alert">
            {planError}
          </p>
        )}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}

        {plan && (
          <>
            <div className="publish-head">
              <h3 className="sub-head tight">{heading}</h3>
              {plan.repo.github && (
                <span className="chip" title="The GitHub repository the report goes to">
                  {plan.repo.github} · {plan.repo.visibility}
                </span>
              )}
              {plan.summary.discordMode === "bot" && (
                <span className="chip">
                  {plan.summary.discordThread ? "Discord bot · thread" : "Discord bot"}
                </span>
              )}
              {published && <span className="chip">Published</span>}
              {sending && <span className="chip chip-locked">Sending…</span>}
              {plan.update?.unsentChanges && (
                <span className="badge badge-job-queued">Unsent changes</span>
              )}
            </div>
            <NotConnectedBlock notConnected={plan.notConnected} />
            {planBlocks.length === 0 ? (
              <p className="empty">
                Nothing: there is nothing to publish with these rules. Turn a target on in the
                project settings, under Integrations.
              </p>
            ) : (
              <ul className="targets-list" aria-label={heading}>
                {planBlocks.map((b) => (
                  <li key={b.id} className="target-row" data-plan-target={b.id}>
                    <span>
                      <strong>{b.target}:</strong> {b.summary}
                    </span>
                    {b.details && <p className="target-rule-help">{b.details}</p>}
                    {b.warning && (
                      <p className="notice notice-warn" role="status">
                        {b.warning}
                      </p>
                    )}
                  </li>
                ))}
              </ul>
            )}
            {pending && <p className="section-hint">{pending}</p>}
            {filteredNotes.map((n, i) => (
              <p key={i} className="notice">
                {n}
              </p>
            ))}
            {blockers.map((b) => (
              <p key={b.code} className="error" role="alert">
                {b.message}
              </p>
            ))}
            {publicBlock && needsConfirm && !published && (
              <p className="notice notice-warn">
                {repoWarning(publicBlock.visibility, plan.repo.github)} You confirm this once, when
                you press Publish.
              </p>
            )}
          </>
        )}

        {showManualPublish && unsent.length > 1 && (
          <ul className="targets-list" aria-label="Publish to">
            {unsent.map((t) => {
              const name = t === "github" ? "GitHub" : t === "discord" ? "Discord" : "Notion";
              return (
                <li key={t} className="target-row">
                  <label className="check">
                    <input
                      type="checkbox"
                      checked={ticked[t]}
                      onChange={(e) => setTicked({ ...ticked, [t]: e.target.checked })}
                    />
                    <span>
                      Publish to {name}
                      <small className="target-what">{TARGET_LABELS[t]}</small>
                    </span>
                  </label>
                </li>
              );
            })}
          </ul>
        )}

        {(showManualPublish || (published && notionAvailable)) && (
          <div className="actions publish-actions">
            {showManualPublish && (
              <button
                className="btn btn-record"
                disabled={!canPublish}
                onClick={() => (undecided > 0 ? setConfirmingUndecided(true) : startPublish())}
              >
                Publish
              </button>
            )}
            {published && notionAvailable && (
              <button
                className="btn btn-ghost"
                type="button"
                disabled={busy || sending || hasNewDraft}
                title="Update exported Notion pages with current mapped fields while keeping manual status changes and skipping trashed pages."
                onClick={reexportNotion}
              >
                Re-export tasks
              </button>
            )}
          </div>
        )}

        {published && plan?.update && (
          <UpdatePublishedSection
            preview={plan.update}
            busy={busy}
            stale={planStale}
            sending={sending}
            hasNewDraft={hasNewDraft}
            lastResult={shownUpdateResult}
            meetingJsonWarning={meetingJsonWarning(ops)}
            onRequestUpdate={() => setConfirmingUpdate(true)}
          />
        )}

        {ops.length > 0 && (
          <Outbox
            ops={ops}
            guildId={discordGuildId}
            now={outbox?.nowUnixMs ?? 0}
            offline={(outbox?.offline.length ?? 0) > 0}
            canRetryAny={waiting}
            onRetry={(id) => act(backend.retryOutboxOp(id))}
            onCancel={(id) => act(backend.cancelOutboxOp(id))}
          />
        )}

        <TopicsDiff ops={ops} topics={topics} />
      </div>

      {confirmingUndecided && undecided > 0 && (
        <Modal
          title="Publish with undecided status changes?"
          onClose={() => setConfirmingUndecided(false)}
        >
          <p className="modal-text">{undecidedStatusQuestion(undecided)}</p>
          <div className="actions">
            <button
              className="btn btn-ghost"
              autoFocus
              onClick={() => setConfirmingUndecided(false)}
            >
              Cancel
            </button>
            <button
              className="btn btn-record"
              disabled={!canPublish}
              onClick={() => {
                setConfirmingUndecided(false);
                startPublish();
              }}
            >
              Publish anyway
            </button>
          </div>
        </Modal>
      )}

      {confirmingUpdate && plan?.update && (
        <UpdateConfirmDialog
          preview={plan.update}
          busy={busy}
          onCancel={() => setConfirmingUpdate(false)}
          onConfirm={() => {
            if (updatePublicBlock) {
              setConfirmingUpdate(false);
              setConfirming("update");
            } else {
              sendMeetingUpdate();
            }
          }}
        />
      )}

      {confirming !== null && plan && (
        <PublicRepoDialog
          visibility={
            (confirming === "update" ? updatePublicBlock?.visibility : publicBlock?.visibility) ??
            "public"
          }
          repo={plan.repo.github}
          busy={busy}
          onCancel={() => setConfirming(null)}
          onConfirm={() =>
            confirming === "update"
              ? confirmPublicAndUpdate()
              : confirmAndPublish(targets.length > 0 ? targets : ["github"])
          }
        />
      )}
    </section>
  );
}

function Outbox(props: {
  ops: OutboxOp[];
  guildId: string | null;
  now: number;
  offline: boolean;
  canRetryAny: boolean;
  onRetry: (id?: number) => void;
  onCancel: (id: number) => void;
}) {
  const { ops } = props;
  return (
    <div className="outbox">
      <div className="outbox-head">
        <h4 className="sub-head tight">Outbox</h4>
        <span className="outbox-headline" role="status">
          {outboxHeadline(ops)}
        </span>
        {props.canRetryAny && (
          <button className="btn btn-small" onClick={() => props.onRetry(undefined)}>
            Retry all now
          </button>
        )}
      </div>
      <ul className="ops" aria-label="Outbox">
        {ops.map((op) => (
          <OpRow key={op.id} op={op} {...props} />
        ))}
      </ul>
    </div>
  );
}

function OpRow(props: {
  op: OutboxOp;
  guildId: string | null;
  now: number;
  offline: boolean;
  onRetry: (id?: number) => void;
  onCancel: (id: number) => void;
}) {
  const { op } = props;
  const link = opLink(op, props.guildId);
  const line = opStatusLine(op, props.now, props.offline);
  return (
    <li className={`op op-${op.state}`}>
      <div className="op-main">
        <span className="op-label">{op.label}</span>
        <span className="chip">{OP_TARGET_LABELS[op.target]}</span>
        <span className={opBadgeClass(op.state)}>{OP_STATE_LABELS[op.state]}</span>
        {op.attempts > 0 && op.state !== "done" && (
          <span className="person-meta">
            {op.attempts === 1 ? "1 attempt" : `${op.attempts} attempts`}
          </span>
        )}
        {link && <ExternalLink href={link.href}>{link.text}</ExternalLink>}
      </div>
      {line && (
        <p className={op.state === "failed" ? "op-line op-error" : "op-line"} role="status">
          {line}
        </p>
      )}
      {(canRetry(op) || canCancel(op)) && (
        <div className="op-actions">
          {canRetry(op) && (
            <button
              className="btn btn-small"
              aria-label={`Retry now: ${op.label}`}
              onClick={() => props.onRetry(op.id)}
            >
              Retry now
            </button>
          )}
          {canCancel(op) && (
            <button
              className="btn btn-small btn-ghost"
              aria-label={`Cancel: ${op.label}`}
              onClick={() => props.onCancel(op.id)}
            >
              Cancel
            </button>
          )}
        </div>
      )}
    </li>
  );
}

/** A project that publishes nowhere: the meeting is approved and kept on this computer. */
function ApprovalSection(props: {
  approval: LocalApproval;
  /** What the last press of Approve did. */
  result: ApproveResult | null;
  disabled: boolean;
  onApprove: () => void;
}) {
  const { approvedUnixMs, changed, folder, disconnected } = props.approval;
  const names = disconnected.map((t) => OP_TARGET_LABELS[t]).join(", ");
  const approved = approvedUnixMs !== null;
  return (
    <>
      <div className="publish-head">
        <h3 className="sub-head tight">Approval</h3>
        {approved && !changed && <span className="chip">Approved</span>}
        {changed && <span className="badge badge-job-queued">Changed since approval</span>}
      </div>
      {disconnected.length > 0 ? (
        <p className="notice notice-warn" role="status">
          {names} {disconnected.length === 1 ? "is" : "are"} not connected, so this meeting cannot
          be published there. Connect in Project settings &gt; Integrations.
        </p>
      ) : (
        <p className="section-hint">This project publishes nowhere.</p>
      )}
      <p className="section-hint">
        Approving saves the report on this computer and adds the meeting to the project knowledge
        base. Nothing is sent.
      </p>
      <p className="section-hint">
        {folder
          ? `A copy of the approved files goes to ${folder}. Existing files are never overwritten.`
          : "To also get a copy in a folder of your own, choose a local export folder in the project settings."}
      </p>
      {changed && (
        <p className="notice notice-warn" role="status">
          The knowledge base still has the approved version. Approve again to replace it.
        </p>
      )}
      {props.result?.copiedTo && (
        <p className="notice" role="status">
          Copied to {props.result.copiedTo}
        </p>
      )}
      {props.result?.folderProblem && (
        <p className="error" role="alert">
          Approved, but not copied to the folder: {props.result.folderProblem}
        </p>
      )}
      <div className="actions publish-actions">
        <button className="btn btn-record" disabled={props.disabled} onClick={props.onApprove}>
          {approved ? "Approve again" : "Approve"}
        </button>
      </div>
    </>
  );
}

/**
 * Single combined block listing enabled integrations that are not connected yet (N-15).
 */
function NotConnectedBlock(props: { notConnected?: PublishTargetName[] }) {
  const line = notConnectedLine(props.notConnected);
  if (!line) return null;
  return (
    <p className="notice" role="status" aria-label="Not connected integrations">
      {line}
    </p>
  );
}

/**
 * The change of `topics.yaml` the commit made. Where a colleague changed the same topic, the rule
 * is last write wins per topic: this meeting's version was kept, and both versions are shown so
 * the difference is not lost.
 */
function TopicsDiff(props: { ops: OutboxOp[]; topics: Topic[] }) {
  const commit = committedOp(props.ops);
  if (!commit) return null;
  const rows = conflictRows(commit.result, props.topics);
  const summary = topicsSummary(commit.result);
  if (!summary && rows.length === 0) return null;
  return (
    <div className="topics-diff">
      <h4 className="sub-head tight">topics.yaml</h4>
      {summary && <p className="section-hint">Changed in the commit: {summary}.</p>}
      {rows.length > 0 && (
        <>
          <p className="notice notice-warn" role="status">
            {rows.length === 1
              ? "1 topic was also changed by someone else since your last pull."
              : `${rows.length} topics were also changed by someone else since your last pull.`}{" "}
            The last write wins per topic: your version was kept.
          </p>
          <ul className="conflicts" aria-label="Topic conflicts">
            {rows.map((r) => (
              <li key={r.id} className="conflict" aria-label={`Conflict in topic ${r.id}`}>
                <p className="conflict-id">
                  Topic {r.id}
                  {!r.partial &&
                    topicDifference(r.theirs, r.ours).map((d) => (
                      <span key={d} className="badge badge-job-queued">
                        {d} differs
                      </span>
                    ))}
                </p>
                {r.partial ? (
                  <p className="diff diff-add">+ {topicLine(r.ours)}</p>
                ) : (
                  <>
                    <p className="diff diff-del">
                      <span className="diff-label">On the remote (replaced)</span>
                      {"− "}
                      {topicLine(r.theirs)}
                    </p>
                    <p className="diff diff-add">
                      <span className="diff-label">Yours (kept)</span>
                      {"+ "}
                      {topicLine(r.ours)}
                    </p>
                  </>
                )}
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  );
}

/** The warning before the first publication to a public repository. It has to be confirmed. */
export function PublicRepoDialog(props: {
  visibility: string;
  repo: string | null;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const [understood, setUnderstood] = useState(false);
  const name = props.repo ?? "this repository";
  // In the body, not in the panel: a panel clips what is inside it to its chamfered outline.
  return createPortal(
    <Modal title="Publish to a public repository?" onClose={props.onCancel} wide>
      <p className="modal-text modal-strong">{repoWarning(props.visibility, props.repo)}</p>
      <p className="modal-text">
        The report, the transcript and the screenshots become readable by anyone and stay in the
        history of the repository, even if you delete them later. Issues and Discord messages notify
        the people they mention and cannot be unsent. If the meeting was not meant for the public,
        cancel and publish to a private repository.
      </p>
      <label className="check">
        <input
          type="checkbox"
          checked={understood}
          onChange={(e) => setUnderstood(e.target.checked)}
        />
        <span>I understand that {name} is public and I want to publish to it.</span>
      </label>
      <p className="modal-text">
        This is asked once for this repository. It is remembered until you remove the repository.
      </p>
      <div className="actions">
        <button className="btn btn-ghost" autoFocus onClick={props.onCancel}>
          Cancel
        </button>
        <button
          className="btn btn-record"
          disabled={!understood || props.busy}
          onClick={props.onConfirm}
        >
          Publish to a public repository
        </button>
      </div>
    </Modal>,
    document.body,
  );
}
