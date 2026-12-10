import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useBackend } from "../backend-context";
import { dueLabel, sourceLabel } from "../briefing";
import { isSafeHttpUrl } from "../components/BriefingPanels";
import { ReportModeHelpPopover } from "../components/ReportModeHelpPopover";
import {
  type DraftColumn,
  ITEM_TYPES,
  ITEM_TYPE_LABELS,
  MODE_LABELS,
  SECTION_ITEM_LIMIT,
  SHOW_ALL_PERSON_ALL,
  SHOW_ALL_PERSON_EVERYONE,
  SHOW_ALL_PERSON_UNASSIGNED,
  type ShowAllSort,
  type ShowAllStatusFilter,
  addSection,
  briefingTaskKeyForItem,
  buildColumns,
  buildDraftExportXlsx,
  certaintyMark,
  collectPersonOptions,
  collectProjectPersonOptions,
  doneItemIdsFromBriefing,
  dropBefore,
  exportFileName,
  filterAndSortProjectTasks,
  filterAndSortSectionItems,
  formatClock,
  formatSourceSpeaker,
  isIsoDate,
  isUnverified,
  itemIdForMeetingTask,
  matchPercent,
  moveSection,
  moveTargets,
  orphanedItems,
  paginateItems,
  removeSection,
  renameSection,
  reorderTarget,
  sectionsError,
  usesSections,
} from "../draft";
import { errorMessage, useCycleFacts, useOutbox } from "../hooks";
import { isIpcError } from "../ipc/tauri";
import type {
  Briefing,
  BriefingTask,
  DraftItem,
  DraftSection,
  DraftView,
  ItemType,
  ParticipantView,
  RenderVariant,
  ReportDefaults,
  ReportMode,
} from "../ipc/types";
import {
  lookupProjectName,
  neutralSummaryFileName,
  noteFileName,
  useSaveNeutralSummary,
  useSaveNote,
} from "../note-export";
import { OP_STATE_LABELS, lockedByOps, opsOf, publicRepoBlock } from "../publish";
import { MODE_HELP, MODE_NAMES, REPORT_MODES } from "../report-gate";
import { ExternalLink } from "./ExternalLink";
import { MarkdownView } from "./MarkdownView";
import { Modal } from "./Modal";
import { BuildDraftDialog } from "./ProcessDialogs";
import { CorrectionsPanel } from "./CorrectionsPanel";
import { PublicRepoDialog, PublishPanel } from "./PublishPanel";
import { StatusProposals } from "./StatusProposals";

