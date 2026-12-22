import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { plural, summaryLine } from "../briefing";
import { isInboxCycle } from "../cycles";
import { type StepId, stepForError } from "../first-run";
import { errorMessage, useCycles, useMeetings, useRecordingState } from "../hooks";
import type { Briefing, CycleListItem } from "../ipc/types";
import { MODE_NAMES } from "../report-gate";
import { MeetingRowCard, useMeetingCycles } from "./ProjectDetail";
import { ProjectWizard } from "./ProjectWizard";
import { ReadinessBanner } from "./ReadinessBanner";

/** Moves `fromId` to the position of `toId`, returning a new array (or null if unchanged). */
export function reorderProjectIds(ids: string[], fromId: string, toId: string): string[] | null {
  if (fromId === toId) return null;
  const fromIdx = ids.indexOf(fromId);
  const toIdx = ids.indexOf(toId);
  if (fromIdx === -1 || toIdx === -1) return null;
  const next = [...ids];
  const [moved] = next.splice(fromIdx, 1);
  next.splice(toIdx, 0, moved);
  return next;
}

/** Shifts `id` by `delta` (-1 up/earlier, +1 down/later), returning a new array (or null if out of bounds). */
export function moveProjectId(ids: string[], id: string, delta: -1 | 1): string[] | null {
  const idx = ids.indexOf(id);
  if (idx === -1) return null;
  const target = idx + delta;
  if (target < 0 || target >= ids.length) return null;
  const next = [...ids];
  [next[idx], next[target]] = [next[target], next[idx]];
  return next;
}

const DRAG_THRESHOLD_PX = 5;
const AUTO_SCROLL_EDGE_PX = 64;
const AUTO_SCROLL_STEP_PX = 14;
const BODY_DRAGGING_CLASS = "projects-dragging-active";

