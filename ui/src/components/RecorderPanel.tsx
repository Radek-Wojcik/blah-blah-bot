import { memo, useCallback, useEffect, useId, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { formatDuration } from "../format";
import { errorMessage, useRecordingLevels, useRecordingState, useSources } from "../hooks";
import { isIpcError } from "../ipc/tauri";
import type {
  ActiveSource,
  CycleListItem,
  DetailLevel,
  LanguageSetting,
  ReportDefaults,
  ReportMode,
  SourceInfo,
} from "../ipc/types";
import {
  doubleRecording,
  groupSources,
  kindLabel,
  restorePersistedSelection,
  selectionStableKeys,
} from "../picker";
import {
  DETAIL_LEVEL_LABELS,
  DETAIL_LEVELS,
  EMPTY_FORM,
  type GateForm,
  MODE_HELP,
  MODE_NAMES,
  REPORT_MODES,
  formFromDefaults,
  gateMessage,
  initialCycleId,
  toReportChoice,
  validateGate,
} from "../report-gate";
import type { ContinueTarget } from "../navigation";
import { isMeetingPublished } from "../processing";
import { HelpPopover } from "./HelpPopover";
import { WaveformEq } from "./WaveformEq";

export interface RecorderPanelProps {
  /** Compact mode for the tray widget vs full mode for the main window Record view. */
  compact?: boolean;
  /** Optional externally controlled project id. */
  cycleId?: string;
  /** Optional callback when the user changes the selected project. */
  onCycleChange?: (cycleId: string) => void;
  /** When set, starting a recording appends to this existing meeting instead of creating a new one. */
  continueTarget?: ContinueTarget | null;
  /** Called when the user cancels continuation mode or once the continuation recording starts. */
  onClearContinue?: () => void;
  className?: string;
}

const LiveWaveformEq = memo(function LiveWaveformEq({ active }: { active: boolean }) {
  const levels = useRecordingLevels(active);
  return <WaveformEq levels={levels} active={active} />;
});

/**
 * Self-contained recording control component ready to embed in both `RecordView.tsx` (Main UI)
 * and `Widget.tsx` (tray). Includes Project picker, Report mode selector, Source checklist
 * with `restorePersistedSelection` and auto-saving `saveLastSources`, live `WaveformEq`, elapsed
 * timer, Screenshot button, and Record/Stop button.
 */
export function RecorderPanel(props: RecorderPanelProps = {}) {
  const {
    compact = false,
    cycleId: controlledCycleId,
    onCycleChange,
    continueTarget = null,
    onClearContinue,
    className,
  } = props;
  const backend = useBackend();
  const state = useRecordingState();
  const recording = state.status === "recording";
  const { sources, refreshing: sourcesRefreshing, refresh: refreshSources } = useSources(recording);

  const [lastKeys, setLastKeys] = useState<string[] | null>(null);
  const [choice, setChoice] = useState<Set<string> | null>(null);
  const [cycles, setCycles] = useState<CycleListItem[] | null>(null);
  const [form, setForm] = useState<GateForm>(EMPTY_FORM);
  const [skipTasks, setSkipTasks] = useState(false);
  const [defaults, setDefaults] = useState<ReportDefaults | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirmAbort, setConfirmAbort] = useState(false);
  const [publishedTargetId, setPublishedTargetId] = useState<string | null>(null);
  const [publishedNotice, setPublishedNotice] = useState(false);
  // The latest callback, so a new function identity does not re-subscribe the N-9 check.
  const onClearContinueRef = useRef(onClearContinue);
  useEffect(() => {
    onClearContinueRef.current = onClearContinue;
  });
  const [switchingSystem, setSwitchingSystem] = useState(false);
  const [pendingIds, setPendingIds] = useState<Set<string>>(new Set());
  // Sources this panel just asked the backend to record; shown ticked until each one
  // reports a status of its own.
  const [startedIds, setStartedIds] = useState<Set<string>>(new Set());
  const cycleSelectId = useId();
  const modeSelectId = useId();
  const sourcesLabelId = useId();

  const loadCyclesAndSettings = useCallback(() => {
    void Promise.all([backend.listCycles(), backend.getSettings()])
      .then(([list, settings]) => {
        setCycles(list);
        setLastKeys(settings.lastSourceKeys ?? []);
        setForm((prev) => {
          const targetCycle =
            controlledCycleId ??
            (prev.cycleId && list.some((c) => c.id === prev.cycleId && c.valid)
              ? prev.cycleId
              : initialCycleId(settings.lastReport, list));
          return {
            ...prev,
            cycleId: targetCycle,
            // The one-off detail override belongs to one project: never carry it over.
            detailLevel: targetCycle === prev.cycleId ? prev.detailLevel : "",
          };
        });
      })
      .catch((e) => setError(errorMessage(e)));
  }, [backend, controlledCycleId]);

  useEffect(() => {
    if (controlledCycleId === undefined) {
      onCycleChange?.(form.cycleId);
    }
  }, [controlledCycleId, form.cycleId, onCycleChange]);

  useEffect(() => {
    loadCyclesAndSettings();
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend.onCyclesChanged(loadCyclesAndSettings).then((u) => {
      if (cancelled) u();
      else off = u;
    });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend, loadCyclesAndSettings]);

  const activeCycleId = controlledCycleId ?? form.cycleId;
  const effectiveForm: GateForm =
    activeCycleId === form.cycleId ? form : { ...form, cycleId: activeCycleId };

  // Load report defaults whenever the selected project changes.
  useEffect(() => {
    if (!activeCycleId) return;
    let cancelled = false;
    backend
      .reportDefaults(activeCycleId)
      .then((d) => {
        if (cancelled) return;
        setDefaults(d);
        setForm((prev) =>
          (controlledCycleId ?? prev.cycleId) === d.cycleId
            ? {
                ...formFromDefaults(d),
                outputLanguage: prev.outputLanguage,
                detailLevel: prev.detailLevel,
              }
            : prev,
        );
      })
      .catch((e) => {
        if (cancelled) return;
        setError(errorMessage(e));
      });
    return () => {
      cancelled = true;
    };
  }, [backend, activeCycleId, controlledCycleId]);

  const [prevRecording, setPrevRecording] = useState(recording);
  if (prevRecording !== recording) {
    setPrevRecording(recording);
    if (!recording) setStartedIds(new Set());
  }

  const picked = choice ?? restorePersistedSelection(sources, lastKeys);

  const run = (p: Promise<unknown>) => {
    setError(null);
    p.catch((e) => setError(gateMessage(isIpcError(e) ? e.code : undefined, errorMessage(e))));
  };

  const toggleSource = (sourceId: string) => {
    const next = new Set(picked);
    if (!next.delete(sourceId)) next.add(sourceId);
    setChoice(next);
    const stableKeys = selectionStableKeys(sources, next);
    setLastKeys(stableKeys);
    void backend.saveLastSources(stableKeys).catch(() => {});
  };

  // N-9: Continuation disappears as soon as the target meeting is published (manual or auto).
  useEffect(() => {
    if (!continueTarget) return;
    let cancelled = false;
    const targetId = continueTarget.meetingId;
    const check = () => {
      void backend
        .getMeeting(targetId)
        .then((d) => {
          if (cancelled) return;
          // Never switch modes under a running recording; the check runs again when it stops.
          if (recording) return;
          if (isMeetingPublished(d.summary)) {
            setPublishedTargetId(targetId);
            setPublishedNotice(true);
            onClearContinueRef.current?.();
          }
        })
        .catch(() => undefined);
    };
    check();
    let offMeetings: (() => void) | undefined;
    let offOutbox: (() => void) | undefined;
    void backend.onMeetingsChanged(check).then((u) => {
      if (cancelled) u();
      else offMeetings = u;
    });
    void backend.onOutboxChanged(check).then((u) => {
      if (cancelled) u();
      else offOutbox = u;
    });
    return () => {
      cancelled = true;
      offMeetings?.();
      offOutbox?.();
    };
  }, [backend, continueTarget, recording]);

  const activeContinueTarget =
    continueTarget && publishedTargetId !== continueTarget.meetingId ? continueTarget : null;

  const startContinuation = (abortProcessing: boolean) => {
    if (!activeContinueTarget) return;
    setError(null);
    setConfirmAbort(false);
    backend
      .continueRecording({
        meetingId: activeContinueTarget.meetingId,
        sourceIds: [...picked],
        abortProcessing,
      })
      .then(() => {
        onClearContinue?.();
      })
      .catch((e) => {
        if (isIpcError(e) && e.code === "processing_active") {
          setConfirmAbort(true);
          return;
        }
        setError(gateMessage(isIpcError(e) ? e.code : undefined, errorMessage(e)));
      });
  };

  const handleStartRecording = () => {
    setError(null);
    if (activeContinueTarget) {
      startContinuation(activeContinueTarget.abortProcessing);
      return;
    }
    const problem = validateGate(effectiveForm, defaults);
    if (problem !== null) {
      setError(problem);
      return;
    }
    run(
      backend
        .startRecording({
          sourceIds: [...picked],
          report: toReportChoice(effectiveForm),
          ...(skipTasks ? { skipTasks: true } : {}),
        })
        .then(() => {
          setStartedIds(new Set(picked));
          setSkipTasks(false);
          setForm((prev) => (prev.detailLevel === "" ? prev : { ...prev, detailLevel: "" }));
        }),
    );
  };

  const handleStopRecording = () => {
    run(backend.stopRecording());
  };

  const live = state.sources.filter((s) => s.status === "recording" || s.status === "starting");
  const activeById = new Map<string, ActiveSource>();
  for (const s of state.sources) {
    const prev = activeById.get(s.id);
    const isLive = s.status === "recording" || s.status === "starting";
    if (!prev || isLive) {
      activeById.set(s.id, s);
    }
  }
  const availableIds = new Set(sources.map((s) => s.id));
  const displaySources: SourceInfo[] = recording
    ? [
        ...sources,
        ...Array.from(activeById.values())
          .filter((s) => !availableIds.has(s.id))
          .map((s) => ({
            id: s.id,
            kind: s.kind,
            label: s.label,
            active: s.status === "recording" || s.status === "starting",
          })),
      ]
    : sources;
  const doubled = doubleRecording(displaySources, recording ? live.map((l) => l.id) : picked);
  const noCycles = cycles !== null && cycles.length === 0;
  const activeCycle = cycles?.find((c) => c.id === activeCycleId) ?? null;
  // While recording, only the recording state counts: never the project selected in the form.
  const recordingProjectName =
    state.projectName ??
    (state.cycleId ? (cycles?.find((c) => c.id === state.cycleId)?.name ?? null) : null);
  const selectedDefaults = defaults?.cycleId === activeCycleId ? defaults : null;
  const gateProblem = validateGate(effectiveForm, defaults);

  const toggleRecordingSource = (sourceId: string, currentlyLive: boolean) => {
    if (pendingIds.has(sourceId)) return;
    const setPending = (on: boolean) =>
      setPendingIds((prev) => {
        const next = new Set(prev);
        if (on) next.add(sourceId);
        else next.delete(sourceId);
        return next;
      });
    setPending(true);
    setError(null);
    const action = currentlyLive ? backend.removeSource(sourceId) : backend.addSource(sourceId);
    action
      .catch((e) => {
        // Already added (a race with the tray or a double click) is the state we wanted.
        if (!currentlyLive && isIpcError(e) && e.code === "source_already_added") return;
        setError(gateMessage(isIpcError(e) ? e.code : undefined, errorMessage(e)));
      })
      .finally(() => setPending(false));
  };

  const actionControls = (
    <div className={compact ? "actions" : "actions record-primary-actions"}>
      {recording ? (
        <>
          <button
            type="button"
            className={compact ? "btn btn-stop" : "btn btn-stop btn-stop-primary"}
            onClick={handleStopRecording}
          >
            Stop
          </button>
          <button type="button" className="btn" onClick={() => run(backend.takeScreenshot())}>
            Screenshot
            {state.screenshotCount > 0 && <span className="count">{state.screenshotCount}</span>}
          </button>
        </>
      ) : (
        <button
          type="button"
          className={compact ? "btn btn-record" : "btn btn-record btn-record-primary"}
          disabled={picked.size === 0 || (!activeContinueTarget && gateProblem !== null)}
          onClick={handleStartRecording}
        >
          {activeContinueTarget ? "Continue recording" : "Record"}
        </button>
      )}
    </div>
  );

  const feedback = (
    <>
      {confirmAbort && (
        <div className="panel quiet" role="alertdialog" aria-label="Stop processing">
          <div className="panel-body">
            <p>Stop processing and continue recording?</p>
            <button type="button" className="btn btn-small" onClick={() => startContinuation(true)}>
              Stop and continue
            </button>{" "}
            <button
              type="button"
              className="btn btn-small btn-ghost"
              onClick={() => setConfirmAbort(false)}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
      {publishedNotice && !activeContinueTarget && (
        <p className="section-hint" role="status">
          This meeting was published; continuing it is no longer possible.
        </p>
      )}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
    </>
  );

  return (
    <div
      className={[
        "recorder-panel",
        compact ? "widget recorder-panel-compact" : "recorder-panel-full",
        className ?? "",
      ]
        .filter(Boolean)
        .join(" ")}
      role="region"
      aria-label="Recorder"
    >
      <div className="panel record-current-panel">
        <div className="panel-body">
          <div className="recording-status-row">
            <span className={recording ? "chip chip-live" : "chip"}>
              <span className={recording ? "dot dot-live" : "dot"} aria-hidden="true" />
              {recording ? (state.continuing ? "Continuing" : "Recording") : "Standby"}
            </span>
            {recording && recordingProjectName && (
              <span
                className="badge badge-project recording-project-label"
                aria-label={`Project ${recordingProjectName}`}
              >
                {recordingProjectName}
              </span>
            )}
          </div>
          <div className="readout">
            <span
              className={recording ? "timer glitch glitch-fast" : "timer glitch"}
              data-text={formatDuration(state.elapsedMs)}
              aria-label="Elapsed time"
            >
              {formatDuration(state.elapsedMs)}
            </span>
            <LiveWaveformEq active={recording} />
          </div>
          {!compact && actionControls}
          {!compact && feedback}
        </div>
      </div>

      {!recording && activeContinueTarget && (
        <div className="panel quiet recorder-continue-panel" role="status">
          <div
            className="panel-body"
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: "8px",
              flexWrap: "wrap",
            }}
          >
            <span>
              Continuing recording into <strong>{activeContinueTarget.title}</strong>
            </span>
            {onClearContinue && (
              <button type="button" className="btn btn-small btn-ghost" onClick={onClearContinue}>
                Cancel
              </button>
            )}
          </div>
        </div>
      )}

      {!recording && !activeContinueTarget && (
        <div className="panel quiet recorder-config-panel">
          <div className="panel-body">
            <div className="recorder-config-grid">
              {noCycles ? (
                <p className="modal-text">
                  No project exists yet. Create a project in the Projects tab to configure
                  participants and report templates.
                </p>
              ) : (
                <div className="inline-field">
                  <div className="field-label-row">
                    <label htmlFor={cycleSelectId}>Project</label>
                    <HelpPopover
                      title="Project"
                      text="Each project stores its participants, glossary, report templates, and publishing targets."
                      recommended="Pick the project that matches this meeting series."
                    />
                  </div>
                  <select
                    id={cycleSelectId}
                    aria-label="Project"
                    value={activeCycleId}
                    onChange={(e) => {
                      const nextId = e.target.value;
                      setDefaults(null);
                      setSkipTasks(false);
                      setForm({ ...EMPTY_FORM, cycleId: nextId });
                      onCycleChange?.(nextId);
                    }}
                  >
                    <option value="" disabled hidden>
                      Choose a project…
                    </option>
                    {(cycles ?? []).map((c) => (
                      <option key={c.id} value={c.id} disabled={!c.valid}>
                        {c.name}
                        {c.valid ? "" : " (needs fixing)"}
                      </option>
                    ))}
                  </select>
                </div>
              )}

              {!noCycles && activeCycleId !== "" && (
                <>
                  <div className="inline-field">
                    <div className="field-label-row">
                      <label htmlFor={modeSelectId}>Report mode</label>
                      <HelpPopover
                        title="Report mode"
                        text="Controls how extracted tasks, decisions, and notes are organized into sections."
                        recommended="Auto or Fixed for general meetings; Template or By type for recurring formats."
                      />
                    </div>
                    <select
                      id={modeSelectId}
                      aria-label="Report mode"
                      value={form.mode}
                      onChange={(e) =>
                        setForm((prev) => ({
                          ...prev,
                          mode: e.target.value as ReportMode | "",
                        }))
                      }
                    >
                      <option value="">Choose a report mode…</option>
                      {REPORT_MODES.map((m) => (
                        <option key={m} value={m}>
                          {MODE_NAMES[m]}
                        </option>
                      ))}
                    </select>
                    {form.mode !== "" && <small>{MODE_HELP[form.mode]}</small>}
                  </div>

                  {form.mode === "template" && (
                    <label className="inline-field">
                      Template
                      <select
                        aria-label="Template"
                        value={form.template}
                        onChange={(e) =>
                          setForm((prev) => ({
                            ...prev,
                            template: e.target.value,
                          }))
                        }
                      >
                        <option value="">Choose a template…</option>
                        {(selectedDefaults?.templates ?? []).map((t) => (
                          <option key={t.name} value={t.name}>
                            {t.name}
                            {t.sections.length > 0 ? ` (${t.sections.length} sections)` : ""}
                          </option>
                        ))}
                      </select>
                    </label>
                  )}

                  {form.mode === "by-type" && (
                    <label className="inline-field">
                      Meeting type
                      <select
                        aria-label="Meeting type"
                        value={form.meetingType}
                        onChange={(e) =>
                          setForm((prev) => ({
                            ...prev,
                            meetingType: e.target.value,
                          }))
                        }
                      >
                        <option value="">Choose the meeting type…</option>
                        {(selectedDefaults?.meetingTypes ?? []).map((t) => (
                          <option key={t.name} value={t.name}>
                            {t.name} → {t.template}
                          </option>
                        ))}
                      </select>
                    </label>
                  )}

                  <label className="inline-field">
                    Report language
                    <select
                      aria-label="Report language"
                      value={form.outputLanguage}
                      onChange={(e) =>
                        setForm((prev) => ({
                          ...prev,
                          outputLanguage: e.target.value as LanguageSetting | "",
                        }))
                      }
                    >
                      <option value="">
                        Project setting
                        {selectedDefaults ? ` (${selectedDefaults.outputLanguage})` : ""}
                      </option>
                      <option value="auto">Auto (the language of the meeting)</option>
                      <option value="pl">Polish</option>
                      <option value="en">English</option>
                    </select>
                  </label>

                  <label className="inline-field">
                    Report detail
                    <select
                      aria-label="Report detail"
                      value={form.detailLevel}
                      onChange={(e) =>
                        setForm((prev) => ({
                          ...prev,
                          detailLevel: e.target.value as DetailLevel | "",
                        }))
                      }
                    >
                      <option value="">
                        Project setting
                        {selectedDefaults?.detailLevel
                          ? ` (${DETAIL_LEVEL_LABELS[selectedDefaults.detailLevel]})`
                          : ""}
                      </option>
                      {DETAIL_LEVELS.map((lvl) => (
                        <option key={lvl} value={lvl}>
                          {DETAIL_LEVEL_LABELS[lvl]}
                        </option>
                      ))}
                    </select>
                    <small>
                      Applies to this meeting only. Recordings started from a hotkey, the tray or
                      the call prompt use the project setting.
                    </small>
                  </label>

                  <label
                    className="check recorder-skip-tasks"
                    title="Tasks will not be created or published for this recording. The meeting will be tagged NO TASKS."
                  >
                    <input
                      type="checkbox"
                      checked={skipTasks}
                      onChange={(e) => setSkipTasks(e.target.checked)}
                    />
                    Don&apos;t create tasks
                  </label>
                </>
              )}
            </div>

            {!noCycles && activeCycleId !== "" && (
              <div className="actions" style={{ marginTop: 10 }}>
                <button
                  className="btn btn-small"
                  type="button"
                  title={
                    activeCycle ? `Open briefing of ${activeCycle.name}` : "Open project briefing"
                  }
                  onClick={() =>
                    backend.openBriefing(activeCycleId).catch((e) => setError(errorMessage(e)))
                  }
                >
                  Open briefing
                </button>
              </div>
            )}
          </div>
        </div>
      )}

      <div className="panel quiet grow recorder-sources">
        <div className="panel-body recorder-sources-scroll">
          <fieldset className="picker" aria-labelledby={sourcesLabelId}>
            <legend style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <span id={sourcesLabelId}>Sources</span>
              <RefreshSourcesButton refreshing={sourcesRefreshing} onRefresh={refreshSources} />
            </legend>
            {groupSources(displaySources).map((section) => (
              <div
                key={section.id}
                className="pick-section"
                role="group"
                aria-label={section.title}
              >
                <p className="pick-heading" aria-hidden="true">
                  {section.title}
                </p>
                {section.rows.map((row) => {
                  if (row.type === "heading") {
                    return (
                      <p key={`h-${row.text}`} className="pick-subheading">
                        {row.text}
                      </p>
                    );
                  }
                  const active = recording ? activeById.get(row.source.id) : undefined;
                  const isLive =
                    active !== undefined &&
                    (active.status === "recording" || active.status === "starting");
                  const unavailable = recording && !isLive && !availableIds.has(row.source.id);
                  // Right after start the backend may not list a picked source yet: keep it
                  // ticked until it reports a status of its own.
                  const startingUp =
                    recording && active === undefined && startedIds.has(row.source.id);
                  return (
                    <PickRow
                      key={row.source.id}
                      source={row.source}
                      checked={recording ? isLive || startingUp : picked.has(row.source.id)}
                      disabled={unavailable || pendingIds.has(row.source.id)}
                      activeSource={active}
                      onToggle={() =>
                        recording
                          ? toggleRecordingSource(row.source.id, isLive || startingUp)
                          : toggleSource(row.source.id)
                      }
                    />
                  );
                })}
              </div>
            ))}
          </fieldset>
        </div>
      </div>

      {recording && (
        <p className="pick-hint">
          To add a new browser tab mid-recording, start capture from the browser extension first.
        </p>
      )}

      {recording &&
        state.sources
          .filter((s) => s.silentWarning && (s.status === "recording" || s.status === "starting"))
          .map((s) => (
            <div key={`silence-${s.id}`} className="pick-warning" role="alert">
              <span>{s.label}: no audio captured, try System audio</span>
              <button
                type="button"
                className="btn btn-small"
                disabled={switchingSystem}
                onClick={() => {
                  const sysId =
                    sources.find((src) => src.kind === "system")?.id ?? "system:default";
                  setSwitchingSystem(true);
                  run(
                    backend
                      .addSource(sysId)
                      .catch((e) => {
                        if (!isIpcError(e) || e.code !== "source_already_added") throw e;
                      })
                      .then(() => backend.removeSource(s.id))
                      .finally(() => setSwitchingSystem(false)),
                  );
                }}
              >
                Switch to System audio
              </button>
            </div>
          ))}

      {doubled && (
        <p className="pick-warning" role="status">
          {doubled}
        </p>
      )}

      {compact && feedback}

      {compact && actionControls}
    </div>
  );
}