function splitPersonNames(raw: string): string[] {
  const chunks: string[] = [];
  for (const segment of raw.split(/[,&;]/)) {
    const words = segment.trim().split(/\s+/).filter(Boolean);
    let current: string[] = [];
    for (const word of words) {
      // "i" is matched case-sensitively so a capital "I" (a middle initial) is not a separator.
      const lower = word.toLowerCase();
      if (word === "i" || lower === "oraz" || lower === "and") {
        if (current.length > 0) {
          chunks.push(current.join(" "));
          current = [];
        }
      } else {
        current.push(word);
      }
    }
    if (current.length > 0) {
      chunks.push(current.join(" "));
    }
  }
  const out: string[] = [];
  const seen = new Set<string>();
  for (const chunk of chunks) {
    const cleaned = chunk.replace(/^[\s.,;:!?"'()[\]]+|[\s.,;:!?"'()[\]]+$/g, "").trim();
    if (!cleaned) continue;
    const key = cleaned.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(cleaned);
    }
  }
  return out;
}

/** The patch that sets exactly these people as the assignees of a task. */
function assigneePatch(ids: string[]): { assignee: string | null } | { assignees: string[] } {
  return ids.length > 1 ? { assignees: ids } : { assignee: ids[0] ?? null };
}

type Pane = "items" | "report";
type ReportKind = "classic" | "neutral";

/**
 * The editor of the draft report of a meeting: the sections with their items, each item with its
 * quote and a jump to the transcript, the report mode, and the rendered report. Every change goes
 * to the backend and the view it answers with replaces what is shown.
 */
export function DraftEditor(props: {
  meetingId: string;
  /** Opens the transcript at a time in the meeting. */
  onOpenTranscript: (atMs: number) => void;
  onOpenQueue: () => void;
}) {
  const { meetingId, onOpenTranscript, onOpenQueue } = props;
  const backend = useBackend();
  const [view, setView] = useState<DraftView | null>(null);
  const [noDraft, setNoDraft] = useState(false);
  const [title, setTitle] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [pane, setPane] = useState<Pane>("items");
  const [reportKind, setReportKind] = useState<ReportKind>("classic");
  const [defaults, setDefaults] = useState<ReportDefaults | null>(null);
  const [sourceOf, setSourceOf] = useState<string | null>(null);
  const [editingSections, setEditingSections] = useState(false);
  const [building, setBuilding] = useState(false);
  const [dragId, setDragId] = useState<string | null>(null);
  const [dragTarget, setDragTarget] = useState<{
    sectionId: string;
    beforeItemId: string | undefined;
    overItemId: string | null;
    placement: "before" | "after" | null;
  } | null>(null);
  const [dragPos, setDragPos] = useState<{ x: number; y: number } | null>(null);
  const [expandedColumnKey, setExpandedColumnKey] = useState<string | null>(null);
  const [showAllQuery, setShowAllQuery] = useState("");
  const [showAllSort, setShowAllSort] = useState<ShowAllSort>("default");
  const [showAllPage, setShowAllPage] = useState(1);
  const [showAllTags, setShowAllTags] = useState<ItemType[]>([]);
  const [showAllPerson, setShowAllPerson] = useState<string>(SHOW_ALL_PERSON_ALL);
  const [showAllStatus, setShowAllStatus] = useState<ShowAllStatusFilter>("all");
  const [showAllScope, setShowAllScope] = useState<"meeting" | "project">("meeting");
  const [showAllBriefing, setShowAllBriefing] = useState<Briefing | null>(null);
  const [showAllBriefingLoading, setShowAllBriefingLoading] = useState(false);
  const [showAllBriefingError, setShowAllBriefingError] = useState<string | null>(null);
  // Task keys whose done/open change is in flight (buttons are disabled; clicks are ignored).
  const [pendingTaskKeys, setPendingTaskKeys] = useState<ReadonlySet<string>>(() => new Set());
  const inFlightTaskKeysRef = useRef<Set<string>>(new Set());
  // Newest local done/open state per project task key, until the briefing agrees with it.
  const [projectDoneOverrides, setProjectDoneOverrides] = useState<Record<string, boolean>>({});
  // Monotonic id of the newest briefing request; older answers are dropped.
  const briefingRequestRef = useRef(0);
  const [doneItemIds, setDoneItemIds] = useState<Set<string>>(() => new Set());
  const [exportOpen, setExportOpen] = useState(false);
  const [exportKeys, setExportKeys] = useState<string[]>([]);
  const [exportApplyFilters, setExportApplyFilters] = useState(true);
  const [exporting, setExporting] = useState(false);
  const [exportSavedPath, setExportSavedPath] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const latestColumnsRef = useRef<DraftColumn[]>([]);
  const latestDraftRef = useRef<DraftView["draft"] | null>(null);

  useEffect(() => () => dragCleanupRef.current?.(), []);

  const load = useCallback(() => {
    backend
      .getDraft(meetingId)
      .then((v) => {
        setNoDraft(false);
        setView(v);
      })
      .catch((e) => {
        if (isIpcError(e) && e.code === "no_draft") setNoDraft(true);
        else setError(errorMessage(e));
      });
  }, [backend, meetingId]);

  const [voiceMapState, setVoiceMapState] = useState<{
    meetingId: string;
    map: Record<string, string>;
  }>({ meetingId, map: {} });
  const voicesSeq = useRef(0);
  const loadVoices = useCallback(() => {
    voicesSeq.current += 1;
    const seq = voicesSeq.current;
    backend
      .getMeetingVoices(meetingId)
      .then((voicesData) => {
        if (seq !== voicesSeq.current) return;
        const byId = new Map(voicesData.voices.map((v) => [v.voiceId, v]));
        const map: Record<string, string> = {};
        for (const v of voicesData.voices) {
          let target = v;
          for (let hops = 0; hops < voicesData.voices.length && target.mergedInto; hops += 1) {
            const next = byId.get(target.mergedInto);
            if (!next) break;
            target = next;
          }
          const resolved = target.assignedParticipantName?.trim() || target.label.trim();
          if (resolved) map[v.voiceId] = resolved;
        }
        setVoiceMapState({ meetingId, map });
      })
      .catch(() => undefined);
  }, [backend, meetingId]);

  useEffect(() => {
    load();
    loadVoices();
    void backend
      .getMeeting(meetingId)
      .then((m) => setTitle(m.summary.title))
      .catch(() => undefined);
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend
      .onDraftChanged((id) => {
        if (id === meetingId) {
          load();
          loadVoices();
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
  }, [backend, meetingId, load, loadVoices]);

  // Publishing locks the draft and cancelling the operations unlocks it: neither changes the
  // draft itself, so the view is loaded again when the outbox says the lock changed.
  const outbox = useOutbox();
  const lockedByOutbox = outbox === null ? null : lockedByOps(opsOf(outbox, meetingId));
  const seenLock = useRef<boolean | null>(null);
  useEffect(() => {
    if (lockedByOutbox === null) return;
    if (seenLock.current !== null && seenLock.current !== lockedByOutbox) load();
    seenLock.current = lockedByOutbox;
  }, [lockedByOutbox, load]);

  const cycleId = view?.draft.cycle;
  const { tasks, topics } = useCycleFacts(cycleId);
  useEffect(() => {
    if (!cycleId) return;
    let cancelled = false;
    backend
      .reportDefaults(cycleId)
      .then((d) => !cancelled && setDefaults(d))
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [backend, cycleId]);

  const speakerMap = useMemo(() => {
    const map: Record<string, string> =
      voiceMapState.meetingId === meetingId ? { ...voiceMapState.map } : {};
    for (const p of view?.participants ?? []) {
      if (p.id && p.name.trim()) map[p.id] = p.name.trim();
    }
    return map;
  }, [voiceMapState, meetingId, view?.participants]);

  // A click outside the open source popover closes it.
  useEffect(() => {
    if (sourceOf === null) return;
    const onDown = (e: MouseEvent) => {
      if (!(e.target instanceof Element) || !e.target.closest("[data-source-root]"))
        setSourceOf(null);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [sourceOf]);

  /** Runs a change that answers with the new view. */
  const apply = useCallback((change: Promise<DraftView>): Promise<boolean> => {
    setError(null);
    return change
      .then((v) => {
        setView(v);
        return true;
      })
      .catch((e) => {
        setError(errorMessage(e));
        return false;
      });
  }, []);

  const columns = useMemo(() => (view ? buildColumns(view.draft) : []), [view]);
  useEffect(() => {
    latestColumnsRef.current = columns;
    latestDraftRef.current = view?.draft ?? null;
  }, [columns, view]);
  const expandedColumn = useMemo(
    () => columns.find((c) => c.key === expandedColumnKey) ?? null,
    [columns, expandedColumnKey],
  );
  // Load project briefing (done-task state + all project tasks) while the Show all modal is open.
  const draftDate = view?.draft.date ?? "";
  /**
   * Reloads the project briefing. Only the newest request may store its answer. `syncDone`
   * also rebuilds the done set of this meeting's items from the answer.
   */
  const refreshShowAllBriefing = useCallback(
    async (syncDone: boolean): Promise<boolean> => {
      if (!cycleId) return false;
      const requestId = ++briefingRequestRef.current;
      setShowAllBriefingLoading(true);
      try {
        const b = await backend.getBriefing(cycleId, false);
        if (requestId !== briefingRequestRef.current) return false;
        setShowAllBriefing(b);
        setShowAllBriefingError(null);
        if (syncDone) setDoneItemIds(doneItemIdsFromBriefing(b, meetingId, draftDate));
        // An override the briefing now agrees with is no longer needed.
        setProjectDoneOverrides((prev) => {
          const doneNow = new Set(b.done.map((t) => t.id));
          const kept: Record<string, boolean> = {};
          for (const [key, value] of Object.entries(prev)) {
            if (doneNow.has(key) !== value) kept[key] = value;
          }
          return Object.keys(kept).length === Object.keys(prev).length ? prev : kept;
        });
        return true;
      } catch (e) {
        if (requestId === briefingRequestRef.current) setShowAllBriefingError(errorMessage(e));
        return false;
      } finally {
        if (requestId === briefingRequestRef.current) setShowAllBriefingLoading(false);
      }
    },
    [backend, cycleId, meetingId, draftDate],
  );

  useEffect(() => {
    if (!expandedColumnKey || !cycleId) return;
    // Deferred so that the loading flag is not set synchronously inside the effect.
    const timer = setTimeout(() => void refreshShowAllBriefing(true), 0);
    return () => {
      clearTimeout(timer);
      // A answer that arrives after the dialog closed is dropped.
      briefingRequestRef.current += 1;
    };
  }, [expandedColumnKey, cycleId, refreshShowAllBriefing]);

  const setTaskPending = useCallback((key: string, pending: boolean) => {
    if (pending) inFlightTaskKeysRef.current.add(key);
    else inFlightTaskKeysRef.current.delete(key);
    setPendingTaskKeys(new Set(inFlightTaskKeysRef.current));
  }, []);

  const toggleTaskDone = useCallback(
    async (itemId: string, nextDone: boolean) => {
      const pendingKey = `item:${itemId}`;
      if (inFlightTaskKeysRef.current.has(pendingKey)) return;
      setTaskPending(pendingKey, true);
      setDoneItemIds((prev) => {
        const next = new Set(prev);
        if (nextDone) next.add(itemId);
        else next.delete(itemId);
        return next;
      });
      try {
        if (!cycleId) return;
        // A draft key reaches no GitHub issue, so the briefing must be known to pick the key
        // of the issue or published task: read it first when the dialog has not loaded it yet.
        let known = showAllBriefing;
        if (!known) {
          try {
            known = await backend.getBriefing(cycleId, false);
          } catch {
            known = null;
          }
        }
        const taskKey = briefingTaskKeyForItem(known, meetingId, itemId, draftDate);
        try {
          await backend.setTaskDone(cycleId, taskKey, nextDone);
        } catch (e) {
          setError(errorMessage(e));
          // The change may be saved locally even though the GitHub sync failed: show what the
          // store holds, and only when it cannot be read take the optimistic change back.
          const reloaded = await refreshShowAllBriefing(true);
          if (!reloaded) {
            setDoneItemIds((prev) => {
              const reverted = new Set(prev);
              if (nextDone) reverted.delete(itemId);
              else reverted.add(itemId);
              return reverted;
            });
          }
          return;
        }
        // Keep the optimistic state if the refresh fails.
        await refreshShowAllBriefing(false);
      } finally {
        setTaskPending(pendingKey, false);
      }
    },
    [
      backend,
      cycleId,
      meetingId,
      draftDate,
      showAllBriefing,
      refreshShowAllBriefing,
      setTaskPending,
    ],
  );

  const toggleProjectTaskDone = useCallback(
    async (task: BriefingTask, nextDone: boolean) => {
      if (!cycleId) return;
      const pendingKey = `task:${task.id}`;
      if (inFlightTaskKeysRef.current.has(pendingKey)) return;
      setTaskPending(pendingKey, true);
      setError(null);
      const itemId = itemIdForMeetingTask(task, meetingId, draftDate);
      try {
        await backend.setTaskDone(cycleId, task.id, nextDone);
        // The change is saved. A reopened issue stays closed in the briefing until its
        // synchronisation ran, so the click is remembered until the briefing agrees.
        setProjectDoneOverrides((prev) => ({ ...prev, [task.id]: nextDone }));
        if (itemId) {
          setDoneItemIds((prev) => {
            const next = new Set(prev);
            if (nextDone) next.add(itemId);
            else next.delete(itemId);
            return next;
          });
        }
      } catch (e) {
        setError(errorMessage(e));
      } finally {
        await refreshShowAllBriefing(false);
        setTaskPending(pendingKey, false);
      }
    },
    [backend, cycleId, meetingId, draftDate, refreshShowAllBriefing, setTaskPending],
  );

  const isTasksShowAll = Boolean(
    cycleId &&
    expandedColumn &&
    (expandedColumn.type === "task" ||
      expandedColumn.items.some((i) => i.type === "task") ||
      expandedColumn.title.toLowerCase().includes("task")),
  );
  const projectScopeActive = isTasksShowAll && showAllScope === "project";

  // Filters, search, and sort run over all items of the section; only then is the result paged.
  const showAllPeople = view?.participants;
  const showAllMeetingPersonOptions = useMemo(
    () => collectPersonOptions(expandedColumn?.items ?? [], showAllPeople ?? []),
    [expandedColumn, showAllPeople],
  );
  const showAllProjectPersonOptions = useMemo(
    () => collectProjectPersonOptions(showAllBriefing),
    [showAllBriefing],
  );
  const showAllPersonOptions = projectScopeActive
    ? showAllProjectPersonOptions
    : showAllMeetingPersonOptions;
  const showAllSlice = useMemo(() => {
    if (!expandedColumn || !view) return null;
    const matched = filterAndSortSectionItems(expandedColumn.items, {
      query: showAllQuery,
      sortBy: showAllSort,
      draftDate: view.draft.date,
      meetingId: view.draft.meetingId,
      people: showAllPeople ?? [],
      tags: showAllTags,
      person: showAllPerson,
      status: showAllStatus,
      doneItemIds,
    });
    return paginateItems(matched, showAllPage);
  }, [
    expandedColumn,
    view,
    showAllQuery,
    showAllSort,
    showAllPage,
    showAllPeople,
    showAllTags,
    showAllPerson,
    showAllStatus,
    doneItemIds,
  ]);
  const showAllProjectSlice = useMemo(() => {
    if (!projectScopeActive) return null;
    const matched = filterAndSortProjectTasks(showAllBriefing, {
      query: showAllQuery,
      sortBy: showAllSort,
      person: showAllPerson,
      status: showAllStatus,
      doneOverrides: projectDoneOverrides,
    });
    return paginateItems(matched, showAllPage);
  }, [
    projectScopeActive,
    showAllBriefing,
    projectDoneOverrides,
    showAllQuery,
    showAllSort,
    showAllPerson,
    showAllStatus,
    showAllPage,
  ]);
  const activeShowAllPager = projectScopeActive ? showAllProjectSlice : showAllSlice;
  const hasActiveFilters =
    showAllQuery.trim() !== "" ||
    (!projectScopeActive && showAllTags.length > 0) ||
    showAllPerson !== SHOW_ALL_PERSON_ALL ||
    showAllStatus !== "all";
  const canReorder = !hasActiveFilters && showAllSort === "default";
  const closeShowAll = useCallback(() => {
    setSourceOf(null);
    setExpandedColumnKey(null);
    setShowAllQuery("");
    setShowAllSort("default");
    setShowAllPage(1);
    setShowAllTags([]);
    setShowAllPerson(SHOW_ALL_PERSON_ALL);
    setShowAllStatus("all");
    setShowAllScope("meeting");
    setShowAllBriefing(null);
    setShowAllBriefingError(null);
    setProjectDoneOverrides({});
    setExportOpen(false);
    setExportKeys([]);
    setExportApplyFilters(true);
    setExportSavedPath(null);
    setExportError(null);
  }, []);

  const toggleShowAllTag = useCallback((tag: ItemType) => {
    setShowAllTags((prev) => (prev.includes(tag) ? prev.filter((t) => t !== tag) : [...prev, tag]));
    setShowAllPage(1);
  }, []);

  const runExcelExport = useCallback(async () => {
    if (!view || !expandedColumn) return;
    const selectedColumns = columns.filter((c) => exportKeys.includes(c.key));
    if (selectedColumns.length === 0) {
      setExportError("Select at least one section to export.");
      return;
    }
    setExportError(null);
    setExportSavedPath(null);
    setExporting(true);
    try {
      const bytes = buildDraftExportXlsx({
        columns: selectedColumns,
        meetingTitle: title,
        draftDate: view.draft.date,
        meetingId: view.draft.meetingId,
        people: view.participants,
        doneItemIds,
        filter: exportApplyFilters
          ? {
              query: showAllQuery,
              tags: showAllTags,
              person: showAllPerson,
              status: showAllStatus,
              sortBy: showAllSort,
            }
          : undefined,
      });
      // Read now: the name of another meeting's project must never reach the file name.
      const defaultName = exportFileName(
        await lookupProjectName(backend, view.draft.cycle),
        view.draft.date,
      );
      const dest = await backend.saveFileAs({
        defaultName,
        extension: "xlsx",
        title: "Export items to Excel",
      });
      if (dest === null) return;
      const saved = await backend.saveExportFile(dest, Array.from(bytes));
      setExportSavedPath(saved);
    } catch (e) {
      setExportError(errorMessage(e));
    } finally {
      setExporting(false);
    }
  }, [
    backend,
    columns,
    doneItemIds,
    expandedColumn,
    exportApplyFilters,
    exportKeys,
    showAllPerson,
    showAllQuery,
    showAllSort,
    showAllStatus,
    showAllTags,
    title,
    view,
  ]);

  const hitTestDrop = useCallback((itemId: string, clientX: number, clientY: number) => {
    const curDraft = latestDraftRef.current;
    const curCols = latestColumnsRef.current;
    const moving = curDraft?.items.find((i) => i.id === itemId);
    if (!moving) return null;

    const modal = document.querySelector<HTMLElement>('[role="dialog"].modal-fullscreen');
    const scope: ParentNode = modal ?? document;
    const clipRect =
      modal?.querySelector<HTMLElement>(".modal-content")?.getBoundingClientRect() ?? null;

    const itemEls = scope.querySelectorAll<HTMLElement>("[data-drop-item]");
    for (const el of itemEls) {
      const raw = el.getBoundingClientRect();
      const rect = clipRect
        ? {
            left: Math.max(raw.left, clipRect.left),
            right: Math.min(raw.right, clipRect.right),
            top: Math.max(raw.top, clipRect.top),
            bottom: Math.min(raw.bottom, clipRect.bottom),
            height: raw.height,
            rawTop: raw.top,
          }
        : {
            left: raw.left,
            right: raw.right,
            top: raw.top,
            bottom: raw.bottom,
            height: raw.height,
            rawTop: raw.top,
          };
      if (rect.left >= rect.right || rect.top >= rect.bottom) continue;
      if (
        clientX >= rect.left &&
        clientX <= rect.right &&
        clientY >= rect.top &&
        clientY <= rect.bottom
      ) {
        const overId = el.getAttribute("data-drop-item");
        const sectionId = el.getAttribute("data-drop-section-id");
        if (!overId || !sectionId) continue;
        const col = curCols.find((c) => c.id === sectionId);
        const overIdx = col?.items.findIndex((i) => i.id === overId) ?? -1;
        if (!col || overIdx < 0) continue;
        const placement: "before" | "after" =
          clientY < rect.rawTop + rect.height / 2 ? "before" : "after";
        const targetItem =
          placement === "before" ? col.items[overIdx] : (col.items[overIdx + 1] ?? null);
        const currentIdx = col.items.findIndex((i) => i.id === moving.id);
        const sameSpot =
          targetItem?.id === moving.id ||
          (currentIdx >= 0 &&
            (moving.section ?? null) === sectionId &&
            ((targetItem !== null && targetItem.id === col.items[currentIdx + 1]?.id) ||
              (targetItem === null && currentIdx === col.items.length - 1)));
        if (sameSpot) {
          return {
            sectionId,
            beforeItemId: moving.id,
            overItemId: null,
            placement: null,
          };
        }
        return {
          sectionId,
          beforeItemId: dropBefore(sectionId, targetItem, moving),
          overItemId: overId,
          placement,
        };
      }
    }

    const sectionEls = scope.querySelectorAll<HTMLElement>("[data-drop-section]");
    for (const el of sectionEls) {
      const rect = el.getBoundingClientRect();
      if (
        clientX >= rect.left &&
        clientX <= rect.right &&
        clientY >= rect.top &&
        clientY <= rect.bottom
      ) {
        const sectionId = el.getAttribute("data-drop-section");
        if (!sectionId) continue;
        return {
          sectionId,
          beforeItemId: undefined,
          overItemId: null,
          placement: null,
        };
      }
    }

    return null;
  }, []);

  const startPointerDrag = useCallback(
    (itemId: string, startX: number, startY: number) => {
      dragCleanupRef.current?.();
      let active = false;
      let latestTarget: {
        sectionId: string;
        beforeItemId: string | undefined;
        overItemId: string | null;
        placement: "before" | "after" | null;
      } | null = null;

      const onMove = (e: PointerEvent) => {
        if (!active) {
          if (Math.hypot(e.clientX - startX, e.clientY - startY) < 4) return;
          active = true;
          setDragId(itemId);
        }
        setDragPos({ x: e.clientX, y: e.clientY });
        latestTarget = hitTestDrop(itemId, e.clientX, e.clientY);
        setDragTarget(latestTarget);
      };

      const finish = (commit: boolean) => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onCancel);
        window.removeEventListener("blur", onCancel);
        dragCleanupRef.current = null;
        if (commit && active && latestTarget) {
          const curDraft = latestDraftRef.current;
          const curCols = latestColumnsRef.current;
          const moving = curDraft?.items.find((i) => i.id === itemId);
          if (moving) {
            const targetCol = curCols.find((c) => c.id === latestTarget!.sectionId);
            const currentIdx = targetCol?.items.findIndex((i) => i.id === moving.id) ?? -1;
            const currentNextId =
              currentIdx >= 0 && targetCol ? targetCol.items[currentIdx + 1]?.id : undefined;
            const samePosition =
              currentIdx >= 0 &&
              (latestTarget.beforeItemId === moving.id ||
                ((moving.section ?? null) === latestTarget.sectionId &&
                  (latestTarget.beforeItemId === currentNextId ||
                    (latestTarget.beforeItemId === undefined &&
                      currentIdx === (targetCol?.items.length ?? 0) - 1))));
            if (!samePosition) {
              void apply(
                backend.moveDraftItem(
                  meetingId,
                  moving.id,
                  latestTarget.sectionId,
                  latestTarget.beforeItemId,
                ),
              );
            }
          }
        }
        setDragId(null);
        setDragTarget(null);
        setDragPos(null);
      };

      const onUp = () => finish(true);
      const onCancel = () => finish(false);

      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onCancel);
      window.addEventListener("blur", onCancel);
      dragCleanupRef.current = () => finish(false);
    },
    [apply, backend, hitTestDrop, meetingId],
  );

  const reorderItem = useCallback(
    (column: DraftColumn, itemIndex: number, delta: -1 | 1) => {
      const target = reorderTarget(column, itemIndex, delta);
      if (!target) return;
      const moving = column.items[itemIndex];
      void apply(
        backend.moveDraftItem(meetingId, moving.id, target.sectionId, target.beforeItemId),
      );
    },
    [apply, backend, meetingId],
  );

  const header = (
    <div className="page-head">
      <h2>
        <span className="glitch" data-text="Draft">
          Draft
        </span>
      </h2>
      <span className="head-actions">
        <button className="btn btn-small" onClick={() => onOpenTranscript(0)}>
          Transcript
        </button>
      </span>
    </div>
  );

  if (noDraft) {
    return (
      <>
        {header}
        {title && <p className="card-when">{title}</p>}
        <p className="empty">
          There is no draft for this meeting yet. The draft is made from the transcript by a
          language model, in the processing stages Extract items and Build draft.
        </p>
        <div className="card-actions" style={{ justifyContent: "flex-start" }}>
          <button className="btn btn-record" onClick={() => setBuilding(true)}>
            Build draft…
          </button>
          <button className="btn btn-ghost" onClick={onOpenQueue}>
            Open the queue
          </button>
        </div>
        {building && (
          <BuildDraftDialog
            meetingId={meetingId}
            onClose={() => setBuilding(false)}
            onStarted={() => {
              setBuilding(false);
              onOpenQueue();
            }}
          />
        )}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </>
    );
  }

  if (!view) {
    return (
      <>
        {header}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </>
    );
  }

  const { draft } = view;
  const people = view.participants;
  const locked = view.locked || lockedByOutbox === true;
  const movable = usesSections(draft);

  const changeMode = (mode: ReportMode) => {
    const template =
      mode === "template" ? (draft.template ?? defaults?.defaultTemplate ?? undefined) : undefined;
    const meetingType =
      mode === "by-type"
        ? (draft.meetingType ?? defaults?.defaultMeetingType ?? undefined)
        : undefined;
    void apply(backend.setReportMode(meetingId, mode, template, meetingType));
  };

  const addItem = (
    type: ItemType,
    text: string,
    sectionId: string | null,
    assignment?: { assignees?: string[]; assignEveryone?: boolean },
  ) =>
    apply(
      backend.addDraftItem(meetingId, {
        type,
        text,
        section: sectionId,
        ...(type === "task" && assignment
          ? {
              assignees: assignment.assignees,
              assignEveryone: assignment.assignEveryone,
            }
          : {}),
      }),
    );

  return (
    <>
      {header}
      {title && <p className="card-when">{title}</p>}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}

      {view.hasNewDraft && (
        <div className="banner" role="status">
          <span>
            <strong>A newer draft is available.</strong> Processing ran again and produced a new
            draft. Yours, with your edits, stays until you decide.
          </span>
          <span className="banner-actions">
            <button
              className="btn btn-small btn-record"
              disabled={locked}
              onClick={() => void apply(backend.acceptNewDraft(meetingId))}
            >
              Accept new draft
            </button>
            <button
              className="btn btn-small btn-ghost"
              disabled={locked}
              onClick={() => void apply(backend.discardNewDraft(meetingId))}
            >
              Discard new draft
            </button>
          </span>
        </div>
      )}
      {view.reportWarning && <p className="notice">{view.reportWarning}</p>}
      {locked && (
        <div className="banner banner-locked" role="status">
          <span>
            <strong>This draft is locked.</strong> The meeting has been published (or is currently
            being published), so the draft stays as it was sent.
          </span>
        </div>
      )}

      <div className="draft-bar">
        <span className="chip">{draft.cycle}</span>
        <span className="chip">{draft.date}</span>
        <span className="chip">Language: {draft.language}</span>
        <label className="inline-field">
          Report mode
          <select
            aria-label="Report mode"
            value={draft.mode}
            disabled={locked}
            onChange={(e) => changeMode(e.target.value as ReportMode)}
          >
            {REPORT_MODES.map((m) => (
              <option key={m} value={m}>
                {MODE_NAMES[m]}
              </option>
            ))}
          </select>
        </label>
        <ReportModeHelpPopover title="Report mode" />
        {draft.mode === "template" && (
          <label className="inline-field">
            Template
            <select
              aria-label="Template"
              value={draft.template ?? ""}
              disabled={locked}
              onChange={(e) =>
                void apply(backend.setReportMode(meetingId, "template", e.target.value))
              }
            >
              {draft.template === null && <option value="">Project default</option>}
              {(defaults?.templates ?? []).map((t) => (
                <option key={t.name} value={t.name}>
                  {t.name}
                </option>
              ))}
            </select>
          </label>
        )}
        {draft.mode === "by-type" && (
          <label className="inline-field">
            Meeting type
            <select
              aria-label="Meeting type"
              value={draft.meetingType ?? ""}
              disabled={locked}
              onChange={(e) =>
                void apply(backend.setReportMode(meetingId, "by-type", undefined, e.target.value))
              }
            >
              {draft.meetingType === null && <option value="">Choose…</option>}
              {(defaults?.meetingTypes ?? []).map((t) => (
                <option key={t.name} value={t.name}>
                  {t.name}
                </option>
              ))}
            </select>
          </label>
        )}
        <span className="mode-help">{MODE_HELP[draft.mode]}</span>
      </div>

      <section className="panel quiet" aria-label="Summary">
        <div className="panel-body">
          <h3 className="sub-head tight">Summary</h3>
          <p className="summary-text">{draft.summary || "No summary was made."}</p>
        </div>
      </section>

      {draft.warnings.length > 0 && (
        <details className="warnings">
          <summary>Warnings ({draft.warnings.length})</summary>
          <ul aria-label="Warnings">
            {draft.warnings.map((w, i) => (
              <li key={i}>
                {w.message}
                {w.tStartMs !== undefined && ` (${formatClock(w.tStartMs)}`}
                {w.tStartMs !== undefined &&
                  w.tEndMs !== undefined &&
                  ` to ${formatClock(w.tEndMs)}`}
                {w.tStartMs !== undefined && ")"}
              </li>
            ))}
          </ul>
        </details>
      )}

      <div className="pane-toggle" role="group" aria-label="View">
        <button
          className={pane === "items" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          aria-pressed={pane === "items"}
          onClick={() => setPane("items")}
        >
          Items
        </button>
        <button
          className={pane === "report" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          aria-pressed={pane === "report"}
          onClick={() => setPane("report")}
        >
          Rendered report
        </button>
        <select
          aria-label="Report type"
          value={reportKind}
          onChange={(e) => {
            setReportKind(e.target.value as ReportKind);
            setPane("report");
          }}
        >
          <option value="classic">Classic report</option>
          <option value="neutral">Neutral summary</option>
        </select>
        {pane === "items" && draft.mode !== "fixed" && !locked && (
          <button
            className="btn btn-small"
            aria-expanded={editingSections}
            onClick={() => setEditingSections((v) => !v)}
          >
            Edit sections
          </button>
        )}
      </div>

      {pane === "items" && editingSections && draft.mode !== "fixed" && !locked && (
        <SectionsEditor
          draft={draft}
          onSave={async (sections) => {
            const ok = await apply(backend.setDraftSections(meetingId, sections));
            if (ok) setEditingSections(false);
          }}
          onCancel={() => setEditingSections(false)}
        />
      )}

      {pane === "items" && (
        <>
          {!movable && (
            <p className="notice">
              The fixed layout groups items by type. Choose the template, auto or by-type mode to
              work with sections and move items between them.
            </p>
          )}
          <div className="columns" aria-label="Sections">
            {columns.map((col) => (
              <SectionColumn
                key={col.key}
                column={col}
                draft={draft}
                people={people}
                speakerMap={speakerMap}
                movable={movable && !locked}
                locked={locked}
                dragId={dragId}
                dragTarget={dragTarget}
                sourceOf={sourceOf}
                transcriptPresent={view.transcriptPresent}
                onUpdate={(id, patch) => apply(backend.updateDraftItem(meetingId, id, patch))}
                onDelete={(id) => void apply(backend.deleteDraftItem(meetingId, id))}
                onMove={(id, sectionId) =>
                  void apply(backend.moveDraftItem(meetingId, id, sectionId))
                }
                onReorder={(itemIndex, delta) => reorderItem(col, itemIndex, delta)}
                onAdd={(type, text, assignment) => addItem(type, text, col.id, assignment)}
                onToggleSource={(id) => setSourceOf((cur) => (cur === id ? null : id))}
                onJump={(ms) => onOpenTranscript(ms)}
                onDragPointerDown={startPointerDrag}
                onShowAll={() => {
                  setSourceOf(null);
                  setExpandedColumnKey(col.key);
                  setExportKeys([col.key]);
                  setExportOpen(false);
                  setExportSavedPath(null);
                  setExportError(null);
                }}
                onError={setError}
              />
            ))}
          </div>
          {dragId &&
            dragPos &&
            (() => {
              const movingItem = draft.items.find((i) => i.id === dragId);
              if (!movingItem) return null;
              return createPortal(
                <div
                  className="drag-ghost"
                  aria-hidden="true"
                  style={{ left: dragPos.x + 12, top: dragPos.y + 12 }}
                >
                  {movingItem.text}
                </div>,
                document.body,
              );
            })()}
          {expandedColumn &&
            createPortal(
              <Modal
                title={
                  projectScopeActive
                    ? `${expandedColumn.title} — All project meetings (${showAllProjectSlice?.total ?? 0})`
                    : `${expandedColumn.title} (${expandedColumn.items.length})`
                }
                fullscreen
                onClose={closeShowAll}
                footer={
                  <div className="actions">
                    {activeShowAllPager && activeShowAllPager.total > 0 && (
                      <nav className="pager" aria-label="Pages">
                        <button
                          type="button"
                          className="btn btn-ghost"
                          disabled={activeShowAllPager.page <= 1}
                          onClick={() => setShowAllPage(activeShowAllPager.page - 1)}
                        >
                          Previous page
                        </button>
                        <span className="pager-info" aria-live="polite">
                          {activeShowAllPager.start}-{activeShowAllPager.end} of{" "}
                          {activeShowAllPager.total} (page {activeShowAllPager.page} of{" "}
                          {activeShowAllPager.totalPages})
                        </span>
                        <button
                          type="button"
                          className="btn btn-ghost"
                          disabled={activeShowAllPager.page >= activeShowAllPager.totalPages}
                          onClick={() => setShowAllPage(activeShowAllPager.page + 1)}
                        >
                          Next page
                        </button>
                      </nav>
                    )}
                    <button type="button" className="btn btn-ghost" onClick={closeShowAll}>
                      Close
                    </button>
                  </div>
                }
              >
                {expandedColumn.description && !projectScopeActive && (
                  <p className="column-desc">{expandedColumn.description}</p>
                )}
                {!locked && !projectScopeActive && (
                  <AddItemForm
                    label={`Add item to ${expandedColumn.title}`}
                    types={expandedColumn.type ? [expandedColumn.type] : ITEM_TYPES}
                    people={people}
                    onAdd={(type, text, assignment) =>
                      addItem(type, text, expandedColumn.id, assignment)
                    }
                    compact
                  />
                )}
                <div className="show-all-controls">
                  <div className="actions show-all-tools">
                    <input
                      type="search"
                      className="input show-all-search"
                      aria-label="Search items"
                      placeholder="Search items..."
                      value={showAllQuery}
                      onChange={(e) => {
                        setShowAllQuery(e.target.value);
                        setShowAllPage(1);
                      }}
                    />
                    <label className="field-inline">
                      Person{" "}
                      <select
                        aria-label="Filter by person"
                        value={showAllPerson}
                        onChange={(e) => {
                          setShowAllPerson(e.target.value);
                          setShowAllPage(1);
                        }}
                      >
                        <option value={SHOW_ALL_PERSON_ALL}>All people</option>
                        {showAllPersonOptions.map((opt) => (
                          <option key={opt.value} value={opt.value}>
                            {opt.label}
                          </option>
                        ))}
                        {!projectScopeActive && (
                          <option value={SHOW_ALL_PERSON_EVERYONE}>Everyone</option>
                        )}
                        <option value={SHOW_ALL_PERSON_UNASSIGNED}>Unassigned</option>
                      </select>
                    </label>
                    <label className="field-inline">
                      Sort by{" "}
                      <select
                        aria-label="Sort items"
                        value={showAllSort}
                        onChange={(e) => {
                          setShowAllSort(e.target.value as ShowAllSort);
                          setShowAllPage(1);
                        }}
                      >
                        <option value="default">Section order</option>
                        {!projectScopeActive && <option value="tag">Tag</option>}
                        <option value="date">Date</option>
                        <option value="meeting">Meeting</option>
                      </select>
                    </label>
                    {!projectScopeActive && (
                      <button
                        type="button"
                        className="btn btn-small btn-ghost"
                        aria-expanded={exportOpen}
                        onClick={() => {
                          setExportOpen((v) => !v);
                          setExportError(null);
                        }}
                      >
                        Export (.xlsx)
                      </button>
                    )}
                  </div>

                  <div className="show-all-filter-row">
                    {isTasksShowAll && (
                      <div className="show-all-chip-group" role="group" aria-label="Task scope">
                        <span className="show-all-filter-label">Scope</span>
                        <button
                          type="button"
                          className={
                            showAllScope === "meeting"
                              ? "filter-chip filter-chip-active"
                              : "filter-chip"
                          }
                          aria-pressed={showAllScope === "meeting"}
                          onClick={() => {
                            setShowAllScope("meeting");
                            setShowAllPerson(SHOW_ALL_PERSON_ALL);
                            setExportOpen(false);
                            setShowAllPage(1);
                          }}
                        >
                          This meeting
                        </button>
                        <button
                          type="button"
                          className={
                            showAllScope === "project"
                              ? "filter-chip filter-chip-active"
                              : "filter-chip"
                          }
                          aria-pressed={showAllScope === "project"}
                          onClick={() => {
                            setShowAllScope("project");
                            setShowAllPerson(SHOW_ALL_PERSON_ALL);
                            setShowAllTags([]);
                            if (showAllSort === "tag") setShowAllSort("default");
                            setExportOpen(false);
                            setShowAllPage(1);
                          }}
                        >
                          All project meetings
                        </button>
                      </div>
                    )}

                    {!projectScopeActive && (
                      <div className="show-all-chip-group" role="group" aria-label="Filter by tag">
                        <span className="show-all-filter-label">Tags</span>
                        {ITEM_TYPES.map((tag) => {
                          const active = showAllTags.includes(tag);
                          return (
                            <button
                              key={tag}
                              type="button"
                              className={
                                active
                                  ? `filter-chip filter-chip-active badge-type-${tag}`
                                  : `filter-chip badge-type-${tag}`
                              }
                              aria-pressed={active}
                              onClick={() => toggleShowAllTag(tag)}
                            >
                              {ITEM_TYPE_LABELS[tag]}
                            </button>
                          );
                        })}
                      </div>
                    )}

                    <div
                      className="show-all-chip-group"
                      role="group"
                      aria-label="Filter by task status"
                    >
                      <span className="show-all-filter-label">Tasks</span>
                      {(
                        [
                          { value: "all", label: "All" },
                          { value: "open", label: "Open" },
                          { value: "done", label: "Done" },
                        ] as const
                      ).map((opt) => {
                        const active = showAllStatus === opt.value;
                        return (
                          <button
                            key={opt.value}
                            type="button"
                            className={active ? "filter-chip filter-chip-active" : "filter-chip"}
                            aria-pressed={active}
                            onClick={() => {
                              setShowAllStatus(opt.value);
                              setShowAllPage(1);
                            }}
                          >
                            {opt.label}
                          </button>
                        );
                      })}
                    </div>

                    {hasActiveFilters && (
                      <button
                        type="button"
                        className="btn btn-small btn-ghost"
                        onClick={() => {
                          setShowAllQuery("");
                          setShowAllTags([]);
                          setShowAllPerson(SHOW_ALL_PERSON_ALL);
                          setShowAllStatus("all");
                          setShowAllPage(1);
                        }}
                      >
                        Clear filters
                      </button>
                    )}
                  </div>

                  {exportOpen && (
                    <div className="show-all-export" role="region" aria-label="Export to Excel">
                      <div className="show-all-export-sections">
                        <span className="show-all-filter-label">Sections</span>
                        {columns.map((col) => {
                          const checked = exportKeys.includes(col.key);
                          return (
                            <label key={col.key} className="check show-all-export-check">
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={(e) => {
                                  const next = e.target.checked
                                    ? [...exportKeys, col.key]
                                    : exportKeys.filter((k) => k !== col.key);
                                  setExportKeys(next);
                                  setExportError(null);
                                }}
                              />
                              <span>
                                {col.title} ({col.items.length})
                              </span>
                            </label>
                          );
                        })}
                        <button
                          type="button"
                          className="btn btn-small btn-ghost"
                          onClick={() => {
                            const allKeys = columns.map((c) => c.key);
                            setExportKeys(
                              exportKeys.length === allKeys.length ? [expandedColumn.key] : allKeys,
                            );
                            setExportError(null);
                          }}
                        >
                          {exportKeys.length === columns.length ? "Current only" : "All sections"}
                        </button>
                      </div>
                      <div className="show-all-export-actions">
                        <label className="check show-all-export-check">
                          <input
                            type="checkbox"
                            checked={exportApplyFilters}
                            onChange={(e) => setExportApplyFilters(e.target.checked)}
                          />
                          <span>Apply current filters</span>
                        </label>
                        <button
                          type="button"
                          className="btn btn-small"
                          disabled={exporting || exportKeys.length === 0}
                          onClick={() => void runExcelExport()}
                        >
                          {exporting ? "Exporting..." : "Save Excel (.xlsx)"}
                        </button>
                      </div>
                      {exportSavedPath && (
                        <p className="show-all-export-status" role="status">
                          Saved to {exportSavedPath}
                        </p>
                      )}
                      {exportError && (
                        <p className="show-all-export-error" role="alert">
                          {exportError}
                        </p>
                      )}
                    </div>
                  )}
                </div>
                {projectScopeActive ? (
                  <>
                    {showAllBriefingLoading && !showAllBriefing && (
                      <p className="empty">Loading project tasks…</p>
                    )}
                    {!showAllBriefingLoading && !showAllBriefing && showAllBriefingError && (
                      <p className="empty" role="alert">
                        Could not load project tasks: {showAllBriefingError}
                      </p>
                    )}
                    {showAllBriefing && showAllProjectSlice && showAllProjectSlice.total === 0 && (
                      <p className="empty">No project tasks match the current filters.</p>
                    )}
                    {showAllProjectSlice && showAllProjectSlice.pageItems.length > 0 && (
                      <ul className="cycle-rows" aria-label="All project tasks">
                        {showAllProjectSlice.pageItems.map(({ task, assignee, done }) => {
                          const safeUrl = isSafeHttpUrl(task.url) ? task.url : null;
                          const today = showAllBriefing?.today ?? draft.date;
                          const closedText =
                            done && task.closedByMeeting
                              ? `Closed by meeting ${task.closedByMeeting}`
                              : null;
                          return (
                            <li
                              key={task.id}
                              className={
                                task.overdue && !done ? "cycle-row brief-overdue" : "cycle-row"
                              }
                            >
                              <div className="cycle-main">
                                <span className="cycle-name task-name-row">
                                  <span
                                    className={
                                      done ? "badge badge-job-done" : "badge badge-job-running"
                                    }
                                  >
                                    {done ? "Done" : "Open"}
                                  </span>
                                  {task.issue !== null &&
                                    (safeUrl ? (
                                      <ExternalLink className="task-issue-num" href={safeUrl}>
                                        #{task.issue}
                                      </ExternalLink>
                                    ) : (
                                      <span className="task-issue-num">#{task.issue}</span>
                                    ))}
                                  <span className={done ? "brief-done-text" : undefined}>
                                    {task.text}
                                  </span>
                                </span>
                                <span className="person-meta">
                                  {assignee}
                                  {" · "}
                                  {done
                                    ? sourceLabel(task)
                                    : `${dueLabel(task, today)} · ${sourceLabel(task)}`}
                                  {closedText && ` · ${closedText}`}
                                </span>
                              </div>
                              <div className="task-row-actions">
                                {safeUrl && (
                                  <ExternalLink className="btn btn-small btn-ghost" href={safeUrl}>
                                    Issue
                                  </ExternalLink>
                                )}
                                <button
                                  type="button"
                                  className={done ? "btn btn-small btn-ghost" : "btn btn-small"}
                                  aria-label={
                                    done
                                      ? `Mark "${task.text}" as open`
                                      : `Mark "${task.text}" as done`
                                  }
                                  disabled={pendingTaskKeys.has(`task:${task.id}`)}
                                  onClick={() => void toggleProjectTaskDone(task, !done)}
                                >
                                  {done ? "Reopen" : "Mark done"}
                                </button>
                              </div>
                            </li>
                          );
                        })}
                      </ul>
                    )}
                  </>
                ) : (
                  <>
                    {showAllSlice && showAllSlice.total === 0 && (
                      <p className="empty">No items match the current filters.</p>
                    )}
                    <ul
                      className="items"
                      aria-label={`All items of ${expandedColumn.title}`}
                      data-drop-section={
                        movable && !locked && expandedColumn.id !== null
                          ? expandedColumn.id
                          : undefined
                      }
                    >
                      {(showAllSlice?.pageItems ?? []).map(({ item, originalIndex: idx }) => (
                        <ItemCard
                          key={item.id}
                          item={item}
                          draft={draft}
                          people={people}
                          speakerMap={speakerMap}
                          movable={movable && !locked}
                          locked={locked}
                          dragging={dragId === item.id}
                          dropPlacement={
                            dragTarget?.sectionId === expandedColumn.id &&
                            dragTarget?.overItemId === item.id
                              ? dragTarget.placement
                              : null
                          }
                          canMoveUp={canReorder && idx > 0}
                          canMoveDown={canReorder && idx < expandedColumn.items.length - 1}
                          sectionId={movable && !locked ? expandedColumn.id : null}
                          sourceOpen={sourceOf === `modal:${item.id}`}
                          transcriptPresent={view.transcriptPresent}
                          taskDone={item.type === "task" ? doneItemIds.has(item.id) : undefined}
                          taskPending={pendingTaskKeys.has(`item:${item.id}`)}
                          onToggleTaskDone={
                            item.type === "task"
                              ? (nextDone) => void toggleTaskDone(item.id, nextDone)
                              : undefined
                          }
                          onUpdate={(patch) =>
                            apply(backend.updateDraftItem(meetingId, item.id, patch))
                          }
                          onDelete={() => void apply(backend.deleteDraftItem(meetingId, item.id))}
                          onMove={(sectionId) =>
                            void apply(backend.moveDraftItem(meetingId, item.id, sectionId))
                          }
                          onMoveUp={() => reorderItem(expandedColumn, idx, -1)}
                          onMoveDown={() => reorderItem(expandedColumn, idx, 1)}
                          onToggleSource={() =>
                            setSourceOf((cur) =>
                              cur === `modal:${item.id}` ? null : `modal:${item.id}`,
                            )
                          }
                          onJump={(ms) => onOpenTranscript(ms)}
                          onDragPointerDown={(x, y) => startPointerDrag(item.id, x, y)}
                          onError={setError}
                        />
                      ))}
                    </ul>
                  </>
                )}
              </Modal>,
              document.body,
            )}
          {!movable && !locked && (
            <AddItemForm
              label="Add an item"
              types={ITEM_TYPES}
              people={people}
              onAdd={(type, text, assignment) => addItem(type, text, null, assignment)}
            />
          )}
        </>
      )}

      {pane === "report" && (
        <ReportPane
          key={meetingId}
          meetingId={meetingId}
          view={view}
          locked={locked}
          reportKind={reportKind}
          onOpenTranscript={() => onOpenTranscript(0)}
          onViewUpdated={setView}
          onSaveError={setError}
        />
      )}

      {(draft.statusProposals?.length ?? 0) > 0 || !locked ? (
        <StatusProposals
          proposals={draft.statusProposals ?? []}
          locked={locked}
          tasks={tasks}
          topics={topics}
          speakerMap={speakerMap}
          transcriptPresent={view.transcriptPresent}
          onDecide={(id, decision, comment) =>
            apply(backend.setStatusDecision(meetingId, id, decision, comment))
          }
          onAdd={(target, status, comment) =>
            apply(backend.addStatusProposal(meetingId, target, status, comment || undefined))
          }
          onJump={(ms) => onOpenTranscript(ms)}
        />
      ) : null}

      <PublishPanel
        meetingId={meetingId}
        cycleId={draft.cycle}
        draftVersion={view}
        hasNewDraft={view.hasNewDraft}
      />

      {locked && (
        <CorrectionsPanel meetingId={meetingId} cycleId={draft.cycle} items={draft.items} />
      )}
    </>
  );
}

function SectionColumn(props: {
  column: DraftColumn;
  draft: DraftView["draft"];
  people: DraftView["participants"];
  speakerMap?: Record<string, string>;
  movable: boolean;
  /** The draft is read-only: nothing can be edited, added or removed. */
  locked: boolean;
  dragId: string | null;
  dragTarget: {
    sectionId: string;
    beforeItemId: string | undefined;
    overItemId: string | null;
    placement: "before" | "after" | null;
  } | null;
  sourceOf: string | null;
  transcriptPresent: boolean;
  onUpdate: (
    id: string,
    patch: {
      text?: string;
      assignee?: string | null;
      assignees?: string[];
      assignEveryone?: boolean;
      due?: string | null;
    },
  ) => Promise<boolean>;
  onDelete: (id: string) => void;
  onMove: (id: string, sectionId: string) => void;
  onReorder: (itemIndex: number, delta: -1 | 1) => void;
  onAdd: (
    type: ItemType,
    text: string,
    assignment?: { assignees?: string[]; assignEveryone?: boolean },
  ) => Promise<boolean>;
  onToggleSource: (id: string) => void;
  onJump: (ms: number) => void;
  onDragPointerDown: (itemId: string, clientX: number, clientY: number) => void;
  onShowAll: () => void;
  onError: (message: string | null) => void;
}) {
  const { column, draft, movable, locked, dragId, dragTarget } = props;
  const droppable = movable && column.id !== null && dragId !== null;
  const isOverColumn = droppable && dragTarget?.sectionId === column.id;
  const total = column.items.length;
  const hasMore = total > SECTION_ITEM_LIMIT;
  const visibleItems = hasMore ? column.items.slice(0, SECTION_ITEM_LIMIT) : column.items;
  return (
    <section
      className={isOverColumn ? "column column-over" : "column"}
      aria-label={column.title}
      data-drop-section={movable && column.id !== null ? column.id : undefined}
    >
      <header className="column-head">
        <h3>{column.title}</h3>
        <div className="column-head-actions">
          <span className="chip">{total}</span>
          <button type="button" className="btn btn-small btn-ghost" onClick={props.onShowAll}>
            Show all ({total})
          </button>
        </div>
      </header>
      {column.description && <p className="column-desc">{column.description}</p>}
      <ul className="items" aria-label={`Items of ${column.title}`}>
        {visibleItems.map((item, idx) => (
          <ItemCard
            key={item.id}
            item={item}
            draft={draft}
            people={props.people}
            speakerMap={props.speakerMap}
            movable={movable}
            locked={locked}
            dragging={dragId === item.id}
            dropPlacement={
              isOverColumn && dragTarget?.overItemId === item.id ? dragTarget.placement : null
            }
            canMoveUp={idx > 0}
            canMoveDown={idx < total - 1}
            sectionId={movable ? column.id : null}
            sourceOpen={props.sourceOf === item.id}
            transcriptPresent={props.transcriptPresent}
            onUpdate={(patch) => props.onUpdate(item.id, patch)}
            onDelete={() => props.onDelete(item.id)}
            onMove={(sectionId) => props.onMove(item.id, sectionId)}
            onMoveUp={() => props.onReorder(idx, -1)}
            onMoveDown={() => props.onReorder(idx, 1)}
            onToggleSource={() => props.onToggleSource(item.id)}
            onJump={props.onJump}
            onDragPointerDown={(x, y) => props.onDragPointerDown(item.id, x, y)}
            onError={props.onError}
          />
        ))}
      </ul>
      {hasMore && (
        <div className="column-more">
          <span>
            Showing {SECTION_ITEM_LIMIT} of {total}
          </span>
        </div>
      )}
      {!locked && (
        <AddItemForm
          label={`Add item to ${column.title}`}
          types={column.type ? [column.type] : ITEM_TYPES}
          people={props.people}
          onAdd={props.onAdd}
          compact
        />
      )}
    </section>
  );
}

function Mark({ level }: { level: Parameters<typeof certaintyMark>[0] }) {
  const m = certaintyMark(level);
  if (m.mark === "") return null;
  return (
    <span className="mark" role="img" aria-label={m.title} title={m.title}>
      {m.mark}
    </span>
  );
}

function ItemCard(props: {
  item: DraftItem;
  draft: DraftView["draft"];
  people: DraftView["participants"];
  speakerMap?: Record<string, string>;
  movable: boolean;
  locked: boolean;
  dragging: boolean;
  dropPlacement: "before" | "after" | null;
  canMoveUp: boolean;
  canMoveDown: boolean;
  sectionId: string | null;
  sourceOpen: boolean;
  transcriptPresent: boolean;
  taskDone?: boolean;
  taskPending?: boolean;
  onToggleTaskDone?: (nextDone: boolean) => void;
  onUpdate: (patch: {
    text?: string;
    assignee?: string | null;
    assignees?: string[];
    assignEveryone?: boolean;
    due?: string | null;
  }) => Promise<boolean>;
  onDelete: () => void;
  onMove: (sectionId: string) => void;
  onMoveUp: () => void;
  onMoveDown: () => void;
  onToggleSource: () => void;
  onJump: (ms: number) => void;
  onDragPointerDown: (clientX: number, clientY: number) => void;
  onError: (message: string | null) => void;
}) {
  const { item, draft, people, movable, locked, sourceOpen } = props;
  const backend = useBackend();
  const [editing, setEditing] = useState(false);
  const [text, setText] = useState(item.text);
  const [addingPerson, setAddingPerson] = useState(false);
  const [sourcePos, setSourcePos] = useState<{ top: number; left: number } | null>(null);
  const sourceBtnRef = useRef<HTMLButtonElement | null>(null);
  // Set when Escape or a save already ended the edit, so the blur that follows does nothing.
  const finished = useRef(false);
  const targets = moveTargets(draft, item);
  const unverified = isUnverified(item);

  const onToggleSourceRef = useRef(props.onToggleSource);
  useEffect(() => {
    onToggleSourceRef.current = props.onToggleSource;
  }, [props.onToggleSource]);

  useEffect(() => {
    if (!sourceOpen || !sourceBtnRef.current) return;
    const update = () => {
      const r = sourceBtnRef.current?.getBoundingClientRect();
      if (!r) return;
      setSourcePos({
        top: Math.max(8, Math.min(r.bottom + 6, window.innerHeight - 220)),
        left: Math.max(8, Math.min(r.left, window.innerWidth - 368)),
      });
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        e.stopImmediatePropagation();
        onToggleSourceRef.current();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("scroll", update, true);
    window.addEventListener("resize", update);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("scroll", update, true);
      window.removeEventListener("resize", update);
    };
  }, [sourceOpen]);

  const addToProjectPeople = async (name: string) => {
    const parts = splitPersonNames(name);
    if (parts.length === 0) {
      props.onError("Enter at least one person's name.");
      return;
    }
    const resolvedIds: string[] =
      item.assignees && item.assignees.length > 0
        ? [...item.assignees]
        : item.assignee
          ? [item.assignee]
          : [];
    const pushUnique = (id: string) => {
      if (id && !resolvedIds.includes(id)) resolvedIds.push(id);
    };
    const initialCount = resolvedIds.length;
    setAddingPerson(true);
    let failure: unknown = null;
    try {
      let cachedParticipants: ParticipantView[] | null = null;
      for (const part of parts) {
        const target = part.toLowerCase();
        const existing = people.find((p) => p.name.trim().toLowerCase() === target);
        if (existing) {
          pushUnique(existing.id);
          continue;
        }
        try {
          const created = await backend.createParticipant(part, draft.cycle);
          pushUnique(created.cycleParticipantId ?? created.id);
        } catch (e) {
          if (
            (isIpcError(e) && e.code === "duplicate") ||
            errorMessage(e).toLowerCase().includes("duplicate")
          ) {
            cachedParticipants ??= await backend.listParticipants(draft.cycle);
            const match = cachedParticipants.find((p) => p.name.trim().toLowerCase() === target);
            if (match) {
              pushUnique(match.cycleParticipantId ?? match.id);
              continue;
            }
          }
          throw e;
        }
      }
    } catch (e) {
      failure = e;
    }
    try {
      // Keep the people that were already created or matched even when a later one failed,
      // so the UI and the backend do not drift apart.
      if (resolvedIds.length > initialCount || (failure === null && resolvedIds.length > 0)) {
        await props.onUpdate(assigneePatch(resolvedIds));
      }
      if (failure !== null) props.onError(errorMessage(failure));
    } catch (e) {
      props.onError(errorMessage(e));
    } finally {
      setAddingPerson(false);
    }
  };

  const begin = () => {
    finished.current = false;
    setText(item.text);
    setEditing(true);
  };
  const commit = () => {
    if (finished.current) return;
    finished.current = true;
    const next = text.trim();
    setEditing(false);
    if (next === item.text) return;
    if (next === "") {
      props.onError("The text of an item cannot be empty. Delete the item instead.");
      return;
    }
    void props.onUpdate({ text: next });
  };

  const itemClass = [
    "item",
    props.taskDone ? "item-done" : "",
    props.dragging ? "item-dragging" : "",
    props.dropPlacement === "before" ? "item-drop-before" : "",
    props.dropPlacement === "after" ? "item-drop-after" : "",
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <li
      className={itemClass}
      data-source-root={sourceOpen ? "" : undefined}
      data-drop-item={props.sectionId !== null ? item.id : undefined}
      data-drop-section-id={props.sectionId ?? undefined}
      onKeyDown={(e) => {
        if (locked || !movable || !e.altKey) return;
        if (e.key === "ArrowUp") {
          e.preventDefault();
          e.stopPropagation();
          if (props.canMoveUp) props.onMoveUp();
        } else if (e.key === "ArrowDown") {
          e.preventDefault();
          e.stopPropagation();
          if (props.canMoveDown) props.onMoveDown();
        }
      }}
    >
      <div className="item-head">
        {movable && (
          <button
            type="button"
            className="drag-handle"
            title="Drag to reorder or move to another section"
            aria-label={`Drag: ${item.text}`}
            onPointerDown={(e) => {
              if (e.button !== 0 || locked) return;
              e.preventDefault();
              props.onDragPointerDown(e.clientX, e.clientY);
            }}
          >
            ⋮⋮
          </button>
        )}
        <span className={`badge badge-type badge-type-${item.type}`}>
          {ITEM_TYPE_LABELS[item.type]}
        </span>
        {item.type === "task" && props.onToggleTaskDone && (
          <button
            type="button"
            className={
              props.taskDone
                ? "badge badge-job-done task-status-toggle"
                : "badge badge-job-running task-status-toggle"
            }
            aria-pressed={Boolean(props.taskDone)}
            disabled={props.taskPending}
            aria-label={
              props.taskDone ? `Mark "${item.text}" as open` : `Mark "${item.text}" as done`
            }
            onClick={() => props.onToggleTaskDone?.(!props.taskDone)}
          >
            {props.taskDone ? "Done" : "Open"}
          </button>
        )}
        {item.edited && (
          <span
            className="edited-dot"
            role="img"
            aria-label="Edited by you"
            title="Edited by you"
          />
        )}
        {unverified && (
          <span className="mark mark-unverified" title="The quote was not found in the transcript">
            unverified quote
          </span>
        )}
      </div>

      {locked ? (
        <p className="seg-text item-text">{item.text}</p>
      ) : editing ? (
        <textarea
          className="seg-edit"
          aria-label={`Text of the item: ${item.text}`}
          value={text}
          rows={2}
          autoFocus
          onChange={(e) => setText(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              commit();
            } else if (e.key === "Escape") {
              e.preventDefault();
              e.stopPropagation();
              e.nativeEvent.stopImmediatePropagation();
              finished.current = true;
              setEditing(false);
            }
          }}
        />
      ) : (
        <button className="seg-text item-text" title="Click to edit the text" onClick={begin}>
          {item.text}
        </button>
      )}

      {item.type === "task" && (
        <div className="item-fields">
          <div className="item-field">
            <div className="item-field-group">
              <span className="item-field-label">Assignee</span>
              <span className="field-with-mark">
                <AssigneePicker
                  ariaLabel={`Assignee of: ${item.text}`}
                  people={people}
                  assignees={
                    item.assignees && item.assignees.length > 0
                      ? item.assignees
                      : item.assignee
                        ? [item.assignee]
                        : []
                  }
                  assignEveryone={Boolean(item.assignEveryone)}
                  disabled={locked}
                  onChange={(next) => void props.onUpdate(next)}
                />
                <Mark level={item.certainty.assignee} />
              </span>
            </div>
            {!item.assignEveryone && item.assigneeName && (
              <span className="assignee-unlisted">
                <span>{item.assigneeName} (not in project people)</span>
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  disabled={locked || addingPerson}
                  onClick={() => void addToProjectPeople(item.assigneeName!)}
                >
                  Add to project people
                </button>
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  aria-label={`Clear the assignee name of: ${item.text}`}
                  disabled={locked || addingPerson}
                  onClick={() => {
                    const existingIds =
                      item.assignees && item.assignees.length > 0
                        ? item.assignees
                        : item.assignee
                          ? [item.assignee]
                          : [];
                    void props.onUpdate(assigneePatch(existingIds));
                  }}
                >
                  Clear
                </button>
              </span>
            )}
          </div>
          <label>
            Due
            <span className="field-with-mark">
              <DueField
                key={`${item.id}:${item.due}`}
                label={`Due date of: ${item.text}`}
                value={item.due}
                disabled={locked}
                onCommit={(due) => void props.onUpdate({ due })}
              />
              <Mark level={item.certainty.due} />
            </span>
          </label>
        </div>
      )}

      <div className="item-actions">
        {item.source && (
          <button
            ref={sourceBtnRef}
            className="btn btn-small btn-ghost"
            aria-expanded={sourceOpen}
            aria-label={`Source of: ${item.text}`}
            onClick={() => {
              if (!sourceOpen && sourceBtnRef.current) {
                const r = sourceBtnRef.current.getBoundingClientRect();
                setSourcePos({
                  top: Math.max(8, Math.min(r.bottom + 6, window.innerHeight - 220)),
                  left: Math.max(8, Math.min(r.left, window.innerWidth - 368)),
                });
              }
              props.onToggleSource();
            }}
          >
            Source
          </button>
        )}
        {movable && !locked && (
          <>
            <button
              type="button"
              className="icon-btn"
              aria-label={`Move up: ${item.text}`}
              title="Move up (Alt+Up)"
              disabled={!props.canMoveUp}
              onClick={props.onMoveUp}
            >
              ↑
            </button>
            <button
              type="button"
              className="icon-btn"
              aria-label={`Move down: ${item.text}`}
              title="Move down (Alt+Down)"
              disabled={!props.canMoveDown}
              onClick={props.onMoveDown}
            >
              ↓
            </button>
          </>
        )}
        {targets.length > 0 && !locked && (
          <select
            className="move-select"
            aria-label={`Move to section: ${item.text}`}
            value=""
            onChange={(e) => e.target.value && props.onMove(e.target.value)}
          >
            <option value="">Move to…</option>
            {targets.map((s) => (
              <option key={s.id} value={s.id}>
                {s.title}
              </option>
            ))}
          </select>
        )}
        {!locked && (
          <button
            className="icon-btn"
            aria-label={`Delete: ${item.text}`}
            title="Delete the item"
            onClick={props.onDelete}
          >
            ×
          </button>
        )}
      </div>

      {sourceOpen &&
        item.source &&
        sourcePos &&
        createPortal(
          <div
            className="popover popover-portal"
            data-source-root=""
            role="dialog"
            aria-label={`Source of: ${item.text}`}
            style={{ top: sourcePos.top, left: sourcePos.left }}
            onKeyDown={(e) => {
              if (e.key === "Escape") {
                e.stopPropagation();
                e.nativeEvent.stopImmediatePropagation();
                props.onToggleSource();
              }
            }}
          >
            <blockquote>{item.source.quote}</blockquote>
            <dl className="facts">
              <div>
                <dt>Speaker</dt>
                <dd>
                  {formatSourceSpeaker(item.source.speaker, {
                    speakerMap: props.speakerMap,
                    track: item.source.track,
                  })}
                </dd>
              </div>
              <div>
                <dt>Time</dt>
                <dd>{formatClock(item.source.tStartMs)}</dd>
              </div>
              <div>
                <dt>Track</dt>
                <dd>{item.source.track}</dd>
              </div>
              <div>
                <dt>Match</dt>
                <dd>
                  {matchPercent(item.source.match)}
                  {item.source.verified ? " · found" : " · not found"}
                </dd>
              </div>
            </dl>
            <div className="popover-actions">
              <button
                className="btn btn-small"
                autoFocus
                disabled={!props.transcriptPresent}
                onClick={() => props.onJump(item.source!.tStartMs)}
              >
                Jump to transcript
              </button>
              <button className="btn btn-small btn-ghost" onClick={props.onToggleSource}>
                Close
              </button>
            </div>
          </div>,
          document.body,
        )}
    </li>
  );
}

/** A date input that keeps what is typed until it is a whole valid date; there is a button to clear it. */
function DueField(props: {
  label: string;
  value: string | null;
  disabled?: boolean;
  onCommit: (due: string | null) => void;
}) {
  const [text, setText] = useState(props.value ?? "");
  return (
    <>
      <input
        type="date"
        aria-label={props.label}
        value={text}
        disabled={props.disabled}
        onChange={(e) => {
          setText(e.target.value);
          if (isIsoDate(e.target.value)) props.onCommit(e.target.value);
        }}
      />
      {props.value !== null && !props.disabled && (
        <button
          className="icon-btn"
          type="button"
          aria-label={props.label.replace("Due date of: ", "Clear due date: ")}
          title="Clear the due date"
          onClick={() => props.onCommit(null)}
        >
          ×
        </button>
      )}
    </>
  );
}

/** Compact, scalable multi-assignee selector with an "Everyone" toggle and optional search. */
function AssigneePicker(props: {
  ariaLabel: string;
  people: DraftView["participants"];
  assignees: string[];
  assignEveryone: boolean;
  disabled?: boolean;
  onChange: (next: { assignees: string[]; assignEveryone: boolean }) => void;
}) {
  const { ariaLabel, people, assignees, assignEveryone, disabled, onChange } = props;
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [pos, setPos] = useState<{ top: number; left: number } | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const update = () => {
      const r = triggerRef.current?.getBoundingClientRect();
      if (!r) return;
      setPos({
        top: Math.max(8, Math.min(r.bottom + 4, window.innerHeight - 260)),
        left: Math.max(8, Math.min(r.left, window.innerWidth - 288)),
      });
    };
    const onDocClick = (e: MouseEvent) => {
      const target = e.target as Node;
      if (
        (!rootRef.current || !rootRef.current.contains(target)) &&
        (!popoverRef.current || !popoverRef.current.contains(target))
      ) {
        setOpen(false);
        setQuery("");
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        e.stopImmediatePropagation();
        setOpen(false);
        setQuery("");
      }
    };
    document.addEventListener("mousedown", onDocClick);
    document.addEventListener("keydown", onKeyDown);
    window.addEventListener("scroll", update, true);
    window.addEventListener("resize", update);
    return () => {
      document.removeEventListener("mousedown", onDocClick);
      document.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("scroll", update, true);
      window.removeEventListener("resize", update);
    };
  }, [open]);

  const nameById = new Map(people.map((p) => [p.id, p.name]));
  const summary = (() => {
    if (assignEveryone) return "Everyone";
    if (assignees.length === 0) return "Unassigned";
    const names = assignees.map((id) => nameById.get(id) ?? id);
    if (names.length <= 2) return names.join(", ");
    return `${names.slice(0, 2).join(", ")} +${names.length - 2}`;
  })();

  const trimmed = query.trim().toLowerCase();
  const visiblePeople = trimmed
    ? people.filter((p) => p.name.toLowerCase().includes(trimmed))
    : people;
  const extraIds = assignees.filter((id) => !nameById.has(id));

  return (
    <div
      className="assignee-picker"
      ref={rootRef}
      style={{ position: "relative", display: "inline-block" }}
    >
      <button
        ref={triggerRef}
        type="button"
        className="btn btn-small btn-ghost assignee-picker-trigger"
        aria-label={ariaLabel}
        aria-expanded={open}
        aria-haspopup="dialog"
        disabled={disabled}
        onClick={() => {
          if (!open && triggerRef.current) {
            const r = triggerRef.current.getBoundingClientRect();
            setPos({
              top: Math.max(8, Math.min(r.bottom + 4, window.innerHeight - 260)),
              left: Math.max(8, Math.min(r.left, window.innerWidth - 288)),
            });
          }
          setOpen((v) => {
            if (v) setQuery("");
            return !v;
          });
        }}
      >
        <span>{summary}</span>
        <span aria-hidden="true" style={{ marginLeft: 4 }}>
          ▾
        </span>
      </button>

      {open &&
        !disabled &&
        pos &&
        createPortal(
          <div
            ref={popoverRef}
            className="assignee-picker-popover"
            role="dialog"
            aria-label={`Select assignees (${ariaLabel})`}
            style={{
              position: "fixed",
              zIndex: 70,
              top: pos.top,
              left: pos.left,
              minWidth: 200,
              maxWidth: 280,
              padding: 8,
              borderRadius: 6,
              background: "var(--surface-2, #1f232b)",
              border: "1px solid var(--border, #333a47)",
              boxShadow: "0 6px 18px rgba(0,0,0,0.35)",
            }}
          >
            {people.length > 6 && (
              <input
                type="search"
                aria-label="Filter assignees"
                placeholder="Filter people…"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                style={{ width: "100%", marginBottom: 6 }}
              />
            )}
            <div
              style={{
                maxHeight: 200,
                overflowY: "auto",
                display: "flex",
                flexDirection: "column",
                gap: 4,
              }}
            >
              <label style={{ display: "flex", alignItems: "center", gap: 6, cursor: "pointer" }}>
                <input
                  type="checkbox"
                  checked={assignEveryone}
                  onChange={() =>
                    onChange(
                      assignEveryone
                        ? { assignees: [], assignEveryone: false }
                        : { assignees: [], assignEveryone: true },
                    )
                  }
                />
                <span>Everyone</span>
              </label>
              {visiblePeople.map((p) => {
                const checked = !assignEveryone && assignees.includes(p.id);
                return (
                  <label
                    key={p.id}
                    style={{ display: "flex", alignItems: "center", gap: 6, cursor: "pointer" }}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={() => {
                        const next = checked
                          ? assignees.filter((id) => id !== p.id)
                          : [...assignees, p.id];
                        onChange({ assignees: next, assignEveryone: false });
                      }}
                    />
                    <span>{p.name}</span>
                  </label>
                );
              })}
              {extraIds.map((id) => (
                <label
                  key={id}
                  style={{ display: "flex", alignItems: "center", gap: 6, cursor: "pointer" }}
                >
                  <input
                    type="checkbox"
                    checked={!assignEveryone}
                    onChange={() =>
                      onChange({
                        assignees: assignees.filter((x) => x !== id),
                        assignEveryone: false,
                      })
                    }
                  />
                  <span>{id}</span>
                </label>
              ))}
            </div>
            {(assignEveryone || assignees.length > 0) && (
              <div
                style={{
                  marginTop: 6,
                  paddingTop: 6,
                  borderTop: "1px solid var(--border, #333a47)",
                }}
              >
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  onClick={() => onChange({ assignees: [], assignEveryone: false })}
                >
                  Unassigned
                </button>
              </div>
            )}
          </div>,
          document.body,
        )}
    </div>
  );
}

function AddItemForm(props: {
  label: string;
  types: ItemType[];
  people: DraftView["participants"];
  onAdd: (
    type: ItemType,
    text: string,
    assignment?: { assignees?: string[]; assignEveryone?: boolean },
  ) => Promise<boolean>;
  compact?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [type, setType] = useState<ItemType>(
    props.types.includes("task") ? "task" : props.types[0],
  );
  const [text, setText] = useState("");
  const [assignees, setAssignees] = useState<string[]>([]);
  const [assignEveryone, setAssignEveryone] = useState(false);
  if (!open) {
    return (
      <button
        className="btn btn-small btn-ghost add-item"
        aria-label={props.label}
        onClick={() => setOpen(true)}
      >
        + Add item
      </button>
    );
  }
  const submit = () => {
    if (text.trim() === "") return;
    const assignment =
      type === "task" && (assignEveryone || assignees.length > 0)
        ? { assignees, assignEveryone }
        : undefined;
    void props.onAdd(type, text, assignment).then((ok) => {
      if (ok) {
        setText("");
        setAssignees([]);
        setAssignEveryone(false);
        setOpen(false);
      }
    });
  };
  return (
    <form
      className="add-form"
      aria-label={props.label}
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          e.nativeEvent.stopImmediatePropagation();
          setOpen(false);
        }
      }}
    >
      {props.types.length > 1 && (
        <select
          aria-label="Type of the new item"
          value={type}
          onChange={(e) => setType(e.target.value as ItemType)}
        >
          {props.types.map((t) => (
            <option key={t} value={t}>
              {ITEM_TYPE_LABELS[t]}
            </option>
          ))}
        </select>
      )}
      <input
        aria-label="Text of the new item"
        value={text}
        autoFocus
        onChange={(e) => setText(e.target.value)}
      />
      {type === "task" && props.people.length > 0 && (
        <AssigneePicker
          ariaLabel="Assignee of the new task"
          people={props.people}
          assignees={assignees}
          assignEveryone={assignEveryone}
          onChange={(next) => {
            setAssignees(next.assignees);
            setAssignEveryone(next.assignEveryone);
          }}
        />
      )}
      <button className="btn btn-small" type="submit" disabled={text.trim() === ""}>
        Add
      </button>
      <button className="btn btn-small btn-ghost" type="button" onClick={() => setOpen(false)}>
        Cancel
      </button>
    </form>
  );
}

