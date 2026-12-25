import { LLAMA_SERVER_FILE } from "../platform";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import {
  STATE_TEXT,
  STEPS,
  type StepId,
  downloadFailure,
  fileName,
  finishState,
  formatBytes,
  isProblem,
  itemLabel,
  itemOf,
  parentDir,
  pathProblem,
  stepForItem,
  stepItems,
  stepState,
} from "../first-run";
import { errorMessage } from "../hooks";
import type { Backend } from "../ipc/backend";
import type {
  GgufFile,
  ModelScanProgress,
  ModelStatus,
  ProcessingSettings,
  SetupItem,
  SetupProgress,
  SetupStatus,
  SetupTask,
} from "../ipc/types";
import { DRAFT_MODEL_KEY, isDraftDownloadEnd, keepDraftProgress, percent } from "../processing";
import {
  SETUP_TIME_NOTE,
  describeSetupProgress,
  formatCancelledMessage,
  formatFailureMessage,
  formatModelProgress,
  formatScanLimitNotice,
  formatScanProgress,
  formatSetupProgress,
  isBusyError,
  isTaskActive,
  taskActionForPhase,
} from "./firstRunProgress";
import "./first-run.css";

/** The URL of the page where the terms of the gated speaker model are accepted. */
const DIARIZATION_TERMS = "huggingface.co/pyannote/speaker-diarization-community-1";

interface Progress {
  fraction: number;
  message: string;
}

/** What the steps share: the readiness report, the settings and the running jobs. */
interface Ctx {
  backend: Backend;
  status: SetupStatus | null;
  settings: ProcessingSettings | null;
  models: ModelStatus[];
  reload: () => Promise<void>;
  /** Reads the settings again, applies `patch`, saves them and reloads the report. */
  change: (patch: (s: ProcessingSettings) => ProcessingSettings) => Promise<void>;
  /** Runs an action; its error is shown at the foot of the step. */
  act: (p: Promise<unknown>) => Promise<void>;
  downloads: Downloads;
  setupTasks: SetupTasks;
  go: (step: StepId) => void;
  onOpenSettings?: () => void;
}

interface Downloads {
  progress: Record<string, Progress>;
  failed: Record<string, string>;
  cancelled: Record<string, string>;
  start: (key: string) => void;
}

interface SetupTaskState {
  latest: SetupProgress | null;
  lines: string[];
  error: string | null;
}

interface SetupTasks {
  tasks: Record<SetupTask, SetupTaskState>;
  anyActive: boolean;
  start: (task: Exclude<SetupTask, "speech-models">) => void;
  cancel: () => void;
}

function useDownloads(backend: Backend, reload: () => Promise<void>): Downloads {
  const [progress, setProgress] = useState<Record<string, Progress>>({});
  const [failed, setFailed] = useState<Record<string, string>>({});
  const [cancelled, setCancelled] = useState<Record<string, string>>({});
  useEffect(() => {
    let unmounted = false;
    const offs: Array<() => void> = [];
    const keep = (p: Promise<() => void>) =>
      void p.then((u) => {
        if (unmounted) u();
        else offs.push(u);
      });
    keep(
      backend.onModelsProgress((p) => {
        const failure = downloadFailure(p.message);
        const draftEnded = p.key === DRAFT_MODEL_KEY && isDraftDownloadEnd(p.message);
        if (draftEnded) void reload();
        if (draftEnded && /^finished\b/i.test(p.message)) {
          setProgress((cur) => omit(cur, p.key));
        } else if (failure !== null) {
          setFailed((cur) => ({ ...cur, [p.key]: failure }));
          setProgress((cur) => omit(cur, p.key));
          setCancelled((cur) => omit(cur, p.key));
        } else if (/^cancelled\b/i.test(p.message.trim())) {
          setCancelled((cur) => ({ ...cur, [p.key]: formatCancelledMessage(p.message) }));
          setProgress((cur) => omit(cur, p.key));
          setFailed((cur) => omit(cur, p.key));
        } else {
          setProgress((cur) => ({ ...cur, [p.key]: { fraction: p.fraction, message: p.message } }));
          setFailed((cur) => omit(cur, p.key));
          setCancelled((cur) => omit(cur, p.key));
        }
      }),
    );
    keep(
      backend.onModelsChanged(() => {
        setProgress(keepDraftProgress);
        void reload();
      }),
    );
    return () => {
      unmounted = true;
      offs.forEach((u) => u());
    };
  }, [backend, reload]);

  const start = (key: string) => {
    setFailed((cur) => omit(cur, key));
    setCancelled((cur) => omit(cur, key));
    setProgress((cur) => ({ ...cur, [key]: { fraction: 0, message: "Starting" } }));
    backend.downloadModels([key]).catch((e) => {
      if (isBusyError(e)) {
        setProgress((cur) => ({
          ...cur,
          [key]: cur[key] ?? { fraction: 0, message: "Already running..." },
        }));
        void reload();
        return;
      }
      setFailed((cur) => ({ ...cur, [key]: errorMessage(e) }));
      setProgress((cur) => omit(cur, key));
    });
  };
  return { progress, failed, cancelled, start };
}

function omit<T>(record: Record<string, T>, key: string): Record<string, T> {
  const next = { ...record };
  delete next[key];
  return next;
}

const emptyTask = (): SetupTaskState => ({ latest: null, lines: [], error: null });