function RefreshSourcesButton(props: { refreshing: boolean; onRefresh: () => void }) {
  const { refreshing, onRefresh } = props;
  return (
    <button
      type="button"
      className="icon-btn"
      aria-label="Refresh sources"
      aria-busy={refreshing}
      title={refreshing ? "Refreshing sources…" : "Refresh sources"}
      aria-disabled={refreshing}
      onClick={() => {
        if (!refreshing) onRefresh();
      }}
      style={{
        display: "inline-flex",
        alignItems: "center",
        justifyContent: "center",
        padding: "2px 4px",
        fontSize: "1em",
        opacity: refreshing ? 0.55 : 1,
      }}
    >
      <svg
        viewBox="0 0 16 16"
        width="14"
        height="14"
        aria-hidden="true"
        data-spinning={refreshing ? "true" : "false"}
        fill="none"
        stroke="currentColor"
        strokeWidth="1.6"
        strokeLinecap="round"
        strokeLinejoin="round"
        style={{
          transform: refreshing ? "rotate(180deg)" : "none",
          transition: "transform 0.35s ease",
        }}
      >
        <path d="M13.5 8a5.5 5.5 0 0 0-9.6-3.7L2.5 5.7" />
        <path d="M2.5 2.5v3.2h3.2" />
        <path d="M2.5 8a5.5 5.5 0 0 0 9.6 3.7l1.4-1.4" />
        <path d="M13.5 13.5v-3.2h-3.2" />
      </svg>
    </button>
  );
}

