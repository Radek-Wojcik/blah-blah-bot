import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { keepTopics, plural, recentDone, statusLine, updateFailed } from "../briefing";
import { BackButton } from "../components/BackButton";
import {
  BriefingTaskRow,
  CollapsibleDoneList,
  CycleIssueRow,
  isSafeHttpUrl,
  loadDismissedTasks,
  saveDismissedTasks,
  sortTasksByUrgency,
  TASKS_INITIAL_LIMIT,
  taskDismissKey,
  tasksSummaryLine,
  TopicList,
} from "../components/BriefingPanels";
import { isInboxCycle } from "../cycles";
import { formatDateTimeUtc, formatDuration } from "../format";
import { type StepId, stepForError } from "../first-run";
import { errorMessage, useCycleFacts, useMeetings, useRecordingState } from "../hooks";
import type { Briefing, CycleDetails, MeetingSummary } from "../ipc/types";
import type { ContinueTarget } from "../navigation";
import {
  canProcess,
  canShowContinueButton,
  isMeetingPublished,
  jobNeedsAbortPrompt,
  isContinuationGapLong,
  jobStateLabel,
} from "../processing";
import {
  DECIDE_STATUS_TAG,
  DECIDE_STATUS_TITLE,
  needsStatusDecision,
  taskCounts,
  tasksAsOf,
} from "../publish";
import { ExternalLink } from "./ExternalLink";
import { ImportMeetingModal } from "./ImportMeetingModal";
import { Modal } from "./Modal";
import { ProjectSettingsModal } from "./ProjectSettingsModal";

export { isSafeHttpUrl };

export type MeetingWithCycle = MeetingSummary;

const MEETINGS_PAGE_SIZE = 10;

const REPROCESS_BUTTON_TITLE =
  "Analyze this meeting again to regenerate tasks, sections, and the report without overwriting your manual edits.";