const initialTasks = (): Record<SetupTask, SetupTaskState> => ({
  "uv-sync": emptyTask(),
  "llama-server": emptyTask(),
  "language-model": emptyTask(),
  "speech-models": emptyTask(),
});

function useSetupTasks(backend: Backend, reload: () => Promise<void>): SetupTasks {
  const [tasks, setTasks] = useState<Record<SetupTask, SetupTaskState>>(initialTasks);
  useEffect(() => {
    let cancelled = false;
    let off: (() => void) | undefined;
    void backend
      .onSetupProgress((p) => {
        setTasks((cur) => {
          const prev = cur[p.task];
          const trimmed = p.message.trim();
          // Structured progress events already render their status line above; do not echo
          // the same status text into the log list.
          const lines =
            !p.stage && trimmed !== "" && prev.lines[prev.lines.length - 1] !== trimmed
              ? [...prev.lines.slice(-5), trimmed]
              : prev.lines;
          const error = p.phase === "failed" ? formatFailureMessage(p.message) : null;
          // Until the report is read again after a finished task, keep showing a checking state
          // instead of the stale "missing" item and a Retry button.
          const latest: SetupProgress =
            p.phase === "done"
              ? { ...p, phase: "verifying", message: "Checking the result..." }
              : p;
          return { ...cur, [p.task]: { latest, lines, error } };
        });
        if (p.phase === "done") {
          reload()
            .catch(() => undefined)
            .finally(() => {
              if (cancelled) return;
              setTasks((cur) =>
                cur[p.task].latest?.phase === "verifying"
                  ? { ...cur, [p.task]: { ...cur[p.task], latest: p } }
                  : cur,
              );
            });
        } else if (p.phase === "failed" || p.phase === "cancelled") {
          reload().catch(() => undefined);
        }
      })
      .then((u) => {
        if (cancelled) u();
        else off = u;
      });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend, reload]);

  const start = useCallback(
    (task: Exclude<SetupTask, "speech-models">) => {
      const started: SetupProgress = {
        task,
        phase: "started",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 0,
        message: "Starting...",
      };
      setTasks((cur) => ({ ...cur, [task]: { latest: started, lines: [], error: null } }));
      const run =
        task === "uv-sync"
          ? backend.prepareWorkerEnv()
          : task === "llama-server"
            ? backend.downloadLlamaServer()
            : backend.downloadLanguageModel();
      run.catch((e) => {
        if (isBusyError(e)) {
          setTasks((cur) => {
            const prev = cur[task];
            if (isTaskActive(prev.latest?.phase)) {
              return { ...cur, [task]: { ...prev, error: null } };
            }
            return {
              ...cur,
              [task]: {
                ...prev,
                latest: {
                  task,
                  phase: "progress",
                  downloadedBytes: prev.latest?.downloadedBytes ?? null,
                  totalBytes: prev.latest?.totalBytes ?? null,
                  elapsedSecs: prev.latest?.elapsedSecs ?? 0,
                  message: "Already running...",
                },
                error: null,
              },
            };
          });
          reload().catch(() => undefined);
          return;
        }
        const msg = errorMessage(e);
        setTasks((cur) => ({
          ...cur,
          [task]: {
            ...cur[task],
            latest: {
              task,
              phase: "failed",
              downloadedBytes: null,
              totalBytes: null,
              elapsedSecs: 0,
              message: msg,
            },
            error: formatFailureMessage(msg),
          },
        }));
      });
    },
    [backend, reload],
  );

  const cancel = useCallback(() => {
    void backend.cancelSetupTask().catch(() => undefined);
  }, [backend]);

  const anyActive = Object.values(tasks).some((t) => isTaskActive(t.latest?.phase));
  return { tasks, anyActive, start, cancel };
}

/**
 * The first-run wizard: it walks through everything the application needs before it can process
 * a meeting. Nothing in it blocks the user: every step can be skipped, and what is not set up
 * is listed on the summary and explained again when a meeting is processed.
 *
 * Shown full-screen on the first start and again from Settings. `initialStep` and `reason` open
 * it at the step that a refused processing points to.
 */