function PickRow(props: {
  source: SourceInfo;
  checked: boolean;
  disabled?: boolean;
  activeSource?: ActiveSource;
  onToggle: () => void;
}) {
  const { source, checked, disabled = false, activeSource, onToggle } = props;
  const hintId = source.hint ? `hint-${source.id}` : undefined;
  const isLive =
    activeSource !== undefined &&
    (activeSource.status === "recording" || activeSource.status === "starting");
  const isEnded =
    activeSource !== undefined &&
    (activeSource.status === "ended" || activeSource.status === "error");
  return (
    <div className={isEnded ? "pick-item pick-item-ended" : "pick-item"}>
      <label className="pick-row">
        <input
          type="checkbox"
          checked={checked}
          disabled={disabled}
          onChange={onToggle}
          aria-label={source.label}
          aria-describedby={hintId}
        />
        <span className="pick-label">{source.label}</span>
        {isLive && (
          <span
            className="meter"
            role="img"
            aria-label={`Level ${Math.round(activeSource.level * 100)} percent`}
          >
            <span
              className="meter-fill"
              style={{ transform: `scaleX(${Math.max(0, Math.min(1, activeSource.level))})` }}
            />
          </span>
        )}
        {isEnded && <span className="source-detail">{activeSource.detail ?? "Ended"}</span>}
        <span className="pick-kind">{kindLabel(source)}</span>
      </label>
      {source.hint && (
        <p id={hintId} className="pick-hint">
          {source.hint}
        </p>
      )}
    </div>
  );
}