/** Rename, add, remove and reorder the sections; one Save sends them all. */
function SectionsEditor(props: {
  draft: DraftView["draft"];
  onSave: (sections: DraftSection[]) => Promise<void>;
  onCancel: () => void;
}) {
  const { draft } = props;
  const [sections, setSections] = useState<DraftSection[]>(draft.sections);
  const [newTitle, setNewTitle] = useState("");
  const problem = sectionsError(sections);
  const changed = JSON.stringify(sections) !== JSON.stringify(draft.sections);
  const lost = orphanedItems(draft, sections);
  return (
    <section className="panel quiet" aria-label="Edit sections">
      <div className="panel-body">
        <ul className="rows" aria-label="Sections to edit">
          {sections.map((s, i) => (
            <li key={s.id || `new-${i}`} className="section-row">
              <input
                aria-label={`Section ${i + 1} title`}
                value={s.title}
                onChange={(e) => setSections(renameSection(sections, i, e.target.value))}
              />
              <button
                className="btn btn-small btn-ghost"
                aria-label={`Move section ${s.title} up`}
                disabled={i === 0}
                onClick={() => setSections(moveSection(sections, i, -1))}
              >
                Up
              </button>
              <button
                className="btn btn-small btn-ghost"
                aria-label={`Move section ${s.title} down`}
                disabled={i === sections.length - 1}
                onClick={() => setSections(moveSection(sections, i, 1))}
              >
                Down
              </button>
              <button
                className="btn btn-small btn-ghost"
                aria-label={`Remove section ${s.title}`}
                onClick={() => setSections(removeSection(sections, i))}
              >
                Remove
              </button>
            </li>
          ))}
        </ul>
        <form
          className="add-form"
          onSubmit={(e) => {
            e.preventDefault();
            if (newTitle.trim() === "") return;
            setSections(addSection(sections, newTitle));
            setNewTitle("");
          }}
        >
          <input
            aria-label="Title of the new section"
            value={newTitle}
            placeholder="New section"
            onChange={(e) => setNewTitle(e.target.value)}
          />
          <button className="btn btn-small" type="submit" disabled={newTitle.trim() === ""}>
            Add section
          </button>
        </form>
        {lost > 0 && (
          <p className="section-hint">
            {lost === 1 ? "1 item loses its section" : `${lost} items lose their section`} and is
            shown in the last section.
          </p>
        )}
        {problem && (
          <p className="error" role="alert">
            {problem}
          </p>
        )}
        <div className="actions">
          <button className="btn btn-ghost" onClick={props.onCancel}>
            Cancel
          </button>
          <button
            className="btn btn-record"
            disabled={!changed || problem !== null}
            onClick={() => void props.onSave(sections)}
          >
            Save sections
          </button>
        </div>
      </div>
    </section>
  );
}