export function FirstRun(props: {
  onClose: () => void;
  initialStep?: StepId;
  reason?: string | null;
  onOpenSettings?: () => void;
}) {
  const { onClose, initialStep, reason, onOpenSettings } = props;
  const backend = useBackend();
  const [step, setStep] = useState<StepId>(initialStep ?? "welcome");
  const [status, setStatus] = useState<SetupStatus | null>(null);
  const [settings, setSettings] = useState<ProcessingSettings | null>(null);
  const [models, setModels] = useState<ModelStatus[]>([]);
  const [error, setError] = useState<string | null>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const reloadGenRef = useRef(0);
  const mountedRef = useRef(true);

  const reload = useCallback(() => {
    const gen = ++reloadGenRef.current;
    return Promise.all([
      backend.setupStatus(),
      backend.getProcessingSettings(),
      backend.modelStatus(),
    ]).then(([st, se, mo]) => {
      if (!mountedRef.current || reloadGenRef.current !== gen) return;
      setStatus(st);
      setSettings(se);
      setModels(mo);
    });
  }, [backend]);
  useEffect(() => {
    mountedRef.current = true;
    void reload();
    return () => {
      mountedRef.current = false;
    };
  }, [reload]);

  const downloads = useDownloads(backend, reload);
  const setupTasks = useSetupTasks(backend, reload);

  // A new step starts at its heading, so keyboard and screen reader users notice the change.
  useEffect(() => {
    heading.current?.focus();
  }, [step]);

  const act = useCallback((p: Promise<unknown>) => {
    setError(null);
    return p.then(
      () => undefined,
      (e) => setError(errorMessage(e)),
    );
  }, []);
  const change = useCallback(
    (patch: (s: ProcessingSettings) => ProcessingSettings) =>
      backend
        .getProcessingSettings()
        .then((fresh) => backend.saveProcessingSettings(patch(fresh)))
        .then(reload),
    [backend, reload],
  );
  const go = (next: StepId) => {
    setError(null);
    setStep(next);
  };
  const finish = () => {
    void act(backend.setFirstRunDone(true).then(onClose));
  };

  const anyWorking = status?.items.some((i) => i.state === "working") ?? false;
  const ctx: Ctx = {
    backend,
    status,
    settings,
    models,
    reload,
    change,
    act,
    downloads,
    setupTasks: { ...setupTasks, anyActive: setupTasks.anyActive || anyWorking },
    go,
    onOpenSettings: onOpenSettings
      ? () => void backend.setFirstRunDone(true).then(onOpenSettings)
      : undefined,
  };
  const at = STEPS.findIndex((s) => s.id === step);
  const title = STEPS[at].title;
  const last = step === "summary";
  const summary = last ? finishState(status) : null;

  return (
    <div className="setup">
      <nav className="panel setup-nav" aria-label="Setup steps">
        <div className="panel-body">
          <h1 className="brand glitch" data-text="BlahBlahBot">
            Blah<span>Blah</span>Bot
          </h1>
          <ol className="setup-steps">
            {STEPS.map((s, n) => {
              const state = stepState(status, s.id);
              return (
                <li key={s.id}>
                  <button
                    type="button"
                    className={s.id === step ? "nav nav-on" : "nav"}
                    aria-current={s.id === step ? "step" : undefined}
                    onClick={() => go(s.id)}
                  >
                    <span className="setup-num">{n + 1}</span>
                    {s.title}
                    {state === "ok" && <span className="visually-hidden"> (done)</span>}
                    {state === "todo" && <span className="visually-hidden"> (not done)</span>}
                  </button>
                  {state !== "none" && <span className={`setup-dot setup-dot-${state}`} />}
                </li>
              );
            })}
          </ol>
        </div>
      </nav>
      <section className="setup-body" aria-labelledby="setup-title">
        <div className="panel quiet">
          <div className="panel-body setup-panel">
            <p className="setup-kicker">
              First-run setup · step {at + 1} of {STEPS.length}
            </p>
            <h2 id="setup-title" ref={heading} tabIndex={-1} className="setup-title">
              {title}
            </h2>
            {reason && (
              <p className="notice setup-reason" role="alert">
                Processing could not start: {reason}
              </p>
            )}
            {status?.legacyVenvNotice && (
              <div className="notice setup-legacy-notice" role="status">
                <p>{status.legacyVenvNotice}</p>
                <button
                  type="button"
                  className="btn btn-ghost btn-small"
                  onClick={() => void act(backend.dismissLegacyVenvNotice().then(reload))}
                >
                  Dismiss
                </button>
              </div>
            )}
            {step === "welcome" && <WelcomeStep />}
            {step === "env" && <EnvStep ctx={ctx} />}
            {step === "models" && <ModelsStep ctx={ctx} />}
            {step === "llama" && <LlamaStep ctx={ctx} />}
            {step === "llm" && <LlmStep ctx={ctx} />}
            {step === "vision" && <VisionStep ctx={ctx} />}
            {step === "summary" && <SummaryStep ctx={ctx} />}
            {error && (
              <p className="error" role="alert">
                {error}
              </p>
            )}
            {summary?.note && <p className="notice">{summary.note}</p>}
            <div className="actions setup-actions">
              <button type="button" className="btn btn-ghost btn-small" onClick={finish}>
                Leave setup
              </button>
              <button
                type="button"
                className="btn"
                disabled={at === 0}
                onClick={() => go(STEPS[at - 1].id)}
              >
                Back
              </button>
              {last ? (
                <button type="button" className="btn btn-record" onClick={finish}>
                  {summary ? summary.label : "Finish"}
                </button>
              ) : (
                <button
                  type="button"
                  className="btn btn-record"
                  onClick={() => go(STEPS[at + 1].id)}
                >
                  Next
                </button>
              )}
            </div>
          </div>
        </div>
      </section>
    </div>
  );
}

/** What an item says about itself: its message, and the fix when something is missing. */
function ItemNote({ item }: { item: SetupItem | undefined }) {
  if (!item) return null;
  const problem = isProblem(item);
  return (
    <p className={problem ? "setup-note setup-note-problem" : "setup-note"} role="status">
      <span className={`badge ${badgeClass(item.state)}`}>{STATE_TEXT[item.state]}</span>{" "}
      {item.message}
      {problem && item.fixHint ? ` ${item.fixHint}` : ""}
    </p>
  );
}

function badgeClass(state: SetupItem["state"]): string {
  if (state === "ok") return "badge-job-done";
  if (state === "skipped") return "badge-recovered";
  if (state === "working") return "badge-job-running";
  return "badge-job-failed";
}

