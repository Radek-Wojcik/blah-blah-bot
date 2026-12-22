import { useEffect, useId, useState } from "react";
import { createPortal } from "react-dom";
import { useBackend } from "../backend-context";
import { HelpPopover } from "../components/HelpPopover";
import { parseFormNumber, RangeNumberField } from "../components/RangeNumberField";
import { errorMessage, useQueue } from "../hooks";
import type { JobView, ProcessingSettings, QueueGpuOverride, StageView } from "../ipc/types";
import { jobStateLabel, percent, stageLabel, stageSkipText, stageStatusLabel } from "../processing";
import { Modal } from "./Modal";

const DEFAULT_MAX_UTIL = 40;
const DEFAULT_IDLE_SECONDS = 30;
const FIVE_MINUTES_MS = 5 * 60 * 1000;
const ONE_HOUR_MS = 60 * 60 * 1000;
export const JOB_RETENTION_MS = 7 * 24 * 60 * 60 * 1000;

/** The next local midnight after `nowMs`, in Unix milliseconds. */
export function nextLocalMidnightMs(nowMs = Date.now()): number {
  const d = new Date(nowMs);
  d.setHours(24, 0, 0, 0);
  return d.getTime();
}

/** Local midnight (00:00:00.000) of the day containing `nowMs`. */
export function startOfLocalDayMs(nowMs = Date.now()): number {
  const d = new Date(nowMs);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/** True when a finished or failed job is older than 7 days and expired from the queue. */
export function isExpiredQueueJob(job: JobView, nowMs = Date.now()): boolean {
  if (job.state !== "done" && job.state !== "failed") return false;
  if (job.finishedUnixMs == null) return false;
  return nowMs - job.finishedUnixMs > JOB_RETENTION_MS;
}

/** Current time rounded up to the next 5-minute mark (always strictly in the future). */
export function roundUpToFiveMinutesMs(nowMs = Date.now()): number {
  const remainder = nowMs % FIVE_MINUTES_MS;
  if (remainder === 0) return nowMs + FIVE_MINUTES_MS;
  return nowMs + (FIVE_MINUTES_MS - remainder);
}

/** Quick preset: 1 hour from `nowMs`, aligned to whole minutes. */
export function scheduleInOneHourMs(nowMs = Date.now()): number {
  const d = new Date(nowMs + ONE_HOUR_MS);
  d.setSeconds(0, 0);
  return d.getTime();
}

/** Quick preset: tonight at 22:00 local time (or tomorrow 22:00 if 22:00 has passed). */
export function scheduleTonight22Ms(nowMs = Date.now()): number {
  const d = new Date(nowMs);
  d.setHours(22, 0, 0, 0);
  if (d.getTime() <= nowMs) {
    d.setDate(d.getDate() + 1);
  }
  return d.getTime();
}

/** Quick preset: tomorrow at 08:00 local time. */
export function scheduleTomorrow08Ms(nowMs = Date.now()): number {
  const d = new Date(nowMs);
  d.setDate(d.getDate() + 1);
  d.setHours(8, 0, 0, 0);
  return d.getTime();
}

/** Format a Unix ms timestamp as a local `YYYY-MM-DD` date input value. */
export function toLocalDatePart(unixMs: number): string {
  const d = new Date(unixMs);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

/** Format a Unix ms timestamp as a local 24-hour `HH:MM` time input value. */
export function toLocalTimePart(unixMs: number): string {
  const d = new Date(unixMs);
  const p = (n: number) => String(n).padStart(2, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** Parse local `YYYY-MM-DD` + `HH:MM` (24h) strings into Unix ms, or null if invalid. */
export function parseLocalDateTimeMs(datePart: string, timePart: string): number | null {
  const dm = /^(\d{4})-(\d{2})-(\d{2})$/.exec(datePart);
  const tm = /^(\d{2}):(\d{2})$/.exec(timePart);
  if (!dm || !tm) return null;
  const year = Number(dm[1]);
  const month = Number(dm[2]);
  const day = Number(dm[3]);
  const hour = Number(tm[1]);
  const minute = Number(tm[2]);
  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59) {
    return null;
  }
  const d = new Date(year, month - 1, day, hour, minute, 0, 0);
  if (
    d.getFullYear() !== year ||
    d.getMonth() !== month - 1 ||
    d.getDate() !== day ||
    d.getHours() !== hour ||
    d.getMinutes() !== minute
  ) {
    return null;
  }
  return d.getTime();
}

/** Format remaining ETA seconds into a compact human-readable string like `~4m 20s left`. */
export function formatEta(etaSeconds: number | null | undefined): string | null {
  if (etaSeconds === null || etaSeconds === undefined || !Number.isFinite(etaSeconds)) {
    return null;
  }
  if (etaSeconds < 0) return null;
  const total = Math.round(etaSeconds);
  if (total === 0) return "< 1s left";
  if (total < 60) return `~${total}s left`;
  if (total < 3600) {
    const minutes = Math.floor(total / 60);
    const seconds = total % 60;
    return seconds > 0 ? `~${minutes}m ${seconds}s left` : `~${minutes}m left`;
  }
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  return minutes > 0 ? `~${hours}h ${minutes}m left` : `~${hours}h left`;
}

const SCHEDULED_DATE_FORMATTER = new Intl.DateTimeFormat("en-US", {
  year: "numeric",
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});

export function formatScheduledLabel(unixMs: number): string {
  return SCHEDULED_DATE_FORMATTER.format(unixMs);
}

/** The processing queue: live jobs on the left and temporary GPU overrides on the right. */
export function QueueView(props: { onOpenDraft?: (meetingId: string) => void }) {
  const backend = useBackend();
  const queue = useQueue();
  const [globalSettings, setGlobalSettings] = useState<ProcessingSettings | null>(null);
  const [showFinished, setShowFinished] = useState(false);
  const [confirmClearAll, setConfirmClearAll] = useState(false);
  const [clearingAll, setClearingAll] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void backend
      .getProcessingSettings()
      .then((s) => {
        if (!cancelled) setGlobalSettings(s);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [backend]);

  const act = async (p: Promise<unknown>): Promise<boolean> => {
    setError(null);
    try {
      await p;
      return true;
    } catch (e) {
      setError(errorMessage(e));
      return false;
    }
  };

  // The day is fixed at mount and moves forward at local midnight, so jobs finished before today
  // drop out even when nothing else re-renders the view.
  const [today, setToday] = useState(() => Date.now());
  useEffect(() => {
    const timer = setTimeout(() => setToday(Date.now()), nextLocalMidnightMs(today) - today + 50);
    return () => clearTimeout(timer);
  }, [today]);

  const now = today;
  const allJobs = (queue?.jobs ?? []).filter((j) => !isExpiredQueueJob(j, now));
  const hiddenFinishedCount = allJobs.filter((j) => j.state === "done").length;
  const visibleJobs = showFinished ? allJobs : allJobs.filter((j) => j.state !== "done");
  const clearableJobs = visibleJobs.filter((j) => j.state === "done" || j.state === "failed");
  const showPositionBadge = allJobs.filter((j) => j.queuePosition != null).length >= 2;

  const handleConfirmClearAll = async () => {
    if (clearableJobs.length === 0) {
      setConfirmClearAll(false);
      return;
    }
    setClearingAll(true);
    const ids = clearableJobs.map((j) => j.meetingId);
    await act(Promise.all(ids.map((id) => backend.dismissJob(id))));
    setClearingAll(false);
    // Close on failure too: the error banner is rendered behind the modal otherwise.
    setConfirmClearAll(false);
  };

  return (
    <>
      <div className="page-head">
        <h2>
          <span className="glitch" data-text="Queue">
            Queue
          </span>
        </h2>
        <div className="page-head-controls">
          {showFinished && (
            <button
              type="button"
              className="btn btn-small btn-ghost queue-clear-all"
              disabled={clearableJobs.length === 0 || clearingAll}
              onClick={() => setConfirmClearAll(true)}
            >
              Clear all
            </button>
          )}
          <label className="check queue-show-finished">
            <input
              type="checkbox"
              checked={showFinished}
              onChange={(e) => {
                const next = e.target.checked;
                setShowFinished(next);
                if (!next) setConfirmClearAll(false);
              }}
            />
            Show finished
          </label>
          <span className="chip">{visibleJobs.length} jobs</span>
        </div>
      </div>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      <div className="queue-layout-grid">
        <div>
          {queue && visibleJobs.length === 0 ? (
            <p className="empty">
              {hiddenFinishedCount > 0
                ? 'No active jobs. Turn on "Show finished" to view completed jobs.'
                : "Nothing is queued. Process a meeting from a project or start a recording on the Record page."}
            </p>
          ) : (
            <ul className="jobs" aria-label="Processing jobs">
              {visibleJobs.map((job) => (
                <li key={job.meetingId}>
                  <JobCard
                    job={job}
                    showPositionBadge={showPositionBadge}
                    onOpenDraft={props.onOpenDraft && (() => props.onOpenDraft?.(job.meetingId))}
                    onRetry={() => void act(backend.retryJob(job.meetingId))}
                    onCancel={() => act(backend.cancelJob(job.meetingId))}
                    onPause={() => act(backend.pauseJob(job.meetingId))}
                    onResume={() => act(backend.resumeJob(job.meetingId))}
                    onDismiss={() => void act(backend.dismissJob(job.meetingId))}
                    onForceProcess={() => void act(backend.forceProcess(job.meetingId))}
                    onSchedule={(unixMs) => act(backend.scheduleJob(job.meetingId, unixMs))}
                  />
                </li>
              ))}
            </ul>
          )}
        </div>

        <GpuOverridePanel
          activeOverride={queue?.gpuOverride ?? null}
          defaultMaxUtil={globalSettings?.gpuMaxUtilPercent ?? DEFAULT_MAX_UTIL}
          defaultIdleSeconds={globalSettings?.gpuIdleSeconds ?? DEFAULT_IDLE_SECONDS}
          onApply={(cfg) => act(backend.setQueueGpuOverride(cfg))}
          onReset={() => act(backend.setQueueGpuOverride(null))}
        />
      </div>
      {confirmClearAll && (
        <Modal
          title="Clear finished jobs"
          onClose={() => {
            if (!clearingAll) setConfirmClearAll(false);
          }}
          footer={
            <div className="actions">
              <button
                type="button"
                className="btn btn-small btn-ghost"
                disabled={clearingAll}
                onClick={() => setConfirmClearAll(false)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn btn-small btn-stop"
                disabled={clearingAll}
                onClick={() => void handleConfirmClearAll()}
              >
                {clearingAll ? "Clearing..." : "Clear all"}
              </button>
            </div>
          }
        >
          <p className="modal-text">
            Remove {clearableJobs.length}{" "}
            {clearableJobs.length === 1 ? "finished or failed job" : "finished or failed jobs"} from
            the queue list? Meetings, recordings, and drafts are not deleted.
          </p>
        </Modal>
      )}
    </>
  );
}

function GpuOverridePanel(props: {
  activeOverride: QueueGpuOverride | null;
  defaultMaxUtil: number;
  defaultIdleSeconds: number;
  onApply: (overrideCfg: QueueGpuOverride) => Promise<boolean>;
  onReset: () => Promise<boolean>;
}) {
  const { activeOverride, defaultMaxUtil, defaultIdleSeconds, onApply, onReset } = props;
  const [draft, setDraft] = useState<{ maxUtil: string; idleSec: string } | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [validationError, setValidationError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const maxUtilInputId = useId();
  const idleSecInputId = useId();

  const maxUtilValue =
    draft?.maxUtil ?? String(activeOverride?.gpuMaxUtilPercent ?? defaultMaxUtil);
  const idleSecValue =
    draft?.idleSec ?? String(activeOverride?.gpuIdleSeconds ?? defaultIdleSeconds);

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    setStatus(null);
    setValidationError(null);
    const maxUtil = parseFormNumber(maxUtilValue);
    const idleSec = parseFormNumber(idleSecValue);
    if (!Number.isFinite(maxUtil) || maxUtil < 1 || maxUtil > 100) {
      setValidationError("Max GPU utilization must be between 1% and 100%.");
      return;
    }
    if (!Number.isFinite(idleSec) || idleSec < 0 || idleSec > 3600) {
      setValidationError("Wait for idle seconds must be between 0 and 3600.");
      return;
    }
    setBusy(true);
    void onApply({
      gpuMaxUtilPercent: Math.round(maxUtil),
      gpuIdleSeconds: Math.round(idleSec),
    })
      .then((ok) => {
        if (ok) {
          setDraft(null);
          setStatus("Temporary GPU override applied.");
        }
      })
      .finally(() => setBusy(false));
  };

  const handleReset = () => {
    setStatus(null);
    setValidationError(null);
    setBusy(true);
    void onReset()
      .then((ok) => {
        if (ok) {
          setDraft(null);
          setStatus("Reverted to global GPU settings.");
        }
      })
      .finally(() => setBusy(false));
  };

  return (
    <aside className="panel quiet" aria-label="Queue GPU overrides (temporary)">
      <div className="panel-body">
        <h3 className="card-title">
          Queue GPU overrides (temporary)
          <HelpPopover
            title="Temporary GPU overrides"
            text="Override your GPU guard thresholds just for the current queue without editing global Settings. Useful when you want jobs to start while other apps are using the GPU."
            recommended="Increase max GPU utilization to 75–90% if you only have light desktop apps open."
          />
        </h3>
        <p className="section-hint">
          Applies only to jobs currently in the queue. Automatically reverts to global settings once
          the queue finishes.
        </p>
        <p className="person-meta" style={{ marginBottom: 12 }}>
          {activeOverride
            ? `Override active: ${activeOverride.gpuMaxUtilPercent}% max util · ${activeOverride.gpuIdleSeconds}s idle`
            : `Using global settings: ${defaultMaxUtil}% max util · ${defaultIdleSeconds}s idle`}
        </p>

        <form className="form" onSubmit={handleSubmit}>
          <RangeNumberField
            id={maxUtilInputId}
            label="Max GPU utilization (%)"
            unit="%"
            min={1}
            max={100}
            step={1}
            value={maxUtilValue}
            onChange={(next) =>
              setDraft({
                maxUtil: next,
                idleSec: idleSecValue,
              })
            }
            help={
              <HelpPopover
                title="Max GPU utilization (%)"
                text="Queued jobs wait if GPU usage stays above this percentage."
                recommended="40% when gaming or doing 3D work; 80%+ to prioritize processing."
              />
            }
          />
          <RangeNumberField
            id={idleSecInputId}
            label="Wait for idle (seconds)"
            unit="s"
            min={0}
            sliderMax={60}
            max={3600}
            step={1}
            value={idleSecValue}
            onChange={(next) =>
              setDraft({
                maxUtil: maxUtilValue,
                idleSec: next,
              })
            }
            help={
              <HelpPopover
                title="Wait for idle (seconds)"
                text="How long the GPU must remain below the utilization limit before a job starts."
                recommended="30s for normal use; 5s for fast turnaround."
              />
            }
          />

          {validationError && (
            <p className="error" role="alert">
              {validationError}
            </p>
          )}
          {status && (
            <p className="person-meta" role="status">
              {status}
            </p>
          )}

          <div className="actions">
            <button
              type="button"
              className="btn btn-small btn-ghost"
              disabled={busy}
              onClick={handleReset}
            >
              Reset
            </button>
            <button type="submit" className="btn btn-small" disabled={busy}>
              Apply override
            </button>
          </div>
        </form>

        <p className="section-hint" style={{ marginTop: 14, marginBottom: 0 }}>
          While scheduled or processing jobs are active, your PC stays awake (monitors may still
          turn off).
        </p>
      </div>
    </aside>
  );
}

function JobCard(props: {
  job: JobView;
  showPositionBadge: boolean;
  onRetry: () => void;
  onCancel: () => Promise<boolean>;
  onPause: () => Promise<boolean>;
  onResume: () => Promise<boolean>;
  onDismiss: () => void;
  onForceProcess: () => void;
  onSchedule: (unixMs: number | null) => Promise<boolean>;
  onOpenDraft?: () => void;
}) {
  const { job } = props;
  const pct = percent(job.progress);
  const eta = formatEta(job.etaSeconds);
  const failed = job.stages.some((s) => s.status === "failed");
  const canForce = job.state === "queued" || job.state === "waiting";
  const canSchedule = job.state === "queued" || job.state === "waiting";
  const canPause = job.state === "running";
  const canResume = job.state === "paused";
  const canCancel =
    job.state === "queued" ||
    job.state === "waiting" ||
    job.state === "running" ||
    job.state === "paused";
  const cancelNeedsConfirm = job.state === "running" || job.state === "paused";
  const canDismiss = job.state === "done" || job.state === "failed";
  const showPos = props.showPositionBadge && job.state !== "running" && job.queuePosition != null;
  // `reduce` ran (it was not skipped): there is a draft to open.
  const hasDraft = job.stages.some((s) => s.stage === "reduce" && s.status === "done" && !s.note);

  const [scheduleDraft, setScheduleDraft] = useState<{ date: string; time: string } | null>(null);
  const [scheduleError, setScheduleError] = useState<string | null>(null);
  const [confirmCancel, setConfirmCancel] = useState(false);
  const [actionBusy, setActionBusy] = useState<"pause" | "resume" | "cancel" | null>(null);
  const busy = actionBusy !== null;
  const showCancelModal = confirmCancel && canCancel && cancelNeedsConfirm;

  // The modal must not outlive the cancellable state (e.g. the job finished while it was open):
  // `showCancelModal` is derived during render, so no reset effect is needed.

  const runAction = (kind: "pause" | "resume" | "cancel", p: () => Promise<boolean>) => {
    setActionBusy(kind);
    return p().finally(() => setActionBusy(null));
  };

  // Recomputed on every render so the default never goes stale (e.g. after Clear schedule).
  const effectiveMs = job.scheduledUnixMs ?? roundUpToFiveMinutesMs();
  const datePart = scheduleDraft?.date ?? toLocalDatePart(effectiveMs);
  const timePart = scheduleDraft?.time ?? toLocalTimePart(effectiveMs);

  const applyQuickPreset = (unixMs: number) => {
    setScheduleError(null);
    setScheduleDraft({
      date: toLocalDatePart(unixMs),
      time: toLocalTimePart(unixMs),
    });
  };

  const handleScheduleClick = () => {
    setScheduleError(null);
    if (!datePart || !timePart) {
      setScheduleError("Choose a date and time first.");
      return;
    }
    const unixMs = parseLocalDateTimeMs(datePart, timePart);
    if (unixMs === null || !Number.isFinite(unixMs)) {
      setScheduleError("Invalid schedule date or time.");
      return;
    }
    if (unixMs <= Date.now()) {
      setScheduleError("Scheduled time must be in the future.");
      return;
    }
    void props.onSchedule(unixMs).then((ok) => {
      if (ok) setScheduleDraft(null);
    });
  };

  const handleClearSchedule = () => {
    setScheduleError(null);
    void props.onSchedule(null).then((ok) => {
      if (ok) setScheduleDraft(null);
    });
  };

  return (
    <article className={`panel job job-${job.state}`} aria-label={job.title}>
      <div className="panel-body">
        <div className="job-card-head">
          <h3 className="card-title">
            {job.title}{" "}
            {job.projectName && (
              <>
                <span className="badge badge-project" title={`Project: ${job.projectName}`}>
                  {job.projectName}
                </span>{" "}
              </>
            )}
            <span className={`badge badge-job-${job.state}`}>{jobStateLabel(job.state)}</span>
            {showPos && (
              <>
                {" "}
                <span
                  className="badge badge-queue-pos"
                  title={`Queue position ${job.queuePosition}`}
                  role="img"
                  aria-label={`Queue position ${job.queuePosition}`}
                >
                  #{job.queuePosition}
                </span>
              </>
            )}
          </h3>
          {canDismiss && (
            <button
              type="button"
              className="job-dismiss-btn"
              aria-label="Remove from list"
              title="Remove from list"
              onClick={props.onDismiss}
            >
              ×
            </button>
          )}
        </div>
        <div className="progress-row">
          <div
            className="progress"
            role="progressbar"
            aria-label={`Progress of ${job.title}`}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={pct}
          >
            <span className="progress-fill" style={{ width: `${pct}%` }} />
          </div>
          <span className="progress-pct">{pct}%</span>
          {eta && (
            <span
              className="person-meta"
              title={`ETA for ${job.title}`}
              style={{ whiteSpace: "nowrap" }}
            >
              {eta}
            </span>
          )}
        </div>
        {job.state === "waiting" && job.waitingReason && (
          <p className="waiting">Waiting: {job.waitingReason}</p>
        )}
        {job.state === "paused" && (
          <p className="person-meta" style={{ marginBottom: 10 }}>
            Paused. Completed stages are kept; resuming continues from the next unfinished stage.
          </p>
        )}
        {job.state === "queued" && job.queuePosition != null && job.queuePosition >= 2 && (
          <p className="person-meta" style={{ marginBottom: 10 }}>
            Queued, position {job.queuePosition}
          </p>
        )}
        {job.scheduledUnixMs != null && (
          <p className="person-meta" style={{ marginBottom: 10 }}>
            Scheduled for {formatScheduledLabel(job.scheduledUnixMs)}
          </p>
        )}
        <ol className="stepper" aria-label={`Stages of ${job.title}`}>
          {job.stages.map((s) => (
            <Step key={s.stage} stage={s} />
          ))}
        </ol>

        {canSchedule && (
          <fieldset className="gate-new schedule-start-box" style={{ marginBottom: 12 }}>
            <legend className="schedule-start-legend">Schedule start</legend>
            <div className="field-block">
              <span className="field-label schedule-dt-header">Run at</span>
              <div
                className="schedule-dt-picker"
                role="group"
                aria-label={`Schedule date and time for ${job.title}`}
              >
                <label className="schedule-dt-field">
                  <span className="schedule-dt-field-label">Date</span>
                  <input
                    type="text"
                    inputMode="numeric"
                    autoComplete="off"
                    placeholder="YYYY-MM-DD"
                    maxLength={10}
                    className="schedule-dt-input"
                    aria-label="Schedule date"
                    value={datePart}
                    onChange={(e) => {
                      setScheduleError(null);
                      setScheduleDraft({ date: e.target.value, time: timePart });
                    }}
                  />
                </label>
                <label className="schedule-dt-field">
                  <span className="schedule-dt-field-label">Time (24h)</span>
                  <input
                    type="text"
                    inputMode="numeric"
                    autoComplete="off"
                    placeholder="HH:MM"
                    maxLength={5}
                    className="schedule-dt-input"
                    aria-label="Schedule time (24h)"
                    value={timePart}
                    onChange={(e) => {
                      setScheduleError(null);
                      setScheduleDraft({ date: datePart, time: e.target.value });
                    }}
                  />
                </label>
              </div>
              <div className="schedule-quick-row" role="group" aria-label="Quick schedule presets">
                <button
                  type="button"
                  className="btn btn-small btn-ghost schedule-quick-btn"
                  onClick={() => applyQuickPreset(scheduleInOneHourMs())}
                >
                  In 1 hour
                </button>
                <button
                  type="button"
                  className="btn btn-small btn-ghost schedule-quick-btn"
                  onClick={() => applyQuickPreset(scheduleTonight22Ms())}
                >
                  Tonight 22:00
                </button>
                <button
                  type="button"
                  className="btn btn-small btn-ghost schedule-quick-btn"
                  onClick={() => applyQuickPreset(scheduleTomorrow08Ms())}
                >
                  Tomorrow 08:00
                </button>
              </div>
            </div>
            <small>
              The PC stays awake (monitors may turn off) while scheduled or processing jobs run.
            </small>
            {scheduleError && (
              <p className="error" role="alert">
                {scheduleError}
              </p>
            )}
            <div className="actions">
              {job.scheduledUnixMs != null && (
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  onClick={handleClearSchedule}
                >
                  Clear schedule
                </button>
              )}
              <button
                type="button"
                className="btn btn-small"
                disabled={!datePart || !timePart}
                onClick={handleScheduleClick}
              >
                Schedule
              </button>
            </div>
          </fieldset>
        )}

        <div className="card-actions">
          {hasDraft && props.onOpenDraft && (
            <button
              type="button"
              className="btn btn-small"
              disabled={busy}
              aria-label={`Open the draft of ${job.title}`}
              onClick={props.onOpenDraft}
            >
              Open draft
            </button>
          )}
          {canForce && (
            <span className="field-label-row">
              <button
                type="button"
                className="btn btn-small btn-stop"
                disabled={busy}
                onClick={props.onForceProcess}
              >
                Force process
              </button>
              <HelpPopover
                title="Force process"
                text="Ignores the GPU utilization limit and any scheduled delay once, starting this job immediately. Any currently running job is safely paused and resumes automatically afterwards."
              />
            </span>
          )}
          {canPause && (
            <button
              type="button"
              className="btn btn-small"
              disabled={busy}
              onClick={() => void runAction("pause", props.onPause)}
            >
              {actionBusy === "pause" ? "Pausing..." : "Pause"}
            </button>
          )}
          {canResume && (
            <button
              type="button"
              className="btn btn-small"
              disabled={busy}
              onClick={() => void runAction("resume", props.onResume)}
            >
              {actionBusy === "resume" ? "Resuming..." : "Resume"}
            </button>
          )}
          {failed && (
            <button
              type="button"
              className="btn btn-small btn-stop"
              disabled={busy}
              onClick={props.onRetry}
            >
              Retry
            </button>
          )}
          {canCancel && (
            <button
              type="button"
              className="btn btn-small btn-ghost"
              disabled={busy}
              onClick={() => {
                if (cancelNeedsConfirm) {
                  setConfirmCancel(true);
                } else {
                  void runAction("cancel", props.onCancel);
                }
              }}
            >
              Cancel
            </button>
          )}
        </div>
      </div>
      {/* Portalled: the neon panel clips (clip-path/overflow) fixed descendants to its own box. */}
      {showCancelModal &&
        createPortal(
          <Modal
            title="Cancel processing"
            onClose={() => {
              if (!busy) setConfirmCancel(false);
            }}
            footer={
              <div className="actions">
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  disabled={busy}
                  onClick={() => setConfirmCancel(false)}
                >
                  Keep
                </button>
                <button
                  type="button"
                  className="btn btn-small btn-stop"
                  disabled={busy}
                  onClick={() =>
                    void runAction("cancel", props.onCancel).finally(() => setConfirmCancel(false))
                  }
                >
                  {actionBusy === "cancel" ? "Cancelling..." : "Cancel processing"}
                </button>
              </div>
            }
          >
            <p className="modal-text">
              Stop processing <strong>{job.title}</strong> and remove it from the queue? The
              recording is not deleted and can be processed again later.
            </p>
          </Modal>,
          document.body,
        )}
    </article>
  );
}

function Step({ stage }: { stage: StageView }) {
  const live = stage.status === "running";
  const skip = stageSkipText(stage);
  return (
    <li className={skip ? "step step-skipped" : `step step-${stage.status}`}>
      <span className="step-mark" aria-hidden="true" />
      <span className="step-name">{stageLabel(stage.stage)}</span>
      <span className="step-status">
        {skip ? "Skipped" : stageStatusLabel(stage.status)}
        {live && stage.fraction !== null && ` ${percent(stage.fraction)}%`}
        {stage.attempts > 1 && ` (attempt ${stage.attempts})`}
      </span>
      {live && stage.message && <span className="step-message">{stage.message}</span>}
      {skip && <span className="step-message">{skip}</span>}
      {stage.status === "failed" && stage.error && (
        <span className="step-error">{stage.error}</span>
      )}
    </li>
  );
}