function ReprocessConfirmModal({
  headline,
  onCancel,
  onConfirm,
}: {
  headline: string;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return (
    <Modal title="Reprocess meeting?" onClose={onCancel}>
      <p className="section-hint">
        Reprocess <strong>{headline}</strong>?
      </p>
      <ul className="section-hint" style={{ margin: "0 0 12px", paddingLeft: "1.25rem" }}>
        <li>
          <strong>What it does:</strong> analyzes the meeting again (from the recording if still on
          disk, otherwise from the saved transcript) and regenerates the tasks, sections, and
          report.
        </li>
        <li>
          <strong>When to use it:</strong> after changing the template or settings, fixing speakers,
          or if the previous result was poor.
        </li>
        <li>
          <strong>What is kept:</strong> your manual edits to the draft or report are not
          overwritten (the new result is saved next to them to review), and anything already
          published stays published.
        </li>
      </ul>
      <div className="actions">
        <button type="button" className="btn btn-small btn-ghost" onClick={onCancel}>
          Cancel
        </button>
        <button type="button" className="btn btn-small btn-stop" onClick={onConfirm}>
          Reprocess
        </button>
      </div>
    </Modal>
  );
}

/**
 * Resolve each meeting's `cycleId` from `MeetingSummary.cycleId` when provided, falling back to
 * draft/voice metadata or session-local import records when older backends omit it.
 */
export function useMeetingCycles(
  meetings: MeetingSummary[],
  localImported?: ReadonlyMap<string, string>,
): { cycleMap: Record<string, string | null>; resolved: boolean } {
  const backend = useBackend();
  const [fallbackMap, setFallbackMap] = useState<Record<string, string | null>>({});
  const [resolvedIdsKey, setResolvedIdsKey] = useState("");

  const unresolvedIds = useMemo(
    () =>
      meetings.filter((m) => !localImported?.has(m.id) && m.cycleId === undefined).map((m) => m.id),
    [meetings, localImported],
  );

  const key = unresolvedIds.join(",");

  useEffect(() => {
    if (unresolvedIds.length === 0) return;
    let cancelled = false;
    void Promise.all(
      unresolvedIds.map(async (id): Promise<[string, string | null]> => {
        try {
          const d = await backend.getDraft(id);
          return [id, d.draft.cycle || null];
        } catch {
          // Draft may not exist yet for queued or standalone meetings.
        }
        try {
          const v = await backend.getMeetingVoices(id);
          const cid = v.participants.find((p) => p.cycleId)?.cycleId ?? null;
          return [id, cid];
        } catch {
          return [id, null];
        }
      }),
    ).then((entries) => {
      if (cancelled) return;
      setFallbackMap(Object.fromEntries(entries));
      setResolvedIdsKey(key);
    });
    return () => {
      cancelled = true;
    };
  }, [backend, key, unresolvedIds]);

  const cycleMap = useMemo(() => {
    const out: Record<string, string | null> = {};
    for (const m of meetings) {
      if (localImported?.has(m.id)) {
        out[m.id] = localImported.get(m.id) ?? null;
        continue;
      }
      if (m.cycleId !== undefined) {
        out[m.id] = m.cycleId;
        continue;
      }
      out[m.id] = fallbackMap[m.id] ?? null;
    }
    return out;
  }, [meetings, localImported, fallbackMap]);

  const resolved = unresolvedIds.length === 0 || resolvedIdsKey === key;
  return { cycleMap, resolved };
}

function MeetingBadges({ meeting }: { meeting: MeetingSummary }) {
  const stateLabel =
    meeting.state === "stopped"
      ? null
      : {
          recording: "Recording",
          recoverable: "Needs recovery",
          recovered: "Recovered",
        }[meeting.state];
  return (
    <>
      {stateLabel && <span className={`badge badge-${meeting.state}`}>{stateLabel}</span>}
      {meeting.job && (
        <span className={`badge badge-job-${meeting.job}`}>{jobStateLabel(meeting.job)}</span>
      )}
      {isMeetingPublished(meeting) && <span className="badge badge-job-done">Published</span>}
      {meeting.needsReprocess && (
        <span
          className="badge badge-warn"
          title="New continued audio was added to this meeting. Reprocess to update the transcript and report."
        >
          Needs reprocess
        </span>
      )}
      {meeting.speakersConfirmationNeeded && (
        <span
          className="badge badge-warn"
          title="Automatic publishing is waiting because some speakers are not confirmed above the recognition threshold. Open Speakers to confirm them."
        >
          <span aria-hidden="true">&#9888;</span> Action needed: confirm speakers
        </span>
      )}
      {needsStatusDecision(meeting) && (
        <span className="badge badge-warn" title={DECIDE_STATUS_TITLE}>
          <span aria-hidden="true">&#9888;</span> {DECIDE_STATUS_TAG}
        </span>
      )}
      {meeting.audioWarning && (
        <span className="badge badge-warn" title={meeting.audioWarning} role="status">
          Low app audio
        </span>
      )}
      {meeting.skipTasks && (
        <span className="badge" title="Tasks are not created or published for this recording.">
          No tasks
        </span>
      )}
    </>
  );
}

/** Shared meeting card/row used in ProjectDetailView and standalone meetings in ProjectsView. */
export function MeetingRowCard(props: {
  meeting: MeetingSummary;
  recordingMeetingId: string | null;
  isLatestInProject?: boolean;
  onOpen: (meetingId: string) => void;
  onProcess: (meetingId: string) => void;
  onRequestReprocess?: (meeting: MeetingSummary) => void;
  onContinue?: (meeting: MeetingSummary) => void;
  onRecover: (meetingId: string) => void;
  onDelete: (meetingId: string) => void;
}) {
  const {
    meeting: m,
    recordingMeetingId,
    isLatestInProject = false,
    onOpen,
    onProcess,
    onRequestReprocess,
    onContinue,
    onRecover,
    onDelete,
  } = props;
  const [confirmReprocess, setConfirmReprocess] = useState(false);
  const headline = m.shortTitle?.trim() || m.title;
  const showSubtitle = Boolean(m.shortTitle?.trim() && m.shortTitle.trim() !== m.title);
  const safeUrl = isSafeHttpUrl(m.reportUrl) ? m.reportUrl : null;
  const isReprocess = m.job === "done";
  const canProcessMeeting = canProcess(m, recordingMeetingId);
  const hideReprocess = isReprocess && !canProcessMeeting;
  const showContinue = Boolean(onContinue) && canShowContinueButton(m, isLatestInProject);
  const anotherRecordingRuns = recordingMeetingId !== null;

  return (
    <li className="cycle-row">
      <div className="cycle-main">
        <span className="cycle-name">
          <button
            type="button"
            className="seg-text"
            style={{ fontWeight: 700, textAlign: "left" }}
            onClick={() => onOpen(m.id)}
          >
            {headline}
          </button>{" "}
          <MeetingBadges meeting={m} />
        </span>
        <span className="person-meta">
          {formatDateTimeUtc(m.startedUnixMs)} UTC
          {m.durationMs !== null && ` · ${formatDuration(m.durationMs)}`}
          {` · ${plural(m.trackCount, "track", "tracks")}`}
          {m.screenshotCount > 0 && ` · ${plural(m.screenshotCount, "slide/shot", "slides/shots")}`}
          {showSubtitle && ` · ${m.title}`}
        </span>
      </div>

      <div className="card-actions" style={{ marginTop: 0 }}>
        {safeUrl && (
          <ExternalLink
            className="btn btn-small"
            href={safeUrl}
            onClick={(e) => e.stopPropagation()}
          >
            View on GitHub
          </ExternalLink>
        )}
        <button className="btn btn-small" type="button" onClick={() => onOpen(m.id)}>
          Open
        </button>
        {showContinue && (
          <button
            className="btn btn-small"
            type="button"
            disabled={anotherRecordingRuns}
            title="Continue recording into this meeting"
            aria-label="Continue recording into this meeting"
            onClick={() => onContinue?.(m)}
          >
            <span aria-hidden="true">&#9654;</span> Continue
          </button>
        )}
        {m.state === "recoverable" && (
          <button className="btn btn-small btn-stop" type="button" onClick={() => onRecover(m.id)}>
            Recover
          </button>
        )}
        {!hideReprocess && (
          <button
            className="btn btn-small btn-stop"
            type="button"
            disabled={!canProcessMeeting}
            title={isReprocess ? REPROCESS_BUTTON_TITLE : undefined}
            onClick={() => {
              if (isReprocess) {
                if (onRequestReprocess) onRequestReprocess(m);
                else setConfirmReprocess(true);
              } else {
                onProcess(m.id);
              }
            }}
          >
            {isReprocess ? "Reprocess" : "Process"}
          </button>
        )}
        <button className="btn btn-small btn-ghost" type="button" onClick={() => onDelete(m.id)}>
          Delete
        </button>
      </div>
      {confirmReprocess && (
        <ReprocessConfirmModal
          headline={headline}
          onCancel={() => setConfirmReprocess(false)}
          onConfirm={() => {
            setConfirmReprocess(false);
            onProcess(m.id);
          }}
        />
      )}
    </li>
  );
}

export interface ProjectDetailViewProps {
  cycleId: string;
  onBack: () => void;
  onOpenMeeting: (meetingId: string) => void;
  onOpenKnowledge?: (cycleId: string) => void;
  onOpenAsk?: (cycleId: string) => void;
  onContinueMeeting?: (target: ContinueTarget) => void;
  onOpenSetup?: (step?: StepId, reason?: string | null) => void;
}

/** Project workspace showing upcoming discussion topics, tasks, and project meetings. */
export function ProjectDetailView({
  cycleId,
  onBack,
  onOpenMeeting,
  onOpenKnowledge,
  onOpenAsk,
  onContinueMeeting,
  onOpenSetup,
}: ProjectDetailViewProps) {
  const backend = useBackend();
  const { meetings, reload: reloadMeetings } = useMeetings();
  const { tasks, reload: reloadTasks } = useCycleFacts(cycleId);
  const recording = useRecordingState();

  const [details, setDetails] = useState<CycleDetails | null>(null);
  const [briefing, setBriefing] = useState<Briefing | null>(null);
  const [refreshing, setRefreshing] = useState(true);
  const [showAllTasks, setShowAllTasks] = useState(false);
  // The Inbox has no GitHub link and no "What to discuss next": only the owner's tasks.
  const isInbox = isInboxCycle(cycleId);
  const [syncingIssues, setSyncingIssues] = useState(false);
  const [issueSyncNote, setIssueSyncNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [reprocessTarget, setReprocessTarget] = useState<MeetingSummary | null>(null);
  const [continuePrompt, setContinuePrompt] = useState<{
    meeting: MeetingSummary;
    step: "abort" | "gap";
    abortProcessing: boolean;
  } | null>(null);
  const [importedMap, setImportedMap] = useState<Map<string, string>>(() => new Map());
  const [visibleMeetingsCount, setVisibleMeetingsCount] = useState(MEETINGS_PAGE_SIZE);
  const [dismissedTasks, setDismissedTasks] = useState<Set<string>>(() =>
    loadDismissedTasks(cycleId),
  );

  const { cycleMap } = useMeetingCycles(meetings, importedMap);

  const [prevCycleId, setPrevCycleId] = useState(cycleId);
  if (prevCycleId !== cycleId) {
    setPrevCycleId(cycleId);
    setVisibleMeetingsCount(MEETINGS_PAGE_SIZE);
    setDismissedTasks(loadDismissedTasks(cycleId));
  }

  const loadCycleDetails = useCallback(() => {
    void backend
      .getCycle(cycleId)
      .then(setDetails)
      .catch((e) => setError(errorMessage(e)));
  }, [backend, cycleId]);

  // Every briefing request takes a number; only the newest one may write the state, so a slow
  // older answer never overwrites a newer one (mount pull, manual reload, `cycles-changed`).
  const requestSeq = useRef(0);

  const loadBriefing = useCallback(
    (forcePull: boolean, preserveError = false) => {
      const seq = ++requestSeq.current;
      const current = () => seq === requestSeq.current;
      if (!preserveError) setError(null);
      setRefreshing(true);
      const run = forcePull
        ? backend.getBriefing(cycleId, true)
        : backend.getBriefing(cycleId, false).then((cached) => {
            if (current()) setBriefing(cached);
            return backend.getBriefing(cycleId, true);
          });
      void run
        .then((fresh) => {
          if (current()) setBriefing((shown) => keepTopics(shown, fresh));
        })
        .catch((e) => {
          if (current()) setError(errorMessage(e));
        })
        .finally(() => {
          if (current()) setRefreshing(false);
        });
    },
    [backend, cycleId],
  );

  useEffect(() => {
    loadCycleDetails();
    const seq = ++requestSeq.current;
    const current = () => seq === requestSeq.current;
    void backend
      .getBriefing(cycleId, false)
      .then((cached) => {
        if (current()) setBriefing(cached);
        return backend.getBriefing(cycleId, true);
      })
      .then((fresh) => {
        if (current()) setBriefing((shown) => keepTopics(shown, fresh));
      })
      .catch((e) => {
        if (current()) setError(errorMessage(e));
      })
      .finally(() => {
        if (current()) setRefreshing(false);
      });
    return () => {
      requestSeq.current += 1;
    };
  }, [backend, cycleId, loadCycleDetails]);

  useEffect(() => {
    let cancelled = false;
    let unsub: (() => void) | null = null;
    void backend
      .onCyclesChanged(() => {
        if (cancelled) return;
        const seq = ++requestSeq.current;
        void backend
          .getBriefing(cycleId, false)
          .then((fresh) => {
            if (seq !== requestSeq.current) return;
            setBriefing(fresh);
            setError(null);
          })
          .catch((e) => {
            if (seq === requestSeq.current) setError(errorMessage(e));
          })
          .finally(() => {
            // It superseded any older request, which can no longer clear the spinner.
            if (seq === requestSeq.current) setRefreshing(false);
          });
      })
      .then((u) => {
        if (cancelled) u();
        else unsub = u;
      });
    return () => {
      cancelled = true;
      unsub?.();
    };
  }, [backend, cycleId]);

  const projectMeetings = useMemo(
    () =>
      meetings
        .filter((m) => cycleMap[m.id] === cycleId)
        .sort((a, b) => b.startedUnixMs - a.startedUnixMs),
    [meetings, cycleMap, cycleId],
  );
  const visibleMeetings = projectMeetings.slice(0, visibleMeetingsCount);
  const remainingMeetings = Math.max(0, projectMeetings.length - visibleMeetings.length);

  const removeTaskFromList = useCallback(
    (dismissKey: string) => {
      setDismissedTasks((prev) => {
        const next = new Set(prev);
        next.add(dismissKey);
        saveDismissedTasks(cycleId, next);
        return next;
      });
    },
    [cycleId],
  );

  const restoreRemovedTasks = useCallback(() => {
    const empty = new Set<string>();
    setDismissedTasks(empty);
    saveDismissedTasks(cycleId, empty);
  }, [cycleId]);

  const sortedTasks = useMemo(
    () =>
      (briefing ? sortTasksByUrgency(briefing) : []).filter(
        (item) => !dismissedTasks.has(taskDismissKey(item.task)),
      ),
    [briefing, dismissedTasks],
  );
  const overdueTasksCount = useMemo(
    () => sortedTasks.filter((item) => item.task.overdue).length,
    [sortedTasks],
  );
  const topTasks = sortedTasks.slice(0, TASKS_INITIAL_LIMIT);
  const extraTasks = sortedTasks.slice(TASKS_INITIAL_LIMIT);

  const visibleDoneBriefingTasks = useMemo(
    () => recentDone(briefing, dismissedTasks),
    [briefing, dismissedTasks],
  );

  const visibleOpenIssues = useMemo(
    () => (tasks ? tasks.open.filter((t) => !dismissedTasks.has(`#${t.number}`)) : []),
    [tasks, dismissedTasks],
  );
  const topOpenIssues = visibleOpenIssues.slice(0, TASKS_INITIAL_LIMIT);
  const extraOpenIssues = visibleOpenIssues.slice(TASKS_INITIAL_LIMIT);

  const visibleDoneIssues = useMemo(
    () => (tasks ? tasks.done.filter((t) => !dismissedTasks.has(`#${t.number}`)) : []),
    [tasks, dismissedTasks],
  );

  const status = briefing ? statusLine(briefing, refreshing) : null;

  const toggleTaskDone = useCallback(
    (taskKey: string, nextDone: boolean) => {
      setError(null);
      let hadError = false;
      void backend
        .setTaskDone(cycleId, taskKey, nextDone)
        .catch((e) => {
          hadError = true;
          setError(errorMessage(e));
        })
        .finally(() => {
          loadBriefing(false, hadError);
          reloadTasks();
        });
    },
    [backend, cycleId, loadBriefing, reloadTasks],
  );

  const toggleTopicAddressed = useCallback(
    (topicId: string, addressed: boolean) => {
      setError(null);
      let hadError = false;
      void backend
        .setTopicAddressed(cycleId, topicId, addressed)
        .catch((e) => {
          hadError = true;
          setError(errorMessage(e));
        })
        .finally(() => {
          loadBriefing(false, hadError);
        });
    },
    [backend, cycleId, loadBriefing],
  );

  const actOnMeeting = (p: Promise<unknown>) => {
    setError(null);
    void p.then(reloadMeetings).catch((e) => setError(errorMessage(e)));
  };

  const processMeeting = (id: string) => {
    setError(null);
    void backend
      .processMeeting(id)
      .then(reloadMeetings)
      .catch((e) => {
        const step = stepForError(e);
        if (step && onOpenSetup) onOpenSetup(step, errorMessage(e));
        else setError(errorMessage(e));
      });
  };

  const handleSyncIssues = async () => {
    if (!details?.repoId) return;
    setError(null);
    setIssueSyncNote(null);
    setSyncingIssues(true);
    try {
      const r = await backend.pullCycleRepo(details.repoId);
      if (r.outcome === "failed") {
        setError(r.error ?? "Could not sync GitHub issues.");
      } else {
        setIssueSyncNote("GitHub issues synced.");
      }
      reloadTasks();
      loadBriefing(false);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSyncingIssues(false);
    }
  };

  const briefingTaskLists = (
    <>
      {!briefing && !error && <p className="empty">Loading tasks…</p>}

      {briefing && sortedTasks.length === 0 && (
        <p className="empty">No open tasks for this project.</p>
      )}

      {briefing && topTasks.length > 0 && (
        <ol className="cycle-rows" aria-label="Open tasks">
          {topTasks.map((item, i) => (
            <BriefingTaskRow
              key={item.task.id}
              item={item}
              index={i + 1}
              today={briefing.today}
              onToggleDone={toggleTaskDone}
              onRemove={removeTaskFromList}
            />
          ))}
        </ol>
      )}

      {briefing && extraTasks.length > 0 && (
        <details className="brief-done">
          <summary>
            Show {extraTasks.length} more {extraTasks.length === 1 ? "task" : "tasks"}
          </summary>
          <ol className="cycle-rows" start={TASKS_INITIAL_LIMIT + 1} aria-label="More tasks">
            {extraTasks.map((item, i) => (
              <BriefingTaskRow
                key={item.task.id}
                item={item}
                index={TASKS_INITIAL_LIMIT + i + 1}
                today={briefing.today}
                onToggleDone={toggleTaskDone}
                onRemove={removeTaskFromList}
              />
            ))}
          </ol>
        </details>
      )}

      {briefing && (
        <CollapsibleDoneList
          resetKey={cycleId}
          items={visibleDoneBriefingTasks}
          ariaLabel="Done tasks"
          renderItem={(t, idx) => (
            <BriefingTaskRow
              key={t.id}
              item={{ task: t, assignee: "Completed" }}
              index={idx}
              today={briefing.today}
              done
              onToggleDone={toggleTaskDone}
              onRemove={removeTaskFromList}
            />
          )}
        />
      )}
    </>
  );

  const title = details?.cycle.name ?? briefing?.cycleName ?? "Project";

  return (
    <>
      <div className="page-head">
        <div className="page-head-start">
          <BackButton label="Back to projects" onClick={onBack} />
          <h2 title={`Project ID: ${cycleId}`}>
            <span className="glitch" data-text={title}>
              {title}
            </span>
          </h2>
        </div>
        <span className="head-actions">
          {onOpenKnowledge && (
            <button
              type="button"
              className="btn btn-small"
              onClick={() => onOpenKnowledge(cycleId)}
            >
              Knowledge
            </button>
          )}
          {onOpenAsk && (
            <button type="button" className="btn btn-small" onClick={() => onOpenAsk(cycleId)}>
              Ask
            </button>
          )}
          <button
            type="button"
            className="btn btn-small"
            aria-label="Project settings"
            onClick={() => setSettingsOpen(true)}
          >
            ⚙ Settings
          </button>
          <button
            type="button"
            className="btn btn-small btn-record"
            onClick={() => setImportOpen(true)}
          >
            + Add meeting
          </button>
        </span>
      </div>

      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}

      <div className={isInbox ? "project-top-grid project-top-grid-single" : "project-top-grid"}>
        {!isInbox && (
          <section className="panel" aria-label="What to discuss next">
            <div className="panel-body">
              <div className="publish-head">
                <h3 className="sub-head">What to discuss next</h3>
                {briefing?.offline && <span className="badge badge-job-failed">Offline</span>}
                <button
                  type="button"
                  className="btn btn-small"
                  disabled={refreshing}
                  onClick={() => loadBriefing(true)}
                >
                  {refreshing ? "Refreshing…" : "Refresh"}
                </button>
              </div>

              {status && (
                <p
                  className={status.tone === "stale" ? "brief-status brief-stale" : "brief-status"}
                  role="status"
                >
                  {status.text}
                </p>
              )}

              {briefing?.warnings && briefing.warnings.length > 0 && (
                <ul className="brief-warnings" aria-label="Briefing warnings">
                  {briefing.warnings.map((w) => (
                    <li key={w}>{w}</li>
                  ))}
                </ul>
              )}

              {!briefing && !error && <p className="empty">Loading project briefing…</p>}

              {briefing && (
                <TopicList
                  topics={briefing.topics}
                  offline={updateFailed(briefing)}
                  onToggleAddressed={toggleTopicAddressed}
                />
              )}
            </div>
          </section>
        )}

        <section className="panel" aria-label="Tasks">
          <div className="panel-body">
            <div className="publish-head">
              <h3 className="sub-head">Tasks</h3>
              {briefing && (
                <span className="chip">
                  {tasksSummaryLine(sortedTasks.length, overdueTasksCount)}
                </span>
              )}
              <span className="head-actions">
                {!isInbox && (
                  <button
                    type="button"
                    className="btn btn-small btn-ghost"
                    aria-pressed={showAllTasks}
                    onClick={() => setShowAllTasks((v) => !v)}
                  >
                    {showAllTasks ? "Urgent briefing" : "All tasks"}
                  </button>
                )}
                {!isInbox &&
                  tasks &&
                  (!tasks.repo ? (
                    <button
                      type="button"
                      className="btn btn-small"
                      onClick={() => setSettingsOpen(true)}
                    >
                      Connect GitHub…
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn btn-small"
                      disabled={syncingIssues || !details?.repoId}
                      onClick={() => void handleSyncIssues()}
                    >
                      {syncingIssues ? "Syncing…" : "Sync GitHub issues"}
                    </button>
                  ))}
              </span>
            </div>

            {issueSyncNote && (
              <p className="brief-status" role="status">
                {issueSyncNote}
              </p>
            )}

            {dismissedTasks.size > 0 && (
              <p className="brief-status">
                {plural(dismissedTasks.size, "task", "tasks")} hidden from list.{" "}
                <button type="button" className="link-btn" onClick={restoreRemovedTasks}>
                  Restore
                </button>
              </p>
            )}

            {isInbox && (
              <p className="brief-status" role="status">
                Only the tasks assigned to you are listed here.
              </p>
            )}

            {showAllTasks && !isInbox ? (
              !tasks ? (
                <p className="empty">Loading GitHub issues…</p>
              ) : !tasks.repo ? (
                <>
                  <p className="brief-status" role="status">
                    Not linked to GitHub: these are the tasks of the meetings on this computer. Link
                    a repository in Project Settings → Integrations to turn them into GitHub issues.
                  </p>
                  {briefingTaskLists}
                </>
              ) : (
                <>
                  <p className="brief-status" role="status">
                    {tasks.repo} · {taskCounts(tasks)}. {tasksAsOf(tasks)}
                  </p>
                  {visibleOpenIssues.length === 0 && visibleDoneIssues.length === 0 && (
                    <p className="empty">
                      No GitHub issues yet. Issues appear here after a meeting is published.
                    </p>
                  )}
                  {topOpenIssues.length > 0 && (
                    <ol className="cycle-rows" aria-label="Open GitHub issues">
                      {topOpenIssues.map((t, i) => (
                        <CycleIssueRow
                          key={t.number}
                          task={t}
                          index={i + 1}
                          done={false}
                          onToggleDone={toggleTaskDone}
                          onRemove={removeTaskFromList}
                        />
                      ))}
                    </ol>
                  )}
                  {extraOpenIssues.length > 0 && (
                    <details className="brief-done">
                      <summary>
                        Show {extraOpenIssues.length} more{" "}
                        {extraOpenIssues.length === 1 ? "task" : "tasks"}
                      </summary>
                      <ol
                        className="cycle-rows"
                        start={TASKS_INITIAL_LIMIT + 1}
                        aria-label="More GitHub issues"
                      >
                        {extraOpenIssues.map((t, i) => (
                          <CycleIssueRow
                            key={t.number}
                            task={t}
                            index={TASKS_INITIAL_LIMIT + i + 1}
                            done={false}
                            onToggleDone={toggleTaskDone}
                            onRemove={removeTaskFromList}
                          />
                        ))}
                      </ol>
                    </details>
                  )}
                  <CollapsibleDoneList
                    resetKey={cycleId}
                    items={visibleDoneIssues}
                    ariaLabel="Done GitHub issues"
                    isArchived={(t) => t.archived}
                    archivedAriaLabel="Archived GitHub issues"
                    renderItem={(t, idx) => (
                      <CycleIssueRow
                        key={t.number}
                        task={t}
                        index={idx}
                        done
                        onToggleDone={toggleTaskDone}
                        onRemove={removeTaskFromList}
                      />
                    )}
                  />
                </>
              )
            ) : (
              briefingTaskLists
            )}
          </div>
        </section>
      </div>

      <section aria-label="Project meetings">
        <div className="page-head">
          <h3 className="sub-head">Meetings</h3>
          <span className="chip">{plural(projectMeetings.length, "meeting", "meetings")}</span>
        </div>

        {projectMeetings.length === 0 ? (
          <p className="empty">
            No meetings in this project yet. Record a meeting or click &ldquo;+ Add meeting&rdquo;
            to import an audio or video file.
          </p>
        ) : (
          <>
            <ul className="cycle-rows" aria-label="Meetings list">
              {visibleMeetings.map((m, idx) => (
                <MeetingRowCard
                  key={m.id}
                  meeting={m}
                  recordingMeetingId={
                    recording.status === "recording" ? (recording.meetingId ?? "active") : null
                  }
                  isLatestInProject={idx === 0}
                  onOpen={onOpenMeeting}
                  onProcess={processMeeting}
                  onRequestReprocess={setReprocessTarget}
                  onContinue={
                    onContinueMeeting
                      ? (targetMeeting) => {
                          if (jobNeedsAbortPrompt(targetMeeting.job)) {
                            setContinuePrompt({
                              meeting: targetMeeting,
                              step: "abort",
                              abortProcessing: false,
                            });
                          } else if (isContinuationGapLong(targetMeeting)) {
                            setContinuePrompt({
                              meeting: targetMeeting,
                              step: "gap",
                              abortProcessing: false,
                            });
                          } else {
                            onContinueMeeting({
                              meetingId: targetMeeting.id,
                              title: targetMeeting.shortTitle?.trim() || targetMeeting.title,
                              cycleId,
                              abortProcessing: false,
                            });
                          }
                        }
                      : undefined
                  }
                  onRecover={(id) => actOnMeeting(backend.recoverMeeting(id))}
                  onDelete={(id) => actOnMeeting(backend.deleteMeeting(id))}
                />
              ))}
            </ul>
            {remainingMeetings > 0 && (
              <div className="actions" style={{ marginTop: 8 }}>
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  onClick={() => setVisibleMeetingsCount((n) => n + MEETINGS_PAGE_SIZE)}
                >
                  Show more ({remainingMeetings} remaining)
                </button>
              </div>
            )}
          </>
        )}
      </section>

      {settingsOpen && (
        <ProjectSettingsModal
          cycleId={cycleId}
          onClose={() => setSettingsOpen(false)}
          onSaved={() => {
            loadCycleDetails();
            loadBriefing(false);
            reloadTasks();
          }}
          onDeleted={() => {
            setSettingsOpen(false);
            onBack();
          }}
        />
      )}

      {importOpen && (
        <ImportMeetingModal
          cycleId={cycleId}
          onClose={() => setImportOpen(false)}
          onImported={(imported) => {
            setImportedMap((prev) => {
              const next = new Map(prev);
              next.set(imported.summary.id, cycleId);
              return next;
            });
            setImportOpen(false);
            reloadMeetings();
          }}
        />
      )}

      {reprocessTarget && (
        <ReprocessConfirmModal
          headline={reprocessTarget.shortTitle || reprocessTarget.title}
          onCancel={() => setReprocessTarget(null)}
          onConfirm={() => {
            const id = reprocessTarget.id;
            setReprocessTarget(null);
            processMeeting(id);
          }}
        />
      )}

      {continuePrompt && onContinueMeeting && (
        <Modal
          title={
            continuePrompt.step === "abort"
              ? "Stop processing and continue recording?"
              : "Continue recording into an older meeting?"
          }
          onClose={() => setContinuePrompt(null)}
        >
          <p className="section-hint">
            {continuePrompt.step === "abort" ? (
              <>
                <strong>{continuePrompt.meeting.shortTitle || continuePrompt.meeting.title}</strong>{" "}
                is currently being processed. Stop processing safely and continue recording? The
                combined recording will be processed from the beginning once you stop.
              </>
            ) : (
              <>
                More than 24 hours have passed since{" "}
                <strong>{continuePrompt.meeting.shortTitle || continuePrompt.meeting.title}</strong>{" "}
                ended. Are you sure you want to continue recording into this meeting instead of
                starting a new one?
              </>
            )}
          </p>
          <div className="actions">
            <button
              type="button"
              className="btn btn-small btn-ghost"
              onClick={() => setContinuePrompt(null)}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-small btn-record"
              onClick={() => {
                const { meeting: targetMeeting, step, abortProcessing } = continuePrompt;
                if (step === "abort" && isContinuationGapLong(targetMeeting)) {
                  setContinuePrompt({
                    meeting: targetMeeting,
                    step: "gap",
                    abortProcessing: true,
                  });
                  return;
                }
                setContinuePrompt(null);
                onContinueMeeting({
                  meetingId: targetMeeting.id,
                  title: targetMeeting.shortTitle?.trim() || targetMeeting.title,
                  cycleId,
                  abortProcessing: step === "abort" ? true : abortProcessing,
                });
              }}
            >
              {continuePrompt.step === "abort" ? "Stop and continue" : "Continue anyway"}
            </button>
          </div>
        </Modal>
      )}
    </>
  );
}