function ProgressBar(props: {
  label: string;
  fraction?: number | null;
  percentValue?: number | null;
}) {
  const { label, fraction = null, percentValue } = props;
  const pct =
    percentValue !== undefined ? percentValue : fraction === null ? null : percent(fraction);
  return (
    <div
      className="progress"
      role="progressbar"
      aria-label={label}
      aria-valuemin={pct === null ? undefined : 0}
      aria-valuemax={pct === null ? undefined : 100}
      aria-valuenow={pct === null ? undefined : pct}
    >
      <span
        className={pct === null ? "progress-fill progress-busy" : "progress-fill"}
        style={{ width: pct === null ? "40%" : `${pct}%` }}
      />
    </div>
  );
}

function SetupTaskPanel(props: {
  task: SetupTask;
  progressLabel: string;
  startLabel: string;
  ready: boolean;
  working?: boolean;
  state: SetupTaskState;
  anyActive: boolean;
  onStart: () => void;
  onCancel: () => void;
  showLog?: boolean;
}) {
  const {
    task,
    progressLabel,
    startLabel,
    ready,
    working = false,
    state,
    anyActive,
    onStart,
    onCancel,
    showLog = false,
  } = props;
  const phase = state.latest?.phase ?? (working ? "started" : null);
  const active = isTaskActive(phase);
  const action = taskActionForPhase(phase, ready);
  const pct =
    state.latest && (phase === "started" || phase === "progress")
      ? describeSetupProgress(state.latest).percent
      : null;
  const statusText = state.latest
    ? formatSetupProgress(state.latest)
    : working
      ? "Working..."
      : null;
  const latestMsg = state.latest?.message.trim() ?? "";
  const visibleLines = state.lines.filter(
    (l) => l !== statusText && (latestMsg === "" || l !== latestMsg),
  );

  return (
    <>
      {active && (
        <div className="setup-run" data-setup-task={task}>
          <ProgressBar label={progressLabel} percentValue={pct} />
          {statusText && (
            <p className="setup-progress-text" role="status" aria-live="polite">
              {statusText}
            </p>
          )}
          {showLog && visibleLines.length > 0 && (
            <ul className="setup-log" aria-label="Progress" aria-live="polite">
              {visibleLines.map((l, n) => (
                <li key={n}>{l}</li>
              ))}
            </ul>
          )}
        </div>
      )}
      {phase === "cancelled" && !ready && (
        <p className="notice" role="status">
          {formatCancelledMessage(state.latest?.message)} Press Retry to continue where it stopped.
        </p>
      )}
      {(phase === "failed" || state.error) && !ready && (
        <p className="error" role="alert">
          {state.error ?? formatFailureMessage(state.latest?.message ?? "")}
        </p>
      )}
      <div className="actions">
        {action === "cancel" ? (
          <button type="button" className="btn btn-ghost btn-small" onClick={onCancel}>
            Cancel
          </button>
        ) : action === "retry" ? (
          <button type="button" className="btn" disabled={anyActive} onClick={onStart}>
            Retry
          </button>
        ) : action === "start" ? (
          <button type="button" className="btn" disabled={anyActive} onClick={onStart}>
            {startLabel}
          </button>
        ) : (
          <button type="button" className="btn" disabled>
            {startLabel}
          </button>
        )}
      </div>
    </>
  );
}

function WelcomeStep() {
  return (
    <>
      <p>
        BlahBlahBot turns recordings of your meetings into transcripts and draft reports. Everything
        runs on this computer: the audio, the transcript and the report do not leave it unless you
        choose a cloud language model yourself.
      </p>
      <p>
        This setup prepares what processing needs: a processing environment, the speech models, a
        language model for reports and, if you want it, screenshot analysis. You can skip any part
        and come back later from Settings.
      </p>
      <p className="notice">{SETUP_TIME_NOTE}</p>
    </>
  );
}

function EnvStep({ ctx }: { ctx: Ctx }) {
  const { status, setupTasks } = ctx;
  const item = itemOf(status, "workerEnv");
  const outdated = item?.code === "setup_env_outdated";
  return (
    <>
      <p>
        Transcription runs in a separate Python environment. Preparing it downloads the needed
        packages once, which can take several minutes.
      </p>
      <p className="notice">{SETUP_TIME_NOTE}</p>
      <ItemNote item={item} />
      <SetupTaskPanel
        task="uv-sync"
        progressLabel="Preparing the environment"
        startLabel={outdated ? "Update environment" : "Prepare environment"}
        ready={item?.state === "ok" && !outdated}
        working={item?.state === "working"}
        state={setupTasks.tasks["uv-sync"]}
        anyActive={setupTasks.anyActive}
        onStart={() => setupTasks.start("uv-sync")}
        onCancel={setupTasks.cancel}
        showLog
      />
    </>
  );
}