const VARIANTS: { value: Exclude<RenderVariant, "neutral">; label: string }[] = [
  { value: "markdown", label: "GitHub Markdown (task checkboxes)" },
  { value: "chat", label: "Chat (Discord, Notion: plain bullets)" },
];

const REPORT_AUTOSAVE_DEBOUNCE_MS = 400;

/**
 * Report edits whose save failed after their pane was gone (another meeting was opened). They
 * are kept here and put back in the editor, with the reason, when the meeting is opened again.
 */
const failedReportSaves = new Map<string, { text: string; message: string }>();

/** The report as the layout renders it: live-editable Markdown in Text mode, preview, and neutral summary. */
function ReportPane({
  meetingId,
  view,
  locked,
  reportKind,
  onOpenTranscript,
  onViewUpdated,
  onSaveError,
}: {
  meetingId: string;
  view: DraftView;
  locked: boolean;
  reportKind: ReportKind;
  onOpenTranscript: () => void;
  onViewUpdated: (next: DraftView) => void;
  /** A save that failed after the pane was gone (switching the view): the parent shows it. */
  onSaveError: (message: string) => void;
}) {
  const backend = useBackend();
  const outbox = useOutbox();
  const [variant, setVariant] = useState<Exclude<RenderVariant, "neutral">>("markdown");
  // A rendered text belongs to the meeting and draft it was made for; an older one is not shown.
  const [chatResult, setChatResult] = useState<{
    key: string;
    text: string | null;
    error: string | null;
  } | null>(null);
  const [neutralResult, setNeutralResult] = useState<{
    draft: unknown;
    text: string | null;
    error: string | null;
  } | null>(null);
  const [copied, setCopied] = useState<string | null>(null);
  const note = useSaveNote(meetingId);
  const neutralSummary = useSaveNeutralSummary(meetingId);
  const [rendered, setRendered] = useState(false);

  const markdown = view.reportMarkdown;
  // An edit that could not be saved when this meeting was left comes back as unsaved text.
  const [recovered] = useState(() => failedReportSaves.get(meetingId) ?? null);
  const [editedMarkdown, setEditedMarkdown] = useState(recovered?.text ?? markdown);
  const [saveState, setSaveState] = useState<"idle" | "saving" | "saved" | "error">(
    recovered ? "error" : "idle",
  );
  const [saveError, setSaveError] = useState<string | null>(
    recovered ? `${recovered.message} It was put back here; saving again.` : null,
  );
  const [updatingPublished, setUpdatingPublished] = useState(false);
  const [updateStatus, setUpdateStatus] = useState<string | null>(null);
  const [updateError, setUpdateError] = useState<string | null>(null);
  const [confirmingPublic, setConfirmingPublic] = useState<{
    visibility: string;
    repo: string | null;
  } | null>(null);
  const [confirmingReset, setConfirmingReset] = useState(false);

  // What the editor holds right now, and the last text sent to the backend. Both are plain refs
  // that change synchronously: a flush or an unmount must never send an older text.
  const editedRef = useRef(recovered?.text ?? markdown);
  const lastSavedRef = useRef(markdown);
  // Texts this pane saved: the draft view echoing one of them back is not an external change.
  const echoRef = useRef(new Set<string>([markdown]));
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Saves run one after another, so a slow answer can never overwrite a newer text.
  const chainRef = useRef<Promise<void>>(Promise.resolve());
  const pendingRef = useRef(0);
  const mountedRef = useRef(true);
  const onViewUpdatedRef = useRef(onViewUpdated);
  const onSaveErrorRef = useRef(onSaveError);
  useEffect(() => {
    onViewUpdatedRef.current = onViewUpdated;
    onSaveErrorRef.current = onSaveError;
  });

  const clearTimer = () => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  };

  const adopt = useCallback((text: string) => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    editedRef.current = text;
    lastSavedRef.current = text;
    echoRef.current = new Set([text]);
    setEditedMarkdown(text);
    setSaveState("idle");
    setSaveError(null);
  }, []);

  // An external change of the report (an item edit, an accepted new draft, a reset) replaces the
  // text, unless the user has typed something that was not saved yet or a save is under way.
  useEffect(() => {
    if (echoRef.current.has(markdown)) return;
    const dirty =
      editedRef.current !== lastSavedRef.current ||
      timerRef.current !== null ||
      pendingRef.current > 0;
    if (dirty) return;
    adopt(markdown);
    setUpdateStatus(null);
    setUpdateError(null);
  }, [markdown, adopt]);

  /** Saves the text the editor holds now (after the saves already under way). Never rejects. */
  const persist = useCallback((): Promise<void> => {
    pendingRef.current += 1;
    const run = async () => {
      try {
        const value = editedRef.current;
        if (value === lastSavedRef.current) return;
        const previous = lastSavedRef.current;
        lastSavedRef.current = value;
        echoRef.current.add(value);
        if (mountedRef.current) {
          setSaveState("saving");
          setSaveError(null);
        }
        try {
          const next = await backend.saveReportMarkdown(meetingId, value);
          onViewUpdatedRef.current(next);
          if (mountedRef.current) setSaveState("saved");
        } catch (e) {
          // Not saved: the text stays unsaved, so the next change or flush tries again.
          lastSavedRef.current = previous;
          if (mountedRef.current) {
            setSaveState("error");
            setSaveError(errorMessage(e));
          } else {
            const message = `The report edit was not saved: ${errorMessage(e)}`;
            failedReportSaves.set(meetingId, { text: value, message });
            console.error(message);
            onSaveErrorRef.current(message);
          }
        }
      } finally {
        pendingRef.current -= 1;
      }
    };
    const next = chainRef.current.then(run);
    chainRef.current = next;
    return next;
  }, [backend, meetingId]);

  const flushPendingSave = useCallback((): Promise<void> => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    return persist();
  }, [persist]);

  const persistRef = useRef(persist);
  useEffect(() => {
    persistRef.current = persist;
  });
  // Leaving the pane (another tab, another meeting) keeps what was typed.
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (timerRef.current !== null) {
        clearTimeout(timerRef.current);
        timerRef.current = null;
      }
      if (editedRef.current !== lastSavedRef.current) void persistRef.current();
    };
  }, []);

  // Coming back to a meeting whose last edit was not saved: say why and try again.
  useEffect(() => {
    if (!recovered) return;
    failedReportSaves.delete(meetingId);
    timerRef.current = setTimeout(() => {
      timerRef.current = null;
      void persistRef.current();
    }, REPORT_AUTOSAVE_DEBOUNCE_MS);
    // Only once, on mount.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Closing the window or hiding the page while the debounce runs: start the save now.
  useEffect(() => {
    const flushNow = () => {
      if (editedRef.current !== lastSavedRef.current) {
        if (timerRef.current !== null) {
          clearTimeout(timerRef.current);
          timerRef.current = null;
        }
        void persistRef.current();
      }
    };
    const onHide = () => {
      if (document.visibilityState === "hidden") flushNow();
    };
    window.addEventListener("beforeunload", flushNow);
    document.addEventListener("visibilitychange", onHide);
    return () => {
      window.removeEventListener("beforeunload", flushNow);
      document.removeEventListener("visibilitychange", onHide);
    };
  }, []);

  const handleMarkdownChange = (next: string) => {
    editedRef.current = next;
    setEditedMarkdown(next);
    setUpdateStatus(null);
    setUpdateError(null);
    if (timerRef.current !== null) clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => {
      timerRef.current = null;
      void persist();
    }, REPORT_AUTOSAVE_DEBOUNCE_MS);
  };

  const chatKey = `${meetingId}\n${markdown}`;
  useEffect(() => {
    if (reportKind !== "classic" || variant !== "chat") return;
    let cancelled = false;
    backend
      .renderReport(meetingId, "chat")
      .then((t) => !cancelled && setChatResult({ key: chatKey, text: t, error: null }))
      .catch(
        (e) => !cancelled && setChatResult({ key: chatKey, text: null, error: errorMessage(e) }),
      );
    return () => {
      cancelled = true;
    };
  }, [backend, meetingId, reportKind, variant, chatKey]);

  useEffect(() => {
    if (reportKind !== "neutral") return;
    let cancelled = false;
    backend
      .renderReport(meetingId, "neutral")
      .then((t) => !cancelled && setNeutralResult({ draft: view.draft, text: t, error: null }))
      .catch(
        (e) =>
          !cancelled && setNeutralResult({ draft: view.draft, text: null, error: errorMessage(e) }),
      );
    return () => {
      cancelled = true;
    };
  }, [backend, meetingId, reportKind, view.draft]);

  const chatNow = chatResult?.key === chatKey ? chatResult : null;
  const neutralNow = neutralResult?.draft === view.draft ? neutralResult : null;
  const renderError =
    reportKind === "neutral"
      ? (neutralNow?.error ?? null)
      : variant === "chat"
        ? (chatNow?.error ?? null)
        : null;
  const text =
    reportKind === "neutral"
      ? (neutralNow?.text ?? "")
      : variant === "chat"
        ? (chatNow?.text ?? "")
        : editedMarkdown;

  const copy = () => {
    setCopied(null);
    navigator.clipboard
      .writeText(text)
      .then(() => setCopied("Copied"))
      .catch(() => setCopied("Could not copy. Select the text and copy it."));
  };

  const exportMarkdown = async () => {
    // The project name is read now: the one of another meeting must never reach the file name.
    const projectName = await lookupProjectName(backend, view.draft.cycle);
    if (reportKind === "neutral") {
      await neutralSummary.save(neutralSummaryFileName(projectName, view.draft.date));
      return;
    }
    await flushPendingSave();
    await note.save(noteFileName(projectName, view.draft.date));
  };

  const publishUpdate = async () => {
    // The text goes out only after it is saved: a failed save stops here, nothing is cut or
    // sent half way.
    await flushPendingSave();
    if (editedRef.current !== lastSavedRef.current) {
      throw new Error("The report edit is not saved yet, so it cannot be published.");
    }
    const result = await backend.publishReportUpdate(meetingId);
    setUpdateStatus(
      result.upToDate
        ? "The published report already has this text."
        : "Report update queued: the whole text goes to the repository as a new file.",
    );
  };

  const updatePublishedReport = async () => {
    setUpdateStatus(null);
    setUpdateError(null);
    setUpdatingPublished(true);
    try {
      await publishUpdate();
    } catch (e) {
      if (isIpcError(e) && e.code === "public_repo_unconfirmed") {
        // The same confirmation as when publishing the meeting; nothing was queued yet.
        const plan = await backend.publishPlan(meetingId).catch(() => null);
        setConfirmingPublic({
          visibility: publicRepoBlock(plan)?.visibility ?? "public",
          repo: plan?.repo.github ?? null,
        });
      } else {
        setUpdateError(errorMessage(e));
      }
    } finally {
      setUpdatingPublished(false);
    }
  };

  const confirmPublicAndUpdate = async () => {
    setUpdatingPublished(true);
    setUpdateError(null);
    try {
      await backend.confirmPublicRepo(view.draft.cycle);
      await publishUpdate();
      setConfirmingPublic(null);
    } catch (e) {
      setUpdateError(errorMessage(e));
      setConfirmingPublic(null);
    } finally {
      setUpdatingPublished(false);
    }
  };

  const resetToGenerated = async () => {
    setConfirmingReset(false);
    clearTimer();
    try {
      await chainRef.current;
      const next = await backend.resetReportMarkdown(meetingId);
      adopt(next.reportMarkdown);
      onViewUpdatedRef.current(next);
    } catch (e) {
      setSaveError(errorMessage(e));
      setSaveState("error");
    }
  };

  // The newest update of the published report, from the outbox: where it stands and a retry.
  const updateOp = useMemo(() => {
    const mine = outbox ? opsOf(outbox, meetingId) : [];
    return (
      mine
        .filter((o) => o.opKey.startsWith("report-update:") && o.state !== "cancelled")
        .sort((a, b) => b.id - a.id)[0] ?? null
    );
  }, [outbox, meetingId]);

  const activeSave = reportKind === "neutral" ? neutralSummary : note;
  const isEditableMarkdown = reportKind === "classic" && variant === "markdown";

  return (
    <section className="report-pane" aria-label="Report">
      <div className="report-tools" role="toolbar" aria-label="Report toolbar">
        <span className="report-tools-left pane-toggle" role="group" aria-label="Report view">
          <button
            type="button"
            className={rendered ? "btn btn-small btn-ghost" : "btn btn-small btn-stop"}
            aria-pressed={!rendered}
            onClick={() => setRendered(false)}
          >
            Text
          </button>
          <button
            type="button"
            className={rendered ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
            aria-pressed={rendered}
            onClick={() => {
              void flushPendingSave();
              setRendered(true);
            }}
          >
            Preview
          </button>
        </span>
        <div className="report-tools-right">
          {reportKind === "classic" && (
            <>
              <label className="report-format-field">
                <span>Format</span>
                <select
                  aria-label="Report format"
                  value={variant}
                  onChange={(e) => {
                    void flushPendingSave();
                    setVariant(e.target.value as Exclude<RenderVariant, "neutral">);
                  }}
                >
                  {VARIANTS.map((v) => (
                    <option key={v.value} value={v.value}>
                      {v.label}
                    </option>
                  ))}
                </select>
              </label>
              <span className="chip">{MODE_LABELS[view.draft.mode]}</span>
            </>
          )}
          <button type="button" className="btn btn-small" onClick={copy}>
            Copy
          </button>
          {reportKind === "classic" && locked && (
            <button
              type="button"
              className="btn btn-small"
              disabled={updatingPublished}
              title="Publish the edited report to the repository as a new file next to the published one"
              onClick={() => void updatePublishedReport()}
            >
              {updatingPublished ? "Updating…" : "Update published report"}
            </button>
          )}
          <button
            className="btn btn-small btn-record"
            type="button"
            disabled={activeSave.saving}
            onClick={() => void exportMarkdown()}
          >
            {activeSave.saving
              ? "Saving…"
              : reportKind === "neutral"
                ? "Download summary (.md)"
                : "Download note (.md)"}
          </button>
        </div>
      </div>
      {reportKind === "classic" && view.reportEdited && (
        <p className="section-hint report-edited-note">
          This report was edited by hand, so changes to items, sections, the report mode or "Don't
          create tasks" no longer update it.{" "}
          {confirmingReset ? (
            <>
              Discard your edits?{" "}
              <button
                type="button"
                className="btn btn-small btn-ghost"
                onClick={() => void resetToGenerated()}
              >
                Discard edits
              </button>{" "}
              <button
                type="button"
                className="btn btn-small btn-ghost"
                onClick={() => setConfirmingReset(false)}
              >
                Keep them
              </button>
            </>
          ) : (
            <button
              type="button"
              className="btn btn-small btn-ghost"
              onClick={() => setConfirmingReset(true)}
            >
              Reset to generated report
            </button>
          )}
        </p>
      )}
      {reportKind === "classic" && variant === "chat" && view.reportEdited && (
        <p className="section-hint">
          The chat version is generated from the items of the draft, not from your edits of the
          Markdown report.
        </p>
      )}
      {(copied ||
        activeSave.savedPath ||
        activeSave.error ||
        saveState === "saving" ||
        saveState === "saved" ||
        saveError ||
        renderError ||
        updateStatus ||
        updateError ||
        updateOp) && (
        <div className="report-status">
          {saveState === "saving" && <span role="status">Saving…</span>}
          {saveState === "saved" && <span role="status">Saved</span>}
          {saveError && (
            <span className="error" role="alert">
              {saveError}
            </span>
          )}
          {renderError && (
            <span className="error" role="alert">
              {renderError}
            </span>
          )}
          {updateStatus && (
            <span className="valid-note" role="status">
              {updateStatus}
            </span>
          )}
          {updateError && (
            <span className="error" role="alert">
              {updateError}
            </span>
          )}
          {updateOp && (
            <span
              className={updateOp.state === "failed" ? "error" : "valid-note"}
              role="status"
              aria-label="Report update status"
            >
              Report update: {OP_STATE_LABELS[updateOp.state].toLowerCase()}
              {updateOp.state === "failed" && updateOp.lastError ? ` (${updateOp.lastError})` : ""}
              {(updateOp.state === "failed" || updateOp.state === "queued") &&
                updateOp.attempts > 0 && (
                  <>
                    {" "}
                    <button
                      type="button"
                      className="btn btn-small btn-ghost"
                      onClick={() =>
                        void backend
                          .retryOutboxOp(updateOp.id)
                          .catch((e) => setUpdateError(errorMessage(e)))
                      }
                    >
                      Retry now
                    </button>
                  </>
                )}
            </span>
          )}
          {copied && <span role="status">{copied}</span>}
          {activeSave.savedPath && (
            <span className="valid-note" role="status">
              {reportKind === "neutral"
                ? `Saved neutral summary to ${activeSave.savedPath}`
                : `Saved note to ${activeSave.savedPath}`}
            </span>
          )}
          {activeSave.error && (
            <span className="error" role="alert">
              {activeSave.error}
            </span>
          )}
        </div>
      )}
      {rendered ? (
        <MarkdownView
          source={text}
          variant={reportKind === "classic" && variant === "chat" ? "discord" : "github"}
          label={
            reportKind === "neutral"
              ? "Neutral summary preview"
              : variant === "chat"
                ? "Discord message preview"
                : "Report preview"
          }
          onOpenTranscript={onOpenTranscript}
        />
      ) : isEditableMarkdown ? (
        <textarea
          className="report-pre report-editor"
          aria-label="Rendered report"
          rows={18}
          value={editedMarkdown}
          onChange={(e) => handleMarkdownChange(e.target.value)}
        />
      ) : (
        <pre
          className="report-pre"
          aria-label={reportKind === "neutral" ? "Neutral summary" : "Rendered report"}
          tabIndex={0}
        >
          {text}
        </pre>
      )}
      {confirmingPublic && (
        <PublicRepoDialog
          visibility={confirmingPublic.visibility}
          repo={confirmingPublic.repo}
          busy={updatingPublished}
          onCancel={() => setConfirmingPublic(null)}
          onConfirm={() => void confirmPublicAndUpdate()}
        />
      )}
    </section>
  );
}
