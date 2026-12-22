import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { keepTopics, recentDone, statusLine, updateFailed } from "../briefing";
import {
  BriefingTaskRow,
  CollapsibleDoneList,
  loadDismissedTasks,
  sortTasksByUrgency,
  taskDismissKey,
  TASKS_INITIAL_LIMIT,
  tasksSummaryLine,
  TopicList,
} from "../components/BriefingPanels";
import { HelpPopover } from "../components/HelpPopover";
import { HotkeyCapture } from "../components/HotkeyCapture";
import { RecorderPanel } from "../components/RecorderPanel";
import { isInboxCycle } from "../cycles";
import { errorMessage } from "../hooks";
import {
  DEFAULT_RECORD_HOTKEY,
  DEFAULT_SCREENSHOT_HOTKEY,
  notifySettingsChanged,
  onSettingsChanged,
} from "../hotkeys";
import type { Briefing, HotkeyStatus, Settings } from "../ipc/types";
import type { ContinueTarget } from "../navigation";

export interface RecordViewProps {
  continueTarget?: ContinueTarget | null;
  onClearContinue?: () => void;
}

/**
 * Dedicated Main UI recording screen with source selection, live audio levels,
 * project/report configuration, quick hotkey/source tips, and a live briefing
 * panel for the selected project.
 */