function ModelRow(props: { ctx: Ctx; modelKey: string; blockedBy?: string }) {
  const { ctx, modelKey, blockedBy } = props;
  const model = ctx.models.find((m) => m.key === modelKey);
  const progress = ctx.downloads.progress[modelKey];
  const failure = ctx.downloads.failed[modelKey];
  const cancelledMsg = ctx.downloads.cancelled[modelKey];
  const item = itemOf(ctx.status, modelKey === "vision" ? "vision" : `model:${modelKey}`);
  // The optional speed-up downloads on its own, next to the other models: it neither waits for
  // them nor holds them back, and it has its own cancel.
  const isDraft = modelKey === "gemma-mtp";
  const working = item?.state === "working" || Boolean(model?.downloading);
  // `working` is true only for the model the backend is downloading; any other model waits.
  const otherModelWorking =
    ctx.status?.items.some(
      (i) => (i.key.startsWith("model:") || i.key === "vision") && i.state === "working",
    ) ?? false;
  const anyBusy = isDraft
    ? Boolean(progress) || working
    : Object.keys(ctx.downloads.progress).some((k) => k !== "gemma-mtp") ||
      working ||
      otherModelWorking;
  const hintId = useId();
  if (!model) return null;
  const retry = Boolean(failure || cancelledMsg);
  return (
    <li className="model">
      <div className="model-main">
        <span className="model-name">{model.label}</span>
        <span className="model-meta">{model.sizeMb !== null && `${model.sizeMb} MB`}</span>
        {blockedBy && !model.cached && (
          <small id={hintId} className="model-note">
            {blockedBy}
          </small>
        )}
        {failure && (
          <small className="error" role="alert">
            Download failed: {formatFailureMessage(failure)}
          </small>
        )}
        {!failure && !model.cached && !progress && !working && cancelledMsg && (
          <small className="setup-note" role="status">
            {cancelledMsg} Press Retry to continue where it stopped.
          </small>
        )}
      </div>
      {model.cached ? (
        <span className="badge badge-recovered">Downloaded</span>
      ) : progress || working ? (
        (() => {
          const modelDisplay = progress
            ? formatModelProgress(progress.fraction, progress.message)
            : { percent: null, text: "Working..." };
          return (
            <div className="model-progress">
              <ProgressBar
                label={`Download of ${model.label}`}
                percentValue={modelDisplay.percent}
              />
              <small>{modelDisplay.text}</small>
              <button
                type="button"
                className="btn btn-ghost btn-small"
                aria-label={`Cancel download of ${model.label}`}
                onClick={
                  isDraft
                    ? () => void ctx.act(ctx.backend.cancelDraftDownload())
                    : ctx.setupTasks.cancel
                }
              >
                Cancel
              </button>
            </div>
          );
        })()
      ) : (
        <button
          type="button"
          className="btn btn-small"
          aria-label={`${retry ? "Retry download of" : "Download"} ${model.label}`}
          aria-describedby={blockedBy && !model.cached ? hintId : undefined}
          disabled={anyBusy || !!blockedBy}
          onClick={() => ctx.downloads.start(modelKey)}
        >
          {retry ? "Retry" : "Download"}
        </button>
      )}
    </li>
  );
}

function ModelsStep({ ctx }: { ctx: Ctx }) {
  const { backend, status, settings, act, reload, setupTasks } = ctx;
  const [token, setToken] = useState("");
  const tokenSet = settings?.hfTokenSet ?? false;
  const speechTask = setupTasks.tasks["speech-models"];
  const speechPhase = speechTask.latest?.phase ?? null;
  const hasRowCancelled = Boolean(
    ctx.downloads.cancelled["whisper-turbo"] || ctx.downloads.cancelled.diarization,
  );
  const store = () => {
    const value = token;
    setToken("");
    void act(backend.setHfToken(value).then(reload));
  };
  return (
    <>
      <p>Speech recognition turns the audio into text. The speaker model tells the voices apart.</p>
      <ul className="models" aria-label="Speech models">
        <ModelRow ctx={ctx} modelKey="whisper-turbo" />
        <ModelRow
          ctx={ctx}
          modelKey="diarization"
          blockedBy={tokenSet ? undefined : "Store a Hugging Face token below first."}
        />
      </ul>
      {speechPhase === "cancelled" && !hasRowCancelled && (
        <p className="notice" role="status">
          {formatCancelledMessage(speechTask.latest?.message)} Press Download to continue where it
          stopped.
        </p>
      )}
      {stepItems(status, "models")
        .filter(isProblem)
        .map((i) => (
          <ItemNote key={i.key} item={i} />
        ))}
      <form
        className="form setup-token"
        onSubmit={(e) => {
          e.preventDefault();
          if (token.trim() !== "") store();
        }}
      >
        <h3 className="sub-head">Hugging Face token</h3>
        <p className="setup-help">
          The speaker model is gated. Create a free access token on huggingface.co (Settings, Access
          Tokens), and accept the terms of the model at {DIARIZATION_TERMS}. The token is kept in
          the system credential store and is never shown again.
        </p>
        <p className="token-state">{tokenSet ? "A token is stored" : "No token stored"}</p>
        <label>
          Hugging Face token
          <input
            type="password"
            autoComplete="off"
            spellCheck={false}
            value={token}
            placeholder={tokenSet ? "Enter a new token to replace it" : "hf_…"}
            onChange={(e) => setToken(e.target.value)}
          />
        </label>
        <div className="actions">
          {tokenSet && (
            <button
              type="button"
              className="btn btn-ghost btn-small"
              onClick={() => void act(backend.clearHfToken().then(reload))}
            >
              Clear token
            </button>
          )}
          <button type="submit" className="btn btn-small" disabled={token.trim() === ""}>
            Store token
          </button>
        </div>
      </form>
    </>
  );
}