/** Finds the nearest vertically scrollable ancestor once at drag start. */
function findScrollContainer(listEl: HTMLElement | null): HTMLElement | null {
  let scroller: HTMLElement | null = listEl?.parentElement ?? null;
  while (scroller && scroller !== document.body && scroller !== document.documentElement) {
    const overflowY = window.getComputedStyle(scroller).overflowY;
    if (
      (overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") &&
      scroller.scrollHeight > scroller.clientHeight
    ) {
      return scroller;
    }
    scroller = scroller.parentElement;
  }
  return null;
}

/** Returns the vertical scroll delta when `clientY` sits inside the edge zone, or 0. */
function edgeScrollDelta(scroller: HTMLElement | null, clientY: number): number {
  if (scroller) {
    const rect = scroller.getBoundingClientRect();
    if (clientY < rect.top + AUTO_SCROLL_EDGE_PX) return -AUTO_SCROLL_STEP_PX;
    if (clientY > rect.bottom - AUTO_SCROLL_EDGE_PX) return AUTO_SCROLL_STEP_PX;
    return 0;
  }
  if (clientY < AUTO_SCROLL_EDGE_PX) return -AUTO_SCROLL_STEP_PX;
  if (clientY > window.innerHeight - AUTO_SCROLL_EDGE_PX) return AUTO_SCROLL_STEP_PX;
  return 0;
}

/** Finds a drag handle button by its `data-drag-handle` value without CSS selector escaping hazards. */
function findDragHandle(listEl: HTMLElement | null, id: string): HTMLButtonElement | null {
  if (!listEl) return null;
  for (const btn of listEl.querySelectorAll<HTMLButtonElement>("button[data-drag-handle]")) {
    if (btn.dataset.dragHandle === id) return btn;
  }
  return null;
}

/**
 * Finds the movable project card under or nearest to the pointer.
 * Uses `document.elementFromPoint` and card rects so pointer capture does not confuse hit-testing.
 * Returns `null` when pointing directly at an immovable card (e.g. the default project).
 */
function findDropTargetId(
  listEl: HTMLElement | null,
  clientX: number,
  clientY: number,
): string | null {
  if (!listEl) return null;

  if (typeof document.elementFromPoint === "function") {
    const hit = document.elementFromPoint(clientX, clientY);
    const li = hit?.closest<HTMLLIElement>("li[data-project-id]");
    if (li && listEl.contains(li)) {
      return li.getAttribute("data-movable") === "true" ? li.getAttribute("data-project-id") : null;
    }
  }

  const allItems = Array.from(listEl.querySelectorAll<HTMLLIElement>("li[data-project-id]"));
  if (allItems.length === 0) return null;

  let hasLayout = false;
  let closestId: string | null = null;
  let closestDist = Infinity;

  for (const item of allItems) {
    const rect = item.getBoundingClientRect();
    if (rect.width > 0 || rect.height > 0) {
      hasLayout = true;
      const movable = item.getAttribute("data-movable") === "true";
      if (
        clientX >= rect.left &&
        clientX <= rect.right &&
        clientY >= rect.top &&
        clientY <= rect.bottom
      ) {
        return movable ? item.getAttribute("data-project-id") : null;
      }
      if (movable) {
        const cx = rect.left + rect.width / 2;
        const cy = rect.top + rect.height / 2;
        const dist = Math.hypot(clientX - cx, clientY - cy);
        if (dist < closestDist) {
          closestDist = dist;
          closestId = item.getAttribute("data-project-id");
        }
      }
    }
  }

  if (hasLayout) {
    const listRect = listEl.getBoundingClientRect();
    const margin = 48;
    if (
      clientX >= listRect.left - margin &&
      clientX <= listRect.right + margin &&
      clientY >= listRect.top - margin &&
      clientY <= listRect.bottom + margin
    ) {
      return closestId;
    }
    return null;
  }

  return null;
}

interface DragSession {
  sourceId: string;
  pointerId: number;
  handleEl: HTMLButtonElement;
  startX: number;
  startY: number;
  clientX: number;
  clientY: number;
  activated: boolean;
  overId: string | null;
  scroller: HTMLElement | null;
  rafId: number | null;
  cancel: () => void;
}

/** One line under the Default (no context) card: what makes it different from a regular project. */
export const INBOX_HINT =
  "For one-off meetings. Notes do not link to each other, stay on this computer, remember nothing between meetings and show only your tasks.";

export interface ProjectsViewProps {
  onOpenProject: (cycleId: string) => void;
  onOpenMeeting: (meetingId: string) => void;
  onOpenSetup?: (step?: StepId, reason?: string | null) => void;
}

/**
 * Unified Projects home view: shows a grid of project cards with live task/topic summaries and
 * quick creation wizard, plus an unassigned meetings section when standalone recordings exist.
 */
export function ProjectsView({ onOpenProject, onOpenMeeting, onOpenSetup }: ProjectsViewProps) {
  const backend = useBackend();
  const { cycles, reload: reloadCycles } = useCycles();
  const { meetings, reload: reloadMeetings } = useMeetings();
  const recording = useRecordingState();

  const [briefings, setBriefings] = useState<Record<string, Briefing>>({});
  const [outboxTick, setOutboxTick] = useState(0);
  const initialRefreshedRef = useRef<Set<string>>(new Set());
  const prevOutboxTickRef = useRef(0);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [optimisticOrder, setOptimisticOrder] = useState<string[] | null>(null);
  const [draggedId, setDraggedId] = useState<string | null>(null);
  const [dragOverId, setDragOverId] = useState<string | null>(null);
  const [reorderAnnouncement, setReorderAnnouncement] = useState("");
  const listRef = useRef<HTMLUListElement | null>(null);
  const dragSessionRef = useRef<DragSession | null>(null);
  const pendingFocusIdRef = useRef<string | null>(null);

  const orderedCycles = useMemo<CycleListItem[] | null>(() => {
    if (cycles === null) return null;
    // The Inbox always comes first, whatever order was saved or is being dragged.
    const inboxFirst = (list: CycleListItem[]) =>
      [...list].sort((a, b) => Number(isInboxCycle(b.id)) - Number(isInboxCycle(a.id)));
    if (!optimisticOrder || optimisticOrder.length === 0) return inboxFirst(cycles);
    const rank = new Map<string, number>();
    optimisticOrder.forEach((id, idx) => {
      if (!rank.has(id)) rank.set(id, idx);
    });
    return inboxFirst(
      [...cycles].sort((a, b) => {
        const ra = rank.get(a.id);
        const rb = rank.get(b.id);
        if (ra !== undefined && rb !== undefined) return ra - rb;
        if (ra !== undefined) return -1;
        if (rb !== undefined) return 1;
        return 0;
      }),
    );
  }, [cycles, optimisticOrder]);

  const applyOrder = useCallback(
    (nextIds: string[] | null) => {
      if (!nextIds) return;
      setError(null);
      setOptimisticOrder(nextIds);
      void backend
        .setProjectOrder(nextIds)
        .then(() => {
          setOptimisticOrder(null);
        })
        .catch((e) => {
          setOptimisticOrder(null);
          setError(errorMessage(e));
        });
    },
    [backend],
  );

  const orderedIds = useMemo(() => orderedCycles?.map((item) => item.id) ?? [], [orderedCycles]);
  const indexById = useMemo(() => new Map(orderedIds.map((id, idx) => [id, idx])), [orderedIds]);
  const movableCount = useMemo(
    () => (orderedCycles ? orderedCycles.filter((item) => !isInboxCycle(item.id)).length : 0),
    [orderedCycles],
  );
  const firstMovable = orderedCycles && isInboxCycle(orderedCycles[0]?.id) ? 1 : 0;
  const draggedIndex = draggedId ? (indexById.get(draggedId) ?? -1) : -1;
  const orderedCyclesRef = useRef<CycleListItem[]>(orderedCycles ?? []);
  const orderedIdsRef = useRef<string[]>(orderedIds);
  const applyOrderRef = useRef(applyOrder);

  useEffect(() => {
    orderedCyclesRef.current = orderedCycles ?? [];
    orderedIdsRef.current = orderedIds;
    applyOrderRef.current = applyOrder;
  }, [orderedCycles, orderedIds, applyOrder]);

  const announceMove = useCallback((movedId: string, nextIds: string[]) => {
    const moved = orderedCyclesRef.current.find((item) => item.id === movedId);
    const newIndex = nextIds.indexOf(movedId);
    if (!moved || newIndex === -1) return;
    setReorderAnnouncement(`Moved ${moved.name} to position ${newIndex + 1} of ${nextIds.length}.`);
  }, []);

  useEffect(() => {
    const id = pendingFocusIdRef.current;
    if (!id) return;
    pendingFocusIdRef.current = null;
    findDragHandle(listRef.current, id)?.focus();
  }, [orderedIds]);

  useEffect(() => {
    return () => {
      dragSessionRef.current?.cancel();
    };
  }, []);

  const startPointerDrag = useCallback(
    (e: React.PointerEvent<HTMLButtonElement>, sourceId: string) => {
      if (e.button !== 0) return;
      // Ignore secondary pointers / multi-touch while a drag session is already active.
      if (dragSessionRef.current !== null) return;

      const handleEl = e.currentTarget;
      const pointerId = e.pointerId;
      const scroller = findScrollContainer(listRef.current);

      const stopAutoScroll = () => {
        if (session.rafId !== null) {
          window.cancelAnimationFrame(session.rafId);
          session.rafId = null;
        }
      };

      const stepAutoScroll = () => {
        if (dragSessionRef.current !== session || !session.activated) {
          session.rafId = null;
          return;
        }
        const dy = edgeScrollDelta(session.scroller, session.clientY);
        if (dy === 0) {
          session.rafId = null;
          return;
        }
        if (session.scroller) {
          session.scroller.scrollTop += dy;
        } else if (typeof window.scrollBy === "function") {
          window.scrollBy(0, dy);
        }
        const over = findDropTargetId(listRef.current, session.clientX, session.clientY);
        if (over !== session.overId) {
          session.overId = over;
          setDragOverId(over);
        }
        session.rafId = window.requestAnimationFrame(stepAutoScroll);
      };

      const finishDrag = (commit: boolean) => {
        if (dragSessionRef.current !== session) return;
        dragSessionRef.current = null;
        stopAutoScroll();
        window.removeEventListener("pointermove", onPointerMove);
        window.removeEventListener("pointerup", onPointerUp);
        window.removeEventListener("pointercancel", onPointerCancel);
        window.removeEventListener("blur", onWindowBlur);
        window.removeEventListener("keydown", onKeyDown);
        handleEl.removeEventListener("lostpointercapture", onLostPointerCapture);
        if (typeof handleEl.releasePointerCapture === "function") {
          try {
            if (
              typeof handleEl.hasPointerCapture !== "function" ||
              handleEl.hasPointerCapture(pointerId)
            ) {
              handleEl.releasePointerCapture(pointerId);
            }
          } catch {
            // Pointer capture may not be active for synthetic events.
          }
        }
        document.body.classList.remove(BODY_DRAGGING_CLASS);
        setDraggedId(null);
        setDragOverId(null);

        if (
          commit &&
          session.activated &&
          session.overId &&
          session.overId !== session.sourceId &&
          !isInboxCycle(session.overId)
        ) {
          const next = reorderProjectIds(orderedIdsRef.current, session.sourceId, session.overId);
          if (next) {
            applyOrderRef.current(next);
            announceMove(session.sourceId, next);
          }
        }
      };

      const onPointerMove = (ev: PointerEvent) => {
        if (dragSessionRef.current !== session || ev.pointerId !== session.pointerId) return;
        session.clientX = ev.clientX;
        session.clientY = ev.clientY;
        if (!session.activated) {
          if (
            Math.hypot(ev.clientX - session.startX, ev.clientY - session.startY) < DRAG_THRESHOLD_PX
          ) {
            return;
          }
          session.activated = true;
          document.body.classList.add(BODY_DRAGGING_CLASS);
          setDraggedId(session.sourceId);
        }
        const over = findDropTargetId(listRef.current, ev.clientX, ev.clientY);
        session.overId = over;
        setDragOverId(over);

        if (edgeScrollDelta(session.scroller, ev.clientY) !== 0) {
          if (session.rafId === null) {
            session.rafId = window.requestAnimationFrame(stepAutoScroll);
          }
        } else {
          stopAutoScroll();
        }
      };

      const onPointerUp = (ev: PointerEvent) => {
        if (ev.pointerId !== session.pointerId) return;
        finishDrag(true);
      };

      const onPointerCancel = (ev: PointerEvent) => {
        if (ev.pointerId !== session.pointerId) return;
        finishDrag(false);
      };

      const onLostPointerCapture = (ev: Event) => {
        const pe = ev as PointerEvent;
        if (typeof pe.pointerId === "number" && pe.pointerId !== session.pointerId) return;
        finishDrag(false);
      };

      const onWindowBlur = () => {
        finishDrag(false);
      };

      const onKeyDown = (ev: KeyboardEvent) => {
        if (ev.key === "Escape") {
          ev.preventDefault();
          finishDrag(false);
        }
      };

      const session: DragSession = {
        sourceId,
        pointerId,
        handleEl,
        startX: e.clientX,
        startY: e.clientY,
        clientX: e.clientX,
        clientY: e.clientY,
        activated: false,
        overId: null,
        scroller,
        rafId: null,
        cancel: () => finishDrag(false),
      };

      dragSessionRef.current = session;
      window.addEventListener("pointermove", onPointerMove);
      window.addEventListener("pointerup", onPointerUp);
      window.addEventListener("pointercancel", onPointerCancel);
      window.addEventListener("blur", onWindowBlur);
      window.addEventListener("keydown", onKeyDown);
      handleEl.addEventListener("lostpointercapture", onLostPointerCapture);

      if (typeof handleEl.setPointerCapture === "function") {
        try {
          handleEl.setPointerCapture(pointerId);
        } catch {
          // Synthetic events in tests may not have an active pointer id.
        }
      }
    },
    [announceMove],
  );

  const { cycleMap, resolved } = useMeetingCycles(meetings);

  useEffect(() => {
    let cancelled = false;
    let off: (() => void) | undefined;
    void backend
      .onOutboxChanged(() => {
        if (!cancelled) setOutboxTick((n) => n + 1);
      })
      .then((u) => {
        if (cancelled) u();
        else off = u;
      });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend]);

  useEffect(() => {
    if (!cycles || cycles.length === 0) return;
    let cancelled = false;
    // Initial refreshes started by this run but not finished yet.
    const initialRefreshed = initialRefreshedRef.current;
    const pendingInitial: string[] = [];
    const outboxChanged = outboxTick !== prevOutboxTickRef.current;
    void Promise.all(
      cycles.map(async (c): Promise<[string, Briefing] | null> => {
        try {
          const b = await backend.getBriefing(c.id, false);
          return [c.id, b];
        } catch {
          return null;
        }
      }),
    ).then((entries) => {
      if (cancelled) return;
      const next: Record<string, Briefing> = {};
      const toRefresh: string[] = [];
      for (const entry of entries) {
        if (!entry) continue;
        const [id, b] = entry;
        next[id] = b;
        if (!b.hasRemote) continue;
        const needsInitial =
          !initialRefreshedRef.current.has(id) && (b.stateAsOf === null || b.offline);
        const needsOutboxRefresh = outboxChanged && !b.offline;
        if (needsInitial || needsOutboxRefresh) {
          if (needsInitial) {
            initialRefreshedRef.current.add(id);
            pendingInitial.push(id);
          }
          toRefresh.push(id);
        }
      }
      setBriefings(next);
      if (toRefresh.length > 0) {
        void Promise.all(
          toRefresh.map(async (id): Promise<[string, Briefing] | null> => {
            try {
              const fresh = await backend.getBriefing(id, true);
              return [id, fresh];
            } catch {
              return null;
            }
          }),
        ).then((refreshed) => {
          if (cancelled) return;
          pendingInitial.length = 0;
          prevOutboxTickRef.current = outboxTick;
          setBriefings((prev) => {
            const merged = { ...prev };
            for (const item of refreshed) {
              if (item) merged[item[0]] = item[1];
            }
            return merged;
          });
        });
      } else {
        prevOutboxTickRef.current = outboxTick;
      }
    });
    return () => {
      cancelled = true;
      // A newer run replaces this one: let it redo the refreshes that did not finish.
      for (const id of pendingInitial) initialRefreshed.delete(id);
    };
  }, [backend, cycles, outboxTick]);

  const standaloneMeetings = useMemo(
    () => (resolved ? meetings.filter((m) => cycleMap[m.id] === null) : []),
    [meetings, cycleMap, resolved],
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

  return (
    <>
      <div className="page-head">
        <h2>
          <span className="glitch" data-text="Projects">
            Projects
          </span>
        </h2>
        <span className="head-actions">
          <span className="chip">{plural(cycles?.length ?? 0, "project", "projects")}</span>
          <button type="button" className="btn btn-record" onClick={() => setWizardOpen(true)}>
            New Project
          </button>
        </span>
      </div>

      {onOpenSetup && <ReadinessBanner onOpenSetup={(step) => onOpenSetup(step)} />}

      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}

      <div className="sr-only" role="status" aria-live="polite" aria-atomic="true">
        {reorderAnnouncement}
      </div>

      {orderedCycles === null ? (
        <p className="empty">Loading projects…</p>
      ) : orderedCycles.length === 0 ? (
        <p className="empty">
          No projects yet. Click &ldquo;New Project&rdquo; to set up your first meeting workspace.
        </p>
      ) : (
        <>
          {movableCount > 1 && (
            <p className="projects-reorder-hint">
              Drag <span aria-hidden="true">⋮⋮</span> or focus a handle and press{" "}
              <kbd>Alt+Arrows</kbd> to reorder projects.
            </p>
          )}
          <ul
            ref={listRef}
            className={draggedId ? "cards cards-dragging" : "cards"}
            aria-label="Projects"
          >
            {orderedCycles.map((c, index) => {
              const b = briefings[c.id];
              const summaryText = b
                ? summaryLine(b)
                : c.defaultMode
                  ? `Default layout: ${MODE_NAMES[c.defaultMode]}`
                  : "Project configuration needs attention";
              const updatedText = c.stateAsOf ? `Updated ${c.stateAsOf}` : "Local project";
              const isInbox = isInboxCycle(c.id);
              // The default project stays first and cannot be moved; the others move among themselves.
              const canReorder = movableCount > 1 && !isInbox;
              const isDropTarget = dragOverId === c.id && draggedId !== null && draggedId !== c.id;
              const dropSide: "before" | "after" | null =
                isDropTarget && draggedIndex !== -1
                  ? draggedIndex > index
                    ? "before"
                    : "after"
                  : null;
              const dropDirection =
                dropSide === "before"
                  ? "project-card-dragover-before"
                  : dropSide === "after"
                    ? "project-card-dragover-after"
                    : "";
              const itemClass = [
                canReorder ? "project-card-item" : "",
                draggedId === c.id ? "project-card-dragging" : "",
                dropDirection,
              ]
                .filter(Boolean)
                .join(" ");
              return (
                <li
                  key={c.id}
                  className={itemClass || undefined}
                  data-project-id={c.id}
                  data-movable={canReorder ? "true" : "false"}
                >
                  {dropSide && (
                    <span
                      className={`project-drop-indicator project-drop-indicator-${dropSide}`}
                      data-drop-side={dropSide}
                      aria-hidden="true"
                    />
                  )}
                  <article className="panel" aria-label={`Project ${c.name}`}>
                    <div className="panel-body">
                      <div className="project-card-head">
                        {canReorder && (
                          <button
                            type="button"
                            className="project-drag-handle"
                            data-drag-handle={c.id}
                            aria-label={`Reorder ${c.name}`}
                            aria-keyshortcuts="Alt+ArrowUp Alt+ArrowDown Alt+ArrowLeft Alt+ArrowRight"
                            title="Drag to reorder, or press Alt+Arrow keys"
                            onPointerDown={(e) => startPointerDrag(e, c.id)}
                            onKeyDown={(e) => {
                              if (!e.altKey) return;
                              let delta: -1 | 1 | null = null;
                              if (e.key === "ArrowUp" || e.key === "ArrowLeft") delta = -1;
                              else if (e.key === "ArrowDown" || e.key === "ArrowRight") delta = 1;
                              if (delta === null) return;
                              e.preventDefault();
                              if (delta === -1 && index <= firstMovable) return;
                              if (delta === 1 && index >= orderedCycles.length - 1) return;
                              const next = moveProjectId(orderedIds, c.id, delta);
                              if (!next) return;
                              pendingFocusIdRef.current = c.id;
                              applyOrder(next);
                              announceMove(c.id, next);
                            }}
                          >
                            ⋮⋮
                          </button>
                        )}
                        <h3 className="card-title" title={`Project ID: ${c.id}`}>
                          {c.name}
                        </h3>
                        {isInbox && <span className="badge">Default</span>}
                        {c.offline && <span className="badge badge-job-failed">Offline</span>}
                        {!c.valid && <span className="badge badge-job-failed">Needs fixing</span>}
                      </div>
                      <p className="card-when">
                        {plural(c.participantsCount, "participant", "participants")} · {updatedText}
                      </p>
                      {isInbox && (
                        <p className="card-when" data-testid="inbox-hint">
                          {INBOX_HINT}
                        </p>
                      )}
                      <p className="summary-text">{summaryText}</p>
                      {!c.valid && c.issues[0] && (
                        <p className="error">
                          {c.issues[0].path}: {c.issues[0].message}
                        </p>
                      )}
                      <div className="card-actions">
                        <button
                          type="button"
                          className="btn btn-small btn-record"
                          onClick={() => onOpenProject(c.id)}
                        >
                          Open project
                        </button>
                      </div>
                    </div>
                  </article>
                </li>
              );
            })}
          </ul>
        </>
      )}

      {standaloneMeetings.length > 0 && (
        <section aria-label="Unassigned / standalone meetings" style={{ marginTop: "var(--gap)" }}>
          <div className="page-head">
            <h3 className="sub-head">Unassigned / standalone meetings</h3>
            <span className="chip">
              {plural(standaloneMeetings.length, "recording", "recordings")}
            </span>
          </div>
          <ul className="cycle-rows cycle-rows-wide" aria-label="Standalone meetings">
            {standaloneMeetings.map((m) => (
              <MeetingRowCard
                key={m.id}
                meeting={m}
                recordingMeetingId={recording.meetingId}
                onOpen={onOpenMeeting}
                onProcess={processMeeting}
                onRecover={(id) => actOnMeeting(backend.recoverMeeting(id))}
                onDelete={(id) => actOnMeeting(backend.deleteMeeting(id))}
              />
            ))}
          </ul>
        </section>
      )}

      {wizardOpen && (
        <ProjectWizard
          onClose={() => setWizardOpen(false)}
          onCreated={(cycleId) => {
            setWizardOpen(false);
            reloadCycles();
            onOpenProject(cycleId);
          }}
        />
      )}
    </>
  );
}