export function RecordView(props: RecordViewProps = {}) {
  const { continueTarget = null, onClearContinue } = props;
  const backend = useBackend();
  const [settings, setSettings] = useState<Settings | null>(null);
  const [savingHotkey, setSavingHotkey] = useState(false);
  const [hotkeyError, setHotkeyError] = useState<string | null>(null);
  const [hotkeyStatus, setHotkeyStatus] = useState<HotkeyStatus | null>(null);
  const [selectedCycleId, setSelectedCycleId] = useState<string>(continueTarget?.cycleId ?? "");
  const [briefing, setBriefing] = useState<Briefing | null>(null);
  const [briefingRefreshing, setBriefingRefreshing] = useState(false);
  const [briefingError, setBriefingError] = useState<string | null>(null);
  const [dismissedTasks, setDismissedTasks] = useState<Set<string>>(new Set());
  const [tipsOpen, setTipsOpen] = useState(false);
  const tipsAnchorRef = useRef<HTMLDivElement | null>(null);
  const tipsToggleRef = useRef<HTMLButtonElement | null>(null);

  const loadHotkeyStatus = useCallback(() => {
    void backend
      .hotkeyStatus()
      .then((st) => setHotkeyStatus(st))
      .catch(() => {});
  }, [backend]);

  const loadSettings = useCallback(() => {
    let cancelled = false;
    void backend
      .getSettings()
      .then((s) => {
        if (!cancelled) setSettings(s);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [backend]);

  useEffect(() => {
    const cancel = loadSettings();
    loadHotkeyStatus();
    const unsub = onSettingsChanged(() => {
      loadHotkeyStatus();
      void backend
        .getSettings()
        .then((s) => setSettings(s))
        .catch(() => {});
    });
    return () => {
      cancel();
      unsub();
    };
  }, [backend, loadSettings, loadHotkeyStatus]);

  const requestSeq = useRef(0);

  const loadBriefing = useCallback(
    (cycleId: string, forcePull: boolean) => {
      const seq = ++requestSeq.current;
      if (!cycleId) {
        setBriefing(null);
        setBriefingError(null);
        setBriefingRefreshing(false);
        return;
      }
      setBriefingError(null);
      setBriefingRefreshing(true);
      void backend
        .getBriefing(cycleId, forcePull)
        .then((b) => {
          if (seq !== requestSeq.current) return;
          setBriefing((shown) => (forcePull ? keepTopics(shown, b) : b));
        })
        .catch((e) => {
          if (seq === requestSeq.current) setBriefingError(errorMessage(e));
        })
        .finally(() => {
          if (seq === requestSeq.current) setBriefingRefreshing(false);
        });
    },
    [backend],
  );

  const [prevCycleId, setPrevCycleId] = useState(selectedCycleId);
  if (prevCycleId !== selectedCycleId) {
    setPrevCycleId(selectedCycleId);
    setBriefing(null);
    setBriefingError(null);
    setBriefingRefreshing(selectedCycleId !== "");
    setDismissedTasks(selectedCycleId ? loadDismissedTasks(selectedCycleId) : new Set());
  }

  useEffect(() => {
    if (!selectedCycleId) return;
    // A newer request (a `cycles-changed` reload) must not be overwritten by this older answer.
    const seq = ++requestSeq.current;
    void backend
      .getBriefing(selectedCycleId, false)
      .then((cached) => {
        if (seq === requestSeq.current) setBriefing(cached);
      })
      .catch((e) => {
        if (seq === requestSeq.current) setBriefingError(errorMessage(e));
      })
      .finally(() => {
        if (seq === requestSeq.current) setBriefingRefreshing(false);
      });
    return () => {
      requestSeq.current += 1;
    };
  }, [backend, selectedCycleId]);

  useEffect(() => {
    if (!selectedCycleId) return;
    let cancelled = false;
    let unsub: (() => void) | null = null;
    void backend
      .onCyclesChanged(() => {
        if (!cancelled) loadBriefing(selectedCycleId, false);
      })
      .then((u) => {
        if (cancelled) u();
        else unsub = u;
      });
    return () => {
      cancelled = true;
      unsub?.();
    };
  }, [backend, selectedCycleId, loadBriefing]);

  const sortedTasks = useMemo(
    () =>
      briefing
        ? sortTasksByUrgency(briefing).filter((i) => !dismissedTasks.has(taskDismissKey(i.task)))
        : [],
    [briefing, dismissedTasks],
  );
  const doneTasks = useMemo(() => recentDone(briefing, dismissedTasks), [briefing, dismissedTasks]);
  const overdueTasksCount = useMemo(
    () => sortedTasks.filter((item) => item.task.overdue).length,
    [sortedTasks],
  );
  const topTasks = sortedTasks.slice(0, TASKS_INITIAL_LIMIT);
  const extraTasks = sortedTasks.slice(TASKS_INITIAL_LIMIT);
  const briefingStatus = briefing ? statusLine(briefing, briefingRefreshing) : null;

  const toggleTaskDone = useCallback(
    (taskKey: string, nextDone: boolean) => {
      if (!selectedCycleId) return;
      setBriefingError(null);
      void backend
        .setTaskDone(selectedCycleId, taskKey, nextDone)
        .catch((e) => setBriefingError(errorMessage(e)))
        .finally(() => loadBriefing(selectedCycleId, false));
    },
    [backend, selectedCycleId, loadBriefing],
  );

  const toggleTopicAddressed = useCallback(
    (topicId: string, addressed: boolean) => {
      if (!selectedCycleId) return;
      setBriefingError(null);
      void backend
        .setTopicAddressed(selectedCycleId, topicId, addressed)
        .catch((e) => setBriefingError(errorMessage(e)))
        .finally(() => loadBriefing(selectedCycleId, false));
    },
    [backend, selectedCycleId, loadBriefing],
  );

  const recordHotkey = settings?.recordHotkey ?? DEFAULT_RECORD_HOTKEY;
  const screenshotHotkey = settings?.screenshotHotkey ?? DEFAULT_SCREENSHOT_HOTKEY;
  const hasHotkeyIssue = Boolean(
    hotkeyError || hotkeyStatus?.recordError || hotkeyStatus?.screenshotError,
  );

  useEffect(() => {
    if (!tipsOpen) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      const target = e.target;
      if (target instanceof HTMLElement && target.closest('[data-hotkey-capturing="true"]')) return;
      e.preventDefault();
      setTipsOpen(false);
      tipsToggleRef.current?.focus();
    };
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (target && tipsAnchorRef.current && !tipsAnchorRef.current.contains(target)) {
        setTipsOpen(false);
      }
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onPointerDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onPointerDown);
    };
  }, [tipsOpen]);

  const updateHotkey = async (field: "recordHotkey" | "screenshotHotkey", next: string) => {
    setHotkeyError(null);
    setSavingHotkey(true);
    try {
      const latest = await backend.getSettings();
      const updated: Settings = { ...latest, [field]: next };
      await backend.saveSettings(updated);
      setSettings(updated);
      loadHotkeyStatus();
      notifySettingsChanged();
    } catch (err) {
      setHotkeyError(errorMessage(err));
    } finally {
      setSavingHotkey(false);
    }
  };

  return (
    <>
      <div className="page-head record-page-head">
        <div className="record-page-title">
          <h2>
            <span className="glitch" data-text="Record">
              Record
            </span>
          </h2>
          <HelpPopover
            title="Main window recorder"
            text="Start and monitor a meeting recording directly from the main window, or use the tray widget anytime."
            recommended="Select your microphone plus either the call app or specific captured browser tabs."
          />
        </div>

        <div className="record-tips-anchor" ref={tipsAnchorRef}>
          <span className="record-shortcut-hint" aria-label="Recording shortcuts">
            <span className="record-shortcut-item">
              <span className="record-shortcut-label">Record / Stop</span>
              <kbd>{recordHotkey}</kbd>
            </span>
            <span className="record-shortcut-item">
              <span className="record-shortcut-label">Screenshot</span>
              <kbd>{screenshotHotkey}</kbd>
            </span>
          </span>
          <button
            ref={tipsToggleRef}
            type="button"
            className="btn btn-small btn-ghost record-tips-toggle"
            aria-expanded={tipsOpen}
            aria-controls={tipsOpen ? "record-tips-panel" : undefined}
            onClick={() => setTipsOpen((open) => !open)}
          >
            Recording tips
            {hasHotkeyIssue && (
              <span className="record-tips-alert-dot" role="img" aria-label="Hotkey issue" />
            )}
          </button>

          {tipsOpen && (
            <aside
              id="record-tips-panel"
              className="panel quiet record-tips-popover"
              aria-label="Recording tips"
            >
              <div className="panel-body">
                <div className="record-tips-header">
                  <h3 className="card-title">
                    Recording tips
                    <HelpPopover
                      title="Source selection & hotkeys"
                      text="Your last picked microphone, apps, and browser tabs are remembered automatically for the next session."
                      recommended="Avoid picking both individual Chrome tabs and 'Chrome (whole browser)' at the same time to prevent double audio."
                    />
                  </h3>
                  <button
                    type="button"
                    className="btn btn-small btn-ghost"
                    aria-label="Close recording tips"
                    onClick={() => {
                      setTipsOpen(false);
                      tipsToggleRef.current?.focus();
                    }}
                  >
                    Close
                  </button>
                </div>
                <p className="section-hint">
                  Pick your microphone and the application or browser tab playing the call.
                  Selections are saved automatically between restarts.
                </p>
                <div className="record-hotkeys">
                  <HotkeyCapture
                    id="record-view-record-hotkey"
                    label="Record / Stop"
                    value={recordHotkey}
                    otherHotkey={screenshotHotkey}
                    registrationError={hotkeyStatus?.recordError ?? null}
                    disabled={savingHotkey}
                    onChange={(next) => void updateHotkey("recordHotkey", next)}
                  />
                  <HotkeyCapture
                    id="record-view-screenshot-hotkey"
                    label="Region screenshot"
                    value={screenshotHotkey}
                    otherHotkey={recordHotkey}
                    registrationError={hotkeyStatus?.screenshotError ?? null}
                    disabled={savingHotkey}
                    onChange={(next) => void updateHotkey("screenshotHotkey", next)}
                  />
                  {hotkeyError && (
                    <p className="error" role="alert">
                      {hotkeyError}
                    </p>
                  )}
                </div>
                <p className="section-hint">
                  You can add or remove microphones, applications, system audio, and captured
                  browser tabs while recording is active by ticking or unticking them in Sources.
                  Sources refresh automatically, or use the refresh button next to Sources.
                  Uncaptured browser tabs must be started from the browser extension before they can
                  be added live. You can also capture region screenshots at any time.
                </p>
              </div>
            </aside>
          )}
        </div>
      </div>

      {hasHotkeyIssue && !tipsOpen && (
        <p className="error record-hotkey-issue" role="alert">
          Hotkey problem:{" "}
          {hotkeyError ?? hotkeyStatus?.recordError ?? hotkeyStatus?.screenshotError} Open Recording
          tips to change the shortcut.
        </p>
      )}

      <div className="record-tab-grid">
        <div className="record-tab-left">
          <RecorderPanel
            compact={false}
            cycleId={continueTarget ? continueTarget.cycleId : undefined}
            onCycleChange={setSelectedCycleId}
            continueTarget={continueTarget}
            onClearContinue={onClearContinue}
          />
        </div>

        <div className="record-tab-right">
          <section className="panel record-briefing-panel" aria-label="Project briefing">
            <div className="panel-body">
              <div className="publish-head">
                <h3 className="sub-head">
                  {briefing?.cycleName ? `Briefing · ${briefing.cycleName}` : "Project briefing"}
                </h3>
                {briefing?.offline && <span className="badge badge-job-failed">Offline</span>}
                {selectedCycleId !== "" && (
                  <span className="head-actions">
                    <button
                      type="button"
                      className="btn btn-small"
                      disabled={briefingRefreshing}
                      onClick={() => loadBriefing(selectedCycleId, true)}
                    >
                      {briefingRefreshing ? "Refreshing…" : "Refresh"}
                    </button>
                  </span>
                )}
              </div>

              {selectedCycleId === "" ? (
                <p className="empty">Choose a project to view its briefing.</p>
              ) : (
                <>
                  {briefingStatus && (
                    <p
                      className={
                        briefingStatus.tone === "stale"
                          ? "brief-status brief-stale"
                          : "brief-status"
                      }
                      role="status"
                    >
                      {briefingStatus.text}
                    </p>
                  )}

                  {briefingError && (
                    <p className="error" role="alert">
                      {briefingError}
                    </p>
                  )}

                  {!briefing && !briefingError && (
                    <p className="empty">Loading project briefing…</p>
                  )}

                  {briefing && (
                    <div className="record-briefing-sections">
                      {!isInboxCycle(selectedCycleId) && (
                        <div>
                          <h4 className="field-head" style={{ marginTop: 0 }}>
                            What to discuss next
                          </h4>
                          <TopicList
                            topics={briefing.topics}
                            offline={updateFailed(briefing)}
                            onToggleAddressed={toggleTopicAddressed}
                          />
                        </div>
                      )}

                      <div>
                        <div className="publish-head">
                          <h4 className="field-head" style={{ marginTop: 0 }}>
                            Tasks
                          </h4>
                          <span className="chip">
                            {tasksSummaryLine(sortedTasks.length, overdueTasksCount)}
                          </span>
                        </div>
                        {sortedTasks.length === 0 ? (
                          <p className="empty">No open tasks for this project.</p>
                        ) : (
                          <>
                            <ol className="cycle-rows" aria-label="Urgent tasks">
                              {topTasks.map((item, i) => (
                                <BriefingTaskRow
                                  key={item.task.id}
                                  item={item}
                                  index={i + 1}
                                  today={briefing.today}
                                  onToggleDone={toggleTaskDone}
                                />
                              ))}
                            </ol>
                            {extraTasks.length > 0 && (
                              <details className="brief-done">
                                <summary>
                                  Show {extraTasks.length} more{" "}
                                  {extraTasks.length === 1 ? "task" : "tasks"}
                                </summary>
                                <ol
                                  className="cycle-rows"
                                  start={TASKS_INITIAL_LIMIT + 1}
                                  aria-label="More urgent tasks"
                                >
                                  {extraTasks.map((item, i) => (
                                    <BriefingTaskRow
                                      key={item.task.id}
                                      item={item}
                                      index={TASKS_INITIAL_LIMIT + i + 1}
                                      today={briefing.today}
                                      onToggleDone={toggleTaskDone}
                                    />
                                  ))}
                                </ol>
                              </details>
                            )}
                          </>
                        )}
                        <CollapsibleDoneList
                          resetKey={selectedCycleId}
                          items={doneTasks}
                          ariaLabel="Done briefing tasks"
                          renderItem={(t, idx) => (
                            <BriefingTaskRow
                              key={t.id}
                              item={{ task: t, assignee: "Completed" }}
                              index={idx}
                              today={briefing.today}
                              done
                              onToggleDone={toggleTaskDone}
                            />
                          )}
                        />
                      </div>
                    </div>
                  )}
                </>
              )}
            </div>
          </section>
        </div>
      </div>
    </>
  );
}