function LlamaStep({ ctx }: { ctx: Ctx }) {
  const { backend, status, settings, change, act, setupTasks } = ctx;
  const item = itemOf(status, "llamaServer");
  const [found, setFound] = useState<string[] | null>(null);
  const candidates = found ?? status?.llamaCandidates ?? [];
  const [path, setPath] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const current = settings?.llamaServerPath ?? "";

  const use = (p: string) => {
    setProblem(null);
    void act(
      backend.checkSetupPath("llamaServer", p).then((check) => {
        if (!check.ok) {
          setProblem(pathProblem(check));
          return;
        }
        return change((s) => ({ ...s, llamaServerPath: p.trim() }));
      }),
    );
  };

  return (
    <>
      <p>
        Reports and screenshot descriptions are made by a language model that runs through
        llama-server, a small program that comes with llama.cpp.
      </p>
      <ItemNote item={item} />
      {current !== "" && (
        <p className="setup-help">
          In use: <code title={current}>{current}</code>
        </p>
      )}
      <SetupTaskPanel
        task="llama-server"
        progressLabel="Downloading llama-server"
        startLabel="Download llama-server"
        ready={item?.state === "ok"}
        working={item?.state === "working"}
        state={setupTasks.tasks["llama-server"]}
        anyActive={setupTasks.anyActive}
        onStart={() => setupTasks.start("llama-server")}
        onCancel={setupTasks.cancel}
      />
      <fieldset className="backend-choice">
        <legend>llama-server found on this computer</legend>
        {candidates.length === 0 ? (
          <p className="empty">
            None found. Install llama.cpp, then press Detect again, or enter the full path of{" "}
            {LLAMA_SERVER_FILE} below.
          </p>
        ) : (
          candidates.map((c) => (
            <label key={c} className="pick-row">
              <input
                type="radio"
                name="llama-candidate"
                checked={path === c}
                onChange={() => {
                  setPath(c);
                  setProblem(null);
                }}
              />
              <span className="pick-label" title={c}>
                {c}
              </span>
            </label>
          ))
        )}
      </fieldset>
      <div className="actions setup-inline">
        <button
          type="button"
          className="btn btn-small"
          onClick={() => void act(backend.detectLlamaServer().then(setFound))}
        >
          Detect again
        </button>
      </div>
      <form
        className="form"
        onSubmit={(e) => {
          e.preventDefault();
          use(path);
        }}
      >
        <label>
          Path of {LLAMA_SERVER_FILE}
          <input
            value={path}
            title={path || undefined}
            spellCheck={false}
            aria-invalid={problem !== null}
            onChange={(e) => {
              setPath(e.target.value);
              setProblem(null);
            }}
          />
        </label>
        {problem && (
          <p className="error" role="alert">
            {problem}
          </p>
        )}
        <div className="actions">
          <button type="submit" className="btn btn-small" disabled={path.trim() === ""}>
            Use this llama-server
          </button>
        </div>
      </form>
      <p className="setup-help">
        llama-server is not needed when you skip both reports and screenshot analysis.
      </p>
    </>
  );
}

/** A listed model file; the automatic search does not report sizes. */
type FoundModel = Omit<GgufFile, "size"> & { size: number | null };

