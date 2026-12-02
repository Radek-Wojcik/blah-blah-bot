import { useCallback, useEffect, useId, useState } from "react";
import { useBackend } from "../backend-context";
import { formatDuration } from "../format";
import { errorMessage, useRecordingLevels, useRecordingState, useSources } from "../hooks";
import { isIpcError } from "../ipc/tauri";
import type {
  ActiveSource,
  CycleListItem,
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
  const levels = useRecordingLevels(recording);
  const { sources, refreshing: sourcesRefreshing, refresh: refreshSources } = useSources(recording);

  const [lastKeys, setLastKeys] = useState<string[] | null>(null);
  const [choice, setChoice] = useState<Set<string> | null>(null);
  const [cycles, setCycles] = useState<CycleListItem[] | null>(null);
  const [form, setForm] = useState<GateForm>(EMPTY_FORM);
  const [defaults, setDefaults] = useState<ReportDefaults | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirmAbort, setConfirmAbort] = useState(false);
  const [switchingSystem, setSwitchingSystem] = useState(false);
  const cycleSelectId = useId();
  const modeSelectId = useId();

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
            ? { ...formFromDefaults(d), outputLanguage: prev.outputLanguage }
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

  const startContinuation = (abortProcessing: boolean) => {
    if (!continueTarget) return;
    setError(null);
    setConfirmAbort(false);
    backend
      .continueRecording({
        meetingId: continueTarget.meetingId,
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
    if (continueTarget) {
      startContinuation(continueTarget.abortProcessing);
      return;
    }
    const problem = validateGate(effectiveForm, defaults);
    if (problem !== null) {
      setError(problem);
      return;
    }
    run(
      backend.startRecording({
        sourceIds: [...picked],
        report: toReportChoice(effectiveForm),
      }),
    );
  };

  const handleStopRecording = () => {
    run(backend.stopRecording());
  };

  const live = state.sources.filter((s) => s.status === "recording" || s.status === "starting");
  const addable = sources.filter((s) => !live.some((l) => l.id === s.id));
  const doubled = doubleRecording(sources, recording ? live.map((l) => l.id) : picked);
  const noCycles = cycles !== null && cycles.length === 0;
  const activeCycle = cycles?.find((c) => c.id === activeCycleId) ?? null;
  const selectedDefaults = defaults?.cycleId === activeCycleId ? defaults : null;
  const gateProblem = validateGate(effectiveForm, defaults);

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
      <div className="panel">
        <div className="panel-body">
          <span className={recording ? "chip chip-live" : "chip"}>
            <span className={recording ? "dot dot-live" : "dot"} aria-hidden="true" />
            {recording ? (state.continuing ? "Continuing" : "Recording") : "Standby"}
          </span>
          <div className="readout">
            <span
              className={recording ? "timer glitch glitch-fast" : "timer glitch"}
              data-text={formatDuration(state.elapsedMs)}
              aria-label="Elapsed time"
            >
              {formatDuration(state.elapsedMs)}
            </span>
            <WaveformEq levels={levels} active={recording} />
          </div>
        </div>
      </div>

      {!recording && continueTarget && (
        <div className="panel quiet" role="status">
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
              Continuing recording into <strong>{continueTarget.title}</strong>
            </span>
            {onClearContinue && (
              <button type="button" className="btn btn-small btn-ghost" onClick={onClearContinue}>
                Cancel
              </button>
            )}
          </div>
        </div>
      )}

      {!recording && !continueTarget && (
        <div className="panel quiet">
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
                      setForm({ ...EMPTY_FORM, cycleId: nextId });
                      onCycleChange?.(nextId);
                    }}
                  >
                    <option value="">Choose a project…</option>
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
          {recording ? (
            <>
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 6,
                  marginBottom: 6,
                  color: "var(--muted)",
                  fontSize: "0.7em",
                  letterSpacing: "0.25em",
                  textTransform: "uppercase",
                }}
              >
                <span>Sources</span>
                <RefreshSourcesButton refreshing={sourcesRefreshing} onRefresh={refreshSources} />
              </div>
              <ul className="source-list" aria-label="Recorded sources">
                {state.sources.map((s) => (
                  <ActiveRow
                    key={s.id}
                    source={s}
                    onRemove={() => run(backend.removeSource(s.id))}
                  />
                ))}
              </ul>
            </>
          ) : (
            <fieldset className="picker" aria-labelledby="picker-sources-label">
              <legend style={{ display: "flex", alignItems: "center", gap: 6 }}>
                <span id="picker-sources-label">Sources</span>
                <RefreshSourcesButton refreshing={sourcesRefreshing} onRefresh={refreshSources} />
              </legend>
              {groupSources(sources).map((section) => (
                <div
                  key={section.id}
                  className="pick-section"
                  role="group"
                  aria-label={section.title}
                >
                  <p className="pick-heading" aria-hidden="true">
                    {section.title}
                  </p>
                  {section.rows.map((row) =>
                    row.type === "heading" ? (
                      <p key={`h-${row.text}`} className="pick-subheading">
                        {row.text}
                      </p>
                    ) : (
                      <PickRow
                        key={row.source.id}
                        source={row.source}
                        checked={picked.has(row.source.id)}
                        onToggle={() => toggleSource(row.source.id)}
                      />
                    ),
                  )}
                </div>
              ))}
            </fieldset>
          )}
        </div>
      </div>

      {recording && addable.length > 0 && (
        <div className="add-row">
          <label htmlFor="recorder-add-source">Add source</label>
          <select
            id="recorder-add-source"
            value=""
            onChange={(e) => e.target.value && run(backend.addSource(e.target.value))}
          >
            <option value="">Choose…</option>
            {addable.map((s) => (
              <option key={s.id} value={s.id}>
                {s.label}
              </option>
            ))}
          </select>
        </div>
      )}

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
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}

      <div className="actions">
        {recording ? (
          <>
            <button type="button" className="btn" onClick={() => run(backend.takeScreenshot())}>
              Screenshot
              {state.screenshotCount > 0 && <span className="count">{state.screenshotCount}</span>}
            </button>
            <button type="button" className="btn btn-stop" onClick={handleStopRecording}>
              Stop
            </button>
          </>
        ) : (
          <button
            type="button"
            className="btn btn-record"
            disabled={picked.size === 0 || (!continueTarget && gateProblem !== null)}
            onClick={handleStartRecording}
          >
            {continueTarget ? "Continue recording" : "Record"}
          </button>
        )}
      </div>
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

function PickRow(props: { source: SourceInfo; checked: boolean; onToggle: () => void }) {
  const { source, checked, onToggle } = props;
  const hintId = source.hint ? `hint-${source.id}` : undefined;
  return (
    <div className="pick-item">
      <label className="pick-row">
        <input type="checkbox" checked={checked} onChange={onToggle} aria-describedby={hintId} />
        <span className="pick-label">{source.label}</span>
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

function ActiveRow(props: { source: ActiveSource; onRemove: () => void }) {
  const { source, onRemove } = props;
  const ended = source.status === "ended" || source.status === "error";
  return (
    <li className={ended ? "source-row source-ended" : "source-row"}>
      <span className="source-label">{source.label}</span>
      {ended ? (
        <span className="source-detail">{source.detail ?? "Ended"}</span>
      ) : (
        <>
          <span
            className="meter"
            role="img"
            aria-label={`Level ${Math.round(source.level * 100)} percent`}
          >
            <span className="meter-fill" style={{ width: `${Math.round(source.level * 100)}%` }} />
          </span>
          <button
            type="button"
            className="icon-btn"
            aria-label={`Remove ${source.label}`}
            onClick={onRemove}
          >
            ×
          </button>
        </>
      )}
    </li>
  );
}