function LlmStep({ ctx }: { ctx: Ctx }) {
  const { backend, status, settings, change, act, onOpenSettings, setupTasks } = ctx;
  const item = itemOf(status, "llmModel");
  const [files, setFiles] = useState<FoundModel[] | null>(null);
  const [dir, setDir] = useState("");
  const [path, setPath] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const [scanning, setScanning] = useState(false);
  const [picking, setPicking] = useState(false);
  const [scanProgress, setScanProgress] = useState<ModelScanProgress | null>(null);
  const [scanCancelled, setScanCancelled] = useState(false);
  const [scanLimit, setScanLimit] = useState<string | null>(null);
  const [autoScanning, setAutoScanning] = useState(false);
  const autoDecidedRef = useRef(false);
  const autoGenRef = useRef(0);
  const typedRef = useRef(false);
  const mountedRef = useRef(true);
  const scanningRef = useRef(false);
  const scanGenRef = useRef(0);
  const scanCancelledRef = useRef(false);
  const current = settings?.llm?.managed.modelPath ?? "";
  const skipped = settings?.skipReports ?? false;
  const models = (files ?? []).filter((f) => f.kind === "llm");

  useEffect(() => {
    mountedRef.current = true;
    let off: (() => void) | undefined;
    let disposed = false;
    void backend
      .onModelScanProgress((p) => {
        if (disposed || !scanningRef.current || scanCancelledRef.current) return;
        setScanProgress(p);
        if (p.limitReached) {
          setScanLimit(p.limitReached);
        }
      })
      .then((u) => {
        if (disposed) u();
        else off = u;
      })
      .catch(() => undefined);
    return () => {
      mountedRef.current = false;
      disposed = true;
      off?.();
      if (scanningRef.current) {
        scanningRef.current = false;
        void backend.cancelModelScan().catch(() => undefined);
      }
    };
  }, [backend]);

  // Once per opening of the step, look in the usual model folders when no model is chosen yet.
  // It does not walk whole drives; that stays on the button. The effect has no cleanup on purpose:
  // StrictMode mounts twice, and a result that arrives after unmounting or after a manual scan is
  // dropped by the checks below.
  const loaded = status !== null && settings !== null;
  const downloading = isTaskActive(setupTasks.tasks["language-model"].latest?.phase);
  const wanted =
    current.trim() === "" &&
    !skipped &&
    !downloading &&
    item?.state !== "ok" &&
    item?.state !== "working";
  useEffect(() => {
    if (!loaded || autoDecidedRef.current) return;
    autoDecidedRef.current = true;
    if (!wanted) return;
    const gen = ++autoGenRef.current;
    const stale = () => !mountedRef.current || autoGenRef.current !== gen;
    // Started from a microtask so that the effect itself sets no state.
    void Promise.resolve()
      .then(() => {
        if (stale()) return undefined;
        setAutoScanning(true);
        return backend.autoDetectModels();
      })
      .then((found) => {
        if (!found || stale() || found.llmModels.length === 0) return;
        setFiles(found.llmModels.map((p) => ({ path: p, size: null, kind: "llm" })));
        if (!typedRef.current) setPath((cur) => (cur.trim() === "" ? found.llmModels[0] : cur));
      })
      // Nobody asked for this search, so a failure is not reported; the buttons still work.
      .catch(() => undefined)
      .finally(() => {
        if (!stale()) setAutoScanning(false);
      });
  }, [backend, loaded, wanted]);
  // Any choice of the user ends the automatic search, also one that has not started yet.
  const supersedeAutoScan = () => {
    autoDecidedRef.current = true;
    autoGenRef.current += 1;
    setAutoScanning(false);
  };

  const scan = (overrideDir?: string) => {
    if (scanningRef.current) return;
    supersedeAutoScan();
    const raw = overrideDir !== undefined ? overrideDir : dir;
    const trimmed = raw.trim();
    const gen = ++scanGenRef.current;
    scanningRef.current = true;
    scanCancelledRef.current = false;
    setScanning(true);
    setScanCancelled(false);
    setScanLimit(null);
    setScanProgress(null);
    void act(
      backend
        .findGgufModels(trimmed === "" ? undefined : trimmed)
        .then((list) => {
          if (mountedRef.current && scanGenRef.current === gen && !scanCancelledRef.current) {
            setFiles(list);
          }
        })
        .finally(() => {
          if (scanGenRef.current === gen) {
            scanningRef.current = false;
            if (mountedRef.current) setScanning(false);
          }
        }),
    );
  };
  const chooseFolder = () => {
    if (picking || scanningRef.current) return;
    supersedeAutoScan();
    setPicking(true);
    void act(
      backend
        .pickFolder({ title: "Choose folder to scan" })
        .then((picked) => {
          if (picked === null || !mountedRef.current) return;
          setDir(picked);
          scan(picked);
        })
        .finally(() => {
          if (mountedRef.current) setPicking(false);
        }),
    );
  };
  const cancelScan = () => {
    scanCancelledRef.current = true;
    setScanCancelled(true);
    void backend.cancelModelScan().catch(() => undefined);
  };
  const use = () => {
    supersedeAutoScan();
    setProblem(null);
    void act(
      backend.checkSetupPath("llmModel", path).then((check) => {
        if (!check.ok) {
          setProblem(pathProblem(check));
          return;
        }
        return change((s) => ({
          ...s,
          skipReports: false,
          llm: s.llm && {
            ...s.llm,
            defaultKind: "managed",
            managed: { ...s.llm.managed, modelPath: path.trim() },
          },
        }));
      }),
    );
  };

  return (
    <>
      <p>
        The language model writes the report from the transcript. Download the default Gemma 4 12B
        model below, or choose an existing model file in the GGUF format on this computer.
      </p>
      <ItemNote item={item} />
      {current.trim() !== "" && (
        <p className="setup-help">
          In use: <code title={current}>{current}</code>
        </p>
      )}
      <SetupTaskPanel
        task="language-model"
        progressLabel="Downloading language model"
        startLabel="Download default model"
        ready={item?.state === "ok"}
        working={item?.state === "working"}
        state={setupTasks.tasks["language-model"]}
        anyActive={setupTasks.anyActive}
        onStart={() => {
          supersedeAutoScan();
          setupTasks.start("language-model");
        }}
        onCancel={setupTasks.cancel}
      />
      {ctx.models.some((m) => m.key === "gemma-mtp") && (
        <>
          <p className="setup-help">
            Optional: about twice as fast at writing, only for the default model, and it needs a 12
            GB graphics card. On such a card it downloads by itself once the default model is in
            use; you can cancel it.
          </p>
          <ul className="models" aria-label="Summary speed-up">
            <ModelRow ctx={ctx} modelKey="gemma-mtp" />
          </ul>
        </>
      )}
      <form
        className="form"
        onSubmit={(e) => {
          e.preventDefault();
          scan();
        }}
      >
        <label>
          Folder to scan (optional)
          <input value={dir} spellCheck={false} onChange={(e) => setDir(e.target.value)} />
          <small>Leave empty to search all local drives and common model folders.</small>
        </label>
        <div className="actions">
          <button type="submit" className="btn btn-small" disabled={scanning || picking}>
            Find model files
          </button>
          <button
            type="button"
            className="btn btn-small"
            disabled={scanning || picking}
            onClick={chooseFolder}
          >
            Choose folder to scan
          </button>
          {scanning && (
            <button type="button" className="btn btn-ghost btn-small" onClick={cancelScan}>
              Cancel scan
            </button>
          )}
        </div>
      </form>
      {scanning && (
        <div className="setup-run">
          <ProgressBar label="Scanning for model files" />
          <p className="setup-progress-text" role="status" aria-live="polite">
            {formatScanProgress(scanProgress)}
          </p>
        </div>
      )}
      {autoScanning && (
        <div className="setup-run">
          <ProgressBar label="Looking for installed models" />
          <p className="setup-progress-text" role="status" aria-live="polite">
            Looking for model files in the usual folders...
          </p>
        </div>
      )}
      {!scanning && scanCancelled && (
        <p className="notice" role="status">
          Scan cancelled.
        </p>
      )}
      {!scanning && !scanCancelled && scanLimit && models.length > 0 && (
        <p className="notice" role="status">
          {formatScanLimitNotice(scanLimit, models.length)}
        </p>
      )}
      {files !== null && (
        <fieldset className="backend-choice">
          <legend>Model files found</legend>
          {models.length === 0 ? (
            <p className="empty">
              {!scanning && !scanCancelled && scanLimit
                ? formatScanLimitNotice(scanLimit, 0)
                : "No .gguf model files found. Enter the path of one below."}
            </p>
          ) : (
            models.map((f) => (
              <label key={f.path} className="pick-row">
                <input
                  type="radio"
                  name="llm-file"
                  checked={path === f.path}
                  onChange={() => {
                    typedRef.current = true;
                    setPath(f.path);
                    setProblem(null);
                    if (dir.trim() === "") setDir(parentDir(f.path));
                  }}
                />
                <span className="pick-label" title={f.path}>
                  {fileName(f.path)}
                </span>
                {f.size !== null && <span className="pick-kind">{formatBytes(f.size)}</span>}
              </label>
            ))
          )}
        </fieldset>
      )}
      <form
        className="form"
        onSubmit={(e) => {
          e.preventDefault();
          use();
        }}
      >
        <label>
          Path of the model file (.gguf)
          <input
            value={path}
            title={path || undefined}
            spellCheck={false}
            aria-invalid={problem !== null}
            onChange={(e) => {
              typedRef.current = true;
              setPath(e.target.value);
              setProblem(null);
            }}
          />
        </label>
        {problem && (
          <p className="error" role="alert">
            {problem}
          </p>
        )}
        <div className="actions">
          <button type="submit" className="btn btn-small" disabled={path.trim() === ""}>
            Use this model
          </button>
        </div>
      </form>
      <h3 className="sub-head">Other options</h3>
      {skipped ? (
        <p className="notice" role="status">
          Reports are turned off. Meetings are transcribed, but no report is written. You can turn
          reports on again at any time.
        </p>
      ) : null}
      <div className="actions setup-inline">
        {onOpenSettings && (
          <button type="button" className="btn btn-ghost btn-small" onClick={ctx.onOpenSettings}>
            Use an external server instead
          </button>
        )}
        {skipped ? (
          <button
            type="button"
            className="btn btn-small"
            onClick={() => void act(change((s) => ({ ...s, skipReports: false })))}
          >
            Turn reports on
          </button>
        ) : (
          <button
            type="button"
            className="btn btn-ghost btn-small"
            onClick={() => {
              supersedeAutoScan();
              void act(change((s) => ({ ...s, skipReports: true })));
            }}
          >
            Skip reports for now
          </button>
        )}
      </div>
    </>
  );
}

function VisionStep({ ctx }: { ctx: Ctx }) {
  const { status, settings, change, act } = ctx;
  const item = itemOf(status, "vision");
  const on =
    (settings?.describeScreenshots ?? true) && !(settings?.skipScreenshotAnalysis ?? false);
  return (
    <>
      <p>
        Screenshots taken during a meeting can be described by a vision model, so the report can
        refer to what was on the screen. It is an optional download.
      </p>
      <ItemNote item={item} />
      {on ? (
        <ul className="models" aria-label="Screenshot model">
          <ModelRow ctx={ctx} modelKey="vision" />
        </ul>
      ) : (
        <p className="notice" role="status">
          Screenshot analysis is off. Screenshots are still saved with the meeting, but they are not
          described.
        </p>
      )}
      <div className="actions setup-inline">
        {on ? (
          <button
            type="button"
            className="btn btn-ghost btn-small"
            onClick={() =>
              void act(
                change((s) => ({
                  ...s,
                  describeScreenshots: false,
                  skipScreenshotAnalysis: true,
                })),
              )
            }
          >
            Skip screenshot analysis
          </button>
        ) : (
          <button
            type="button"
            className="btn btn-small"
            onClick={() =>
              void act(
                change((s) => ({
                  ...s,
                  describeScreenshots: true,
                  skipScreenshotAnalysis: false,
                })),
              )
            }
          >
            Turn screenshot analysis on
          </button>
        )}
      </div>
    </>
  );
}

function SummaryStep({ ctx }: { ctx: Ctx }) {
  const { status, go } = ctx;
  return (
    <>
      <p>This is what is ready and what is not.</p>
      <ul className="setup-summary" aria-label="Readiness">
        {(status?.items ?? []).map((i) => {
          const target = stepForItem(i.key);
          return (
            <li key={i.key} className="setup-item">
              <div className="setup-item-main">
                <span className="setup-item-name">{itemLabel(i.key)}</span>
                <span className="setup-item-text">
                  {i.message}
                  {isProblem(i) && i.fixHint ? ` ${i.fixHint}` : ""}
                </span>
              </div>
              <span className={`badge ${badgeClass(i.state)}`}>{STATE_TEXT[i.state]}</span>
              {isProblem(i) && target && (
                <button
                  type="button"
                  className="btn btn-small"
                  aria-label={`Fix ${itemLabel(i.key)}`}
                  onClick={() => go(target)}
                >
                  Fix
                </button>
              )}
            </li>
          );
        })}
      </ul>
      {status?.ready && (
        <p className="setup-note" role="status">
          Everything needed is ready.
        </p>
      )}
    </>
  );
}
