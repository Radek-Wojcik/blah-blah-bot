import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import {
  type AllItemsMeetingSource,
  type BrowseItemEntry,
  ITEM_TYPES,
  ITEM_TYPE_LABELS,
  MEETINGS_DROPDOWN_CHUNK_SIZE,
  SHOW_ALL_PAGE_SIZE,
  SHOW_ALL_PERSON_ALL,
  SHOW_ALL_PERSON_EVERYONE,
  SHOW_ALL_PERSON_UNASSIGNED,
  type ShowAllSort,
  type ShowAllStatusFilter,
  briefingTaskKeyForItem,
  buildBrowseExportXlsx,
  collectBrowseItems,
  doneEntryKeysFromBriefing,
  exportFileName,
  filterAndSortBrowseItems,
  formatClock,
  formatItemPeople,
  formatSourceSpeaker,
  isoDateFromUnixMs,
  paginateItems,
} from "../draft";
import { errorMessage } from "../hooks";
import { isIpcError } from "../ipc/tauri";
import type { Briefing, DraftView, ItemType, MeetingSummary } from "../ipc/types";
import { lookupProjectName } from "../note-export";
import { TaskDetails } from "../components/TaskDetails";
import { Modal } from "./Modal";

interface AvailableMeeting {
  id: string;
  title: string;
  date: string;
  isCurrent: boolean;
}

export interface AllItemsPanelProps {
  meetingId: string;
  meetingTitle: string;
  view: DraftView;
  speakerMap: Record<string, string>;
  onOpenTranscript: (atMs: number) => void;
  onError: (message: string | null) => void;
  onClose: () => void;
  /** The current meeting is being sent. */
  sending?: boolean;
  /** Takes the new view of the current meeting after a change. */
  onViewUpdated?: (view: DraftView) => void;
}

/**
 * Combined search, filter, sort, and Excel export panel across all sections of the current
 * meeting and optionally any other meetings in the project.
 */
export function AllItemsPanel(props: AllItemsPanelProps) {
  const { meetingId, meetingTitle, view, speakerMap, onOpenTranscript, onError, onClose } = props;
  const { sending, onViewUpdated } = props;
  const backend = useBackend();
  const cycleId = view.draft.cycle;
  const currentTitle = meetingTitle.trim() || meetingId;
  const currentDate = view.draft.date;

  const [otherMeetings, setOtherMeetings] = useState<AvailableMeeting[]>([]);
  const [selectedMeetingIds, setSelectedMeetingIds] = useState<string[]>(() => [meetingId]);
  const [loadedDrafts, setLoadedDrafts] = useState<Record<string, DraftView>>({});
  // Meetings whose draft could not be loaded: id -> message (null when the draft simply does not exist).
  const [failedDrafts, setFailedDrafts] = useState<Record<string, string | null>>({});
  const inFlightDraftIdsRef = useRef<Set<string>>(new Set());
  const selectedIdsRef = useRef<string[]>([]);
  const meetingsTriggerRef = useRef<HTMLButtonElement>(null);
  const [meetingsDropdownOpen, setMeetingsDropdownOpen] = useState(false);
  const [meetingSearch, setMeetingSearch] = useState("");
  const [meetingsVisibleCount, setMeetingsVisibleCount] = useState(MEETINGS_DROPDOWN_CHUNK_SIZE);

  const availableMeetings = useMemo<AvailableMeeting[]>(
    () => [
      { id: meetingId, title: currentTitle, date: currentDate, isCurrent: true },
      ...otherMeetings.map((m) => {
        const dv = loadedDrafts[m.id];
        return dv && dv.draft.date ? { ...m, date: dv.draft.date } : m;
      }),
    ],
    [meetingId, currentTitle, currentDate, otherMeetings, loadedDrafts],
  );

  const [query, setQuery] = useState("");
  const [selectedSections, setSelectedSections] = useState<string[]>([]);
  const [selectedTags, setSelectedTags] = useState<ItemType[]>([]);
  const [person, setPerson] = useState<string>(SHOW_ALL_PERSON_ALL);
  const [status, setStatus] = useState<ShowAllStatusFilter>("all");
  const [sortBy, setSortBy] = useState<ShowAllSort>("default");
  const [page, setPage] = useState(1);

  const [briefing, setBriefing] = useState<Briefing | null>(null);
  const [doneOverrides, setDoneOverrides] = useState<Record<string, boolean>>({});
  const [pendingTaskKeys, setPendingTaskKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [taskError, setTaskError] = useState<string | null>(null);
  const inFlightTaskKeysRef = useRef<Set<string>>(new Set());
  const briefingRequestRef = useRef(0);

  // Close the meetings dropdown when clicking outside of it, or on Escape (only the dropdown, not the modal).
  useEffect(() => {
    if (!meetingsDropdownOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      setMeetingsDropdownOpen(false);
      meetingsTriggerRef.current?.focus();
    };
    window.addEventListener("keydown", onKey, true);
    const onDown = (e: MouseEvent) => {
      if (!(e.target instanceof Element) || !e.target.closest("[data-meetings-dropdown]")) {
        setMeetingsDropdownOpen(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      document.removeEventListener("mousedown", onDown);
    };
  }, [meetingsDropdownOpen]);

  const filteredMeetings = useMemo(() => {
    const needle = meetingSearch.trim().toLowerCase();
    if (!needle) return availableMeetings;
    return availableMeetings.filter((m) =>
      `${m.title} ${m.date} ${m.id}`.toLowerCase().includes(needle),
    );
  }, [availableMeetings, meetingSearch]);

  const visibleMeetings = useMemo(
    () => filteredMeetings.slice(0, meetingsVisibleCount),
    [filteredMeetings, meetingsVisibleCount],
  );
  const hasMoreMeetings = visibleMeetings.length < filteredMeetings.length;

  const selectedMeetings = useMemo(() => {
    const selectedSet = new Set(selectedMeetingIds);
    return availableMeetings.filter((m) => selectedSet.has(m.id));
  }, [availableMeetings, selectedMeetingIds]);

  const [exportOpen, setExportOpen] = useState(false);
  const [exportSectionKeys, setExportSectionKeys] = useState<string[] | null>(null);
  const [exportApplyFilters, setExportApplyFilters] = useState(true);
  const [exporting, setExporting] = useState(false);
  const [exportSavedPath, setExportSavedPath] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);

  // Discover eligible project meetings that can be included alongside the current meeting.
  useEffect(() => {
    let cancelled = false;
    backend
      .listMeetings()
      .then((list: MeetingSummary[]) => {
        if (cancelled) return;
        const others = list
          .filter((m) => {
            if (m.id === meetingId) return false;
            if (m.hasDraft === false) return false;
            return cycleId ? m.cycleId === cycleId : !m.cycleId;
          })
          .sort((a, b) => b.startedUnixMs - a.startedUnixMs)
          .map((m) => ({
            id: m.id,
            title: m.title.trim() || m.id,
            date: isoDateFromUnixMs(m.startedUnixMs),
            isCurrent: false,
          }));
        setOtherMeetings(others);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [backend, meetingId, cycleId]);

  // Fetch drafts on demand for any newly selected meetings other than the current one.
  const missingMeetingIds = useMemo(
    () =>
      selectedMeetingIds.filter(
        (id) => id !== meetingId && !(id in loadedDrafts) && !(id in failedDrafts),
      ),
    [selectedMeetingIds, meetingId, loadedDrafts, failedDrafts],
  );
  const loadingMeetings = missingMeetingIds.length > 0;
  const meetingsError =
    selectedMeetingIds.map((id) => failedDrafts[id]).find((m) => typeof m === "string") ?? null;

  useEffect(() => {
    selectedIdsRef.current = selectedMeetingIds;
  }, [selectedMeetingIds]);

  useEffect(() => {
    // Each id is fetched once: ids already in flight are skipped when the selection changes.
    for (const id of missingMeetingIds) {
      if (inFlightDraftIdsRef.current.has(id)) continue;
      inFlightDraftIdsRef.current.add(id);
      backend
        .getDraft(id)
        .then((dv) => {
          setLoadedDrafts((prev) => ({ ...prev, [id]: dv }));
        })
        .catch((reason: unknown) => {
          // A meeting deselected while loading is not remembered as failed, so it can be retried.
          if (!selectedIdsRef.current.includes(id)) return;
          const message =
            isIpcError(reason) && reason.code === "no_draft" ? null : errorMessage(reason);
          setFailedDrafts((prev) => ({ ...prev, [id]: message }));
        })
        .finally(() => {
          inFlightDraftIdsRef.current.delete(id);
        });
    }
  }, [backend, missingMeetingIds]);

  const activeSources = useMemo<AllItemsMeetingSource[]>(() => {
    const selectedSet = new Set(selectedMeetingIds);
    const sources: AllItemsMeetingSource[] = [];
    for (const m of availableMeetings) {
      if (!selectedSet.has(m.id)) continue;
      if (m.id === meetingId) {
        sources.push({
          meetingId,
          meetingTitle: currentTitle,
          meetingDate: currentDate,
          cycleId: view.draft.cycle,
          isCurrent: true,
          draft: view.draft,
          people: view.participants,
        });
      } else {
        const dv = loadedDrafts[m.id];
        if (!dv) continue;
        sources.push({
          meetingId: m.id,
          meetingTitle: m.title,
          meetingDate: dv.draft.date || m.date,
          cycleId: dv.draft.cycle || cycleId,
          isCurrent: false,
          draft: dv.draft,
          people: dv.participants,
        });
      }
    }
    return sources;
  }, [
    availableMeetings,
    selectedMeetingIds,
    meetingId,
    currentTitle,
    currentDate,
    view,
    loadedDrafts,
    cycleId,
  ]);

  const activeSourcesRef = useRef(activeSources);
  useEffect(() => {
    activeSourcesRef.current = activeSources;
  }, [activeSources]);

  const refreshBriefing = useCallback(
    async (clearOverrides: boolean): Promise<boolean> => {
      if (!cycleId) return false;
      const requestId = ++briefingRequestRef.current;
      try {
        const b = await backend.getBriefing(cycleId, false);
        if (requestId !== briefingRequestRef.current) return false;
        setBriefing(b);
        if (clearOverrides) {
          setDoneOverrides({});
        } else {
          const synced = doneEntryKeysFromBriefing(b, activeSourcesRef.current);
          setDoneOverrides((prev) => {
            const kept: Record<string, boolean> = {};
            for (const [key, value] of Object.entries(prev)) {
              if (synced.has(key) !== value) kept[key] = value;
            }
            return Object.keys(kept).length === Object.keys(prev).length ? prev : kept;
          });
        }
        return true;
      } catch {
        return false;
      }
    },
    [backend, cycleId],
  );

  useEffect(() => {
    if (!cycleId) return;
    let cancelled = false;
    void Promise.resolve().then(() => {
      if (!cancelled) void refreshBriefing(false);
    });
    return () => {
      cancelled = true;
      briefingRequestRef.current += 1;
    };
  }, [cycleId, refreshBriefing]);

  const collected = useMemo(() => collectBrowseItems(activeSources), [activeSources]);

  const doneEntryKeys = useMemo(() => {
    const done = doneEntryKeysFromBriefing(briefing, activeSources);
    for (const [key, value] of Object.entries(doneOverrides)) {
      if (value) done.add(key);
      else done.delete(key);
    }
    return done;
  }, [briefing, activeSources, doneOverrides]);

  const availableSectionKeySet = useMemo(
    () => new Set(collected.sections.map((s) => s.key)),
    [collected.sections],
  );
  const effectiveSections = useMemo(
    () => selectedSections.filter((k) => availableSectionKeySet.has(k)),
    [selectedSections, availableSectionKeySet],
  );
  const effectiveExportSections = useMemo(() => {
    if (exportSectionKeys === null) return collected.sections.map((s) => s.key);
    return exportSectionKeys.filter((k) => availableSectionKeySet.has(k));
  }, [exportSectionKeys, collected.sections, availableSectionKeySet]);

  const filtered = useMemo(
    () =>
      filterAndSortBrowseItems(collected.entries, {
        sections: effectiveSections,
        tags: selectedTags,
        person,
        status,
        query,
        sortBy,
        people: collected.people,
        doneEntryKeys,
      }),
    [
      collected.entries,
      collected.people,
      effectiveSections,
      selectedTags,
      person,
      status,
      query,
      sortBy,
      doneEntryKeys,
    ],
  );

  const pager = useMemo(() => paginateItems(filtered, page, SHOW_ALL_PAGE_SIZE), [filtered, page]);

  const setTaskPending = useCallback((key: string, pending: boolean) => {
    if (pending) inFlightTaskKeysRef.current.add(key);
    else inFlightTaskKeysRef.current.delete(key);
    setPendingTaskKeys(new Set(inFlightTaskKeysRef.current));
  }, []);

  const toggleEntryTaskDone = useCallback(
    async (entry: BrowseItemEntry, nextDone: boolean) => {
      const targetCycleId = entry.cycleId || cycleId;
      if (!targetCycleId) return;
      if (inFlightTaskKeysRef.current.has(entry.key)) return;
      setTaskPending(entry.key, true);
      setTaskError(null);
      onError(null);
      setDoneOverrides((prev) => ({ ...prev, [entry.key]: nextDone }));
      try {
        let known = briefing;
        if (!known) {
          try {
            known = await backend.getBriefing(targetCycleId, false);
          } catch {
            known = null;
          }
        }
        const taskKey = briefingTaskKeyForItem(
          known,
          entry.meetingId,
          entry.item.id,
          entry.meetingDate,
        );
        try {
          await backend.setTaskDone(targetCycleId, taskKey, nextDone);
        } catch (e) {
          const message = errorMessage(e);
          setTaskError(message);
          onError(message);
          // The change may be saved locally even if remote sync failed; prefer what the store holds.
          const reloaded = await refreshBriefing(true);
          if (!reloaded) {
            setDoneOverrides((prev) => {
              const next = { ...prev };
              delete next[entry.key];
              return next;
            });
          }
          return;
        }
        await refreshBriefing(false);
      } finally {
        setTaskPending(entry.key, false);
      }
    },
    [backend, briefing, cycleId, onError, refreshBriefing, setTaskPending],
  );

  const saveDetails = async (entry: BrowseItemEntry, details: string | null) => {
    onError(null);
    try {
      const next = await backend.updateDraftItem(entry.meetingId, entry.item.id, { details });
      if (entry.meetingId === meetingId) onViewUpdated?.(next);
      else setLoadedDrafts((prev) => ({ ...prev, [entry.meetingId]: next }));
      return true;
    } catch (e) {
      onError(errorMessage(e));
      return false;
    }
  };

  const toggleMeeting = useCallback((id: string, checked: boolean) => {
    setSelectedMeetingIds((prev) => {
      if (checked) return prev.includes(id) ? prev : [...prev, id];
      return prev.filter((x) => x !== id);
    });
    if (!checked) {
      setFailedDrafts((prev) => {
        if (!(id in prev)) return prev;
        const next = { ...prev };
        delete next[id];
        return next;
      });
    }
    setPage(1);
  }, []);

  const toggleSection = useCallback((sectionKey: string) => {
    setSelectedSections((prev) =>
      prev.includes(sectionKey) ? prev.filter((s) => s !== sectionKey) : [...prev, sectionKey],
    );
    setPage(1);
  }, []);

  const toggleTag = useCallback((tag: ItemType) => {
    setSelectedTags((prev) =>
      prev.includes(tag) ? prev.filter((t) => t !== tag) : [...prev, tag],
    );
    setPage(1);
  }, []);

  const hasActiveFilters =
    query.trim() !== "" ||
    effectiveSections.length > 0 ||
    selectedTags.length > 0 ||
    person !== SHOW_ALL_PERSON_ALL ||
    status !== "all";

  const clearFilters = useCallback(() => {
    setQuery("");
    setSelectedSections([]);
    setSelectedTags([]);
    setPerson(SHOW_ALL_PERSON_ALL);
    setStatus("all");
    setPage(1);
  }, []);

  const runExcelExport = useCallback(async () => {
    if (effectiveExportSections.length === 0) {
      setExportError("Select at least one section to export.");
      return;
    }
    setExportError(null);
    setExportSavedPath(null);
    setExporting(true);
    try {
      const bytes = buildBrowseExportXlsx({
        entries: collected.entries,
        sectionKeys: effectiveExportSections,
        people: collected.people,
        doneEntryKeys,
        filter: exportApplyFilters
          ? {
              query,
              tags: selectedTags,
              person,
              status,
              sortBy,
            }
          : undefined,
      });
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
    collected.entries,
    collected.people,
    doneEntryKeys,
    effectiveExportSections,
    exportApplyFilters,
    person,
    query,
    selectedTags,
    sortBy,
    status,
    view.draft.cycle,
    view.draft.date,
  ]);

  const onlyCurrentSelected =
    selectedMeetingIds.length === 1 && selectedMeetingIds[0] === meetingId;

  const modalFooter = (
    <div className="actions" style={{ display: "flex", alignItems: "center", gap: "10px" }}>
      {pager.total > 0 && pager.totalPages > 1 && (
        <nav className="pager" aria-label="Pages">
          <button
            type="button"
            className="btn btn-ghost"
            disabled={pager.page <= 1}
            onClick={() => setPage(pager.page - 1)}
          >
            Previous page
          </button>
          <span className="pager-info" aria-live="polite">
            {pager.start}-{pager.end} of {pager.total} (page {pager.page} of {pager.totalPages})
          </span>
          <button
            type="button"
            className="btn btn-ghost"
            disabled={pager.page >= pager.totalPages}
            onClick={() => setPage(pager.page + 1)}
          >
            Next page
          </button>
        </nav>
      )}
      <button
        type="button"
        className="btn btn-ghost"
        style={{ marginLeft: "auto" }}
        onClick={onClose}
      >
        Close
      </button>
    </div>
  );

  return (
    <Modal title="Browse all items" fullscreen onClose={onClose} footer={modalFooter}>
      <div className="all-items-panel">
        <header className="all-items-header">
          <div className="all-items-title-group">
            <span className="chip" aria-live="polite">
              {filtered.length === collected.entries.length
                ? `${filtered.length}`
                : `${filtered.length} of ${collected.entries.length}`}
            </span>
          </div>
          <div className="all-items-header-actions">
            <button
              type="button"
              className={exportOpen ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
              aria-expanded={exportOpen}
              onClick={() => {
                setExportOpen((v) => !v);
                setExportError(null);
                setExportSavedPath(null);
              }}
            >
              Export (.xlsx)
            </button>
          </div>
        </header>

        <div className="all-items-controls">
          <div className="all-items-scope" role="group" aria-label="Meetings">
            <div className="all-items-scope-head">
              <div data-meetings-dropdown="" style={{ position: "relative" }}>
                <button
                  type="button"
                  className={
                    meetingsDropdownOpen ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"
                  }
                  aria-expanded={meetingsDropdownOpen}
                  aria-haspopup="dialog"
                  aria-label="Choose meetings"
                  ref={meetingsTriggerRef}
                  onClick={() => {
                    if (!meetingsDropdownOpen) {
                      setMeetingsVisibleCount(MEETINGS_DROPDOWN_CHUNK_SIZE);
                    }
                    setMeetingsDropdownOpen(!meetingsDropdownOpen);
                  }}
                >
                  Meetings ({selectedMeetingIds.length} of {availableMeetings.length})
                </button>
                {meetingsDropdownOpen && (
                  <div
                    role="region"
                    aria-label="Meeting picker"
                    style={{
                      position: "absolute",
                      top: "calc(100% + 4px)",
                      left: 0,
                      zIndex: 20,
                      width: "min(85vw, 420px)",
                      padding: "10px",
                      background: "var(--panel)",
                      border: "1px solid var(--line)",
                      boxShadow: "0 8px 24px rgba(0, 0, 0, 0.45)",
                      display: "flex",
                      flexDirection: "column",
                      gap: "8px",
                    }}
                  >
                    <input
                      type="search"
                      className="input"
                      aria-label="Search meetings"
                      placeholder="Filter meetings by title..."
                      value={meetingSearch}
                      onChange={(e) => {
                        setMeetingSearch(e.target.value);
                        setMeetingsVisibleCount(MEETINGS_DROPDOWN_CHUNK_SIZE);
                      }}
                    />
                    <div
                      role="group"
                      aria-label="Available meetings"
                      style={{
                        maxHeight: "240px",
                        overflowY: "auto",
                        display: "flex",
                        flexDirection: "column",
                        gap: "6px",
                        paddingRight: "4px",
                      }}
                      onScroll={(e) => {
                        if (!hasMoreMeetings) return;
                        const el = e.currentTarget;
                        if (el.scrollTop + el.clientHeight >= el.scrollHeight - 24) {
                          setMeetingsVisibleCount((n) => n + MEETINGS_DROPDOWN_CHUNK_SIZE);
                        }
                      }}
                    >
                      {visibleMeetings.length === 0 ? (
                        <p className="section-hint">No meetings match.</p>
                      ) : (
                        visibleMeetings.map((m) => {
                          const checked = selectedMeetingIds.includes(m.id);
                          return (
                            <label key={m.id} className="all-items-check">
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={(e) => toggleMeeting(m.id, e.target.checked)}
                              />
                              <span>
                                {m.title}
                                {m.date ? ` (${m.date})` : ""}
                                {m.isCurrent ? " — current" : ""}
                              </span>
                            </label>
                          );
                        })
                      )}
                    </div>
                    {hasMoreMeetings && (
                      <button
                        type="button"
                        className="btn btn-small btn-ghost"
                        onClick={() =>
                          setMeetingsVisibleCount((n) => n + MEETINGS_DROPDOWN_CHUNK_SIZE)
                        }
                      >
                        Load more ({filteredMeetings.length - visibleMeetings.length} more)
                      </button>
                    )}
                  </div>
                )}
              </div>
              <div className="all-items-scope-actions">
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  disabled={onlyCurrentSelected}
                  onClick={() => {
                    setSelectedMeetingIds([meetingId]);
                    setPage(1);
                  }}
                >
                  Current only
                </button>
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  disabled={selectedMeetingIds.length === 0}
                  onClick={() => {
                    setSelectedMeetingIds([]);
                    setPage(1);
                  }}
                >
                  Clear all
                </button>
              </div>
            </div>
            {selectedMeetings.length > 0 && (
              <div
                style={{
                  display: "flex",
                  flexWrap: "wrap",
                  gap: "6px",
                }}
                aria-label="Selected meetings"
              >
                {selectedMeetings.map((m) => (
                  <span
                    key={m.id}
                    className="chip"
                    style={{ display: "inline-flex", alignItems: "center", gap: "6px" }}
                  >
                    <span>
                      {m.title}
                      {m.date ? ` (${m.date})` : ""}
                      {m.isCurrent ? " — current" : ""}
                    </span>
                    <button
                      type="button"
                      className="btn btn-small btn-ghost"
                      style={{ padding: "0 4px", minHeight: "auto", lineHeight: 1 }}
                      aria-label={`Remove ${m.title}`}
                      onClick={() => toggleMeeting(m.id, false)}
                    >
                      x
                    </button>
                  </span>
                ))}
              </div>
            )}
            {loadingMeetings && (
              <p className="section-hint" role="status">
                Loading selected meetings…
              </p>
            )}
            {meetingsError && (
              <p className="show-all-export-error" role="alert">
                {meetingsError}
              </p>
            )}
            {taskError && (
              <p className="show-all-export-error" role="alert">
                {taskError}
              </p>
            )}
          </div>

          <div className="actions show-all-tools">
            <input
              type="search"
              className="input show-all-search"
              aria-label="Search items"
              placeholder="Search items, people, meetings..."
              value={query}
              onChange={(e) => {
                setQuery(e.target.value);
                setPage(1);
              }}
            />
            <label className="field-inline">
              Person{" "}
              <select
                aria-label="Filter by person"
                value={person}
                onChange={(e) => {
                  setPerson(e.target.value);
                  setPage(1);
                }}
              >
                <option value={SHOW_ALL_PERSON_ALL}>All people</option>
                {collected.personOptions.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
                <option value={SHOW_ALL_PERSON_EVERYONE}>Everyone</option>
                <option value={SHOW_ALL_PERSON_UNASSIGNED}>Unassigned</option>
              </select>
            </label>
            <label className="field-inline">
              Sort by{" "}
              <select
                aria-label="Sort items"
                value={sortBy}
                onChange={(e) => {
                  setSortBy(e.target.value as ShowAllSort);
                  setPage(1);
                }}
              >
                <option value="default">Default order</option>
                <option value="tag">Tag</option>
                <option value="date">Date</option>
                <option value="meeting">Meeting</option>
              </select>
            </label>
          </div>

          {collected.sections.length > 0 && (
            <div className="show-all-chip-group" role="group" aria-label="Filter by section">
              <span className="show-all-filter-label">Sections</span>
              <button
                type="button"
                className={
                  effectiveSections.length === 0 ? "filter-chip filter-chip-active" : "filter-chip"
                }
                aria-pressed={effectiveSections.length === 0}
                onClick={() => {
                  setSelectedSections([]);
                  setPage(1);
                }}
              >
                All sections
              </button>
              {collected.sections.map((sec) => {
                const active = effectiveSections.includes(sec.key);
                return (
                  <button
                    key={sec.key}
                    type="button"
                    className={active ? "filter-chip filter-chip-active" : "filter-chip"}
                    aria-pressed={active}
                    onClick={() => toggleSection(sec.key)}
                  >
                    {sec.title} ({sec.count})
                  </button>
                );
              })}
            </div>
          )}

          <div className="show-all-filter-row">
            <div className="show-all-chip-group" role="group" aria-label="Filter by tag">
              <span className="show-all-filter-label">Tags</span>
              {ITEM_TYPES.map((tag) => {
                const active = selectedTags.includes(tag);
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
                    onClick={() => toggleTag(tag)}
                  >
                    {ITEM_TYPE_LABELS[tag]}
                  </button>
                );
              })}
            </div>

            <div className="show-all-chip-group" role="group" aria-label="Filter by task status">
              <span className="show-all-filter-label">Tasks</span>
              {(
                [
                  { value: "all", label: "All" },
                  { value: "open", label: "Open" },
                  { value: "done", label: "Done" },
                ] as const
              ).map((opt) => {
                const active = status === opt.value;
                return (
                  <button
                    key={opt.value}
                    type="button"
                    className={active ? "filter-chip filter-chip-active" : "filter-chip"}
                    aria-pressed={active}
                    onClick={() => {
                      setStatus(opt.value);
                      setPage(1);
                    }}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>

            {hasActiveFilters && (
              <button type="button" className="btn btn-small btn-ghost" onClick={clearFilters}>
                Clear filters
              </button>
            )}
          </div>

          {exportOpen && (
            <div className="all-items-export" role="region" aria-label="Export to Excel">
              <div className="all-items-export-block">
                <div className="all-items-export-head">
                  <span className="show-all-filter-label">Sections to export</span>
                  <div className="all-items-scope-actions">
                    <button
                      type="button"
                      className="btn btn-small btn-ghost"
                      disabled={effectiveExportSections.length === collected.sections.length}
                      onClick={() => {
                        setExportSectionKeys(collected.sections.map((s) => s.key));
                        setExportError(null);
                      }}
                    >
                      Select all
                    </button>
                    <button
                      type="button"
                      className="btn btn-small btn-ghost"
                      disabled={effectiveExportSections.length === 0}
                      onClick={() => {
                        setExportSectionKeys([]);
                        setExportError(null);
                      }}
                    >
                      Clear all
                    </button>
                  </div>
                </div>
                <div className="all-items-export-grid">
                  {collected.sections.map((sec) => {
                    const checked = effectiveExportSections.includes(sec.key);
                    return (
                      <label key={sec.key} className="all-items-check">
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={(e) => {
                            const next = e.target.checked
                              ? [...effectiveExportSections, sec.key]
                              : effectiveExportSections.filter((k) => k !== sec.key);
                            setExportSectionKeys(next);
                            setExportError(null);
                          }}
                        />
                        <span>
                          {sec.title} ({sec.count})
                        </span>
                      </label>
                    );
                  })}
                </div>
              </div>

              <div className="all-items-export-options">
                <label className="all-items-check">
                  <input
                    type="checkbox"
                    checked={exportApplyFilters}
                    onChange={(e) => setExportApplyFilters(e.target.checked)}
                  />
                  <span>Apply current filters</span>
                </label>
              </div>

              <div className="all-items-export-footer">
                <button
                  type="button"
                  className="btn btn-small btn-record"
                  disabled={exporting || effectiveExportSections.length === 0}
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

        {selectedMeetingIds.length === 0 ? (
          <p className="empty">
            No meetings selected. Choose one or more meetings above to view items.
          </p>
        ) : pager.total === 0 ? (
          <p className="empty">No items match the current filters.</p>
        ) : (
          <ul className="items all-items-list" aria-label="All matching items">
            {pager.pageItems.map((entry) => {
              const { item } = entry;
              const isTask = item.type === "task";
              const isDone = isTask && doneEntryKeys.has(entry.key);
              const pending = pendingTaskKeys.has(entry.key);
              const peopleLabel = formatItemPeople(item, collected.people);
              const speakerLabel = item.source
                ? formatSourceSpeaker(item.source.speaker, {
                    speakerMap: entry.isCurrentMeeting ? speakerMap : undefined,
                    track: item.source.track,
                  })
                : "";
              return (
                <li
                  key={entry.key}
                  className={isDone ? "item item-done all-items-row" : "item all-items-row"}
                >
                  <div className="all-items-row-head">
                    <span className={`badge badge-type-${item.type}`}>
                      {ITEM_TYPE_LABELS[item.type]}
                    </span>
                    {isTask && (
                      <span className={`badge ${isDone ? "badge-job-done" : "badge-job-running"}`}>
                        {isDone ? "Done" : "Open"}
                      </span>
                    )}
                    <span className="chip all-items-section-chip">{entry.sectionTitle}</span>
                    {!entry.isCurrentMeeting && (
                      <span
                        className="chip all-items-meeting-chip"
                        data-meeting-origin={entry.meetingId}
                      >
                        {entry.meetingTitle}
                        {entry.meetingDate ? ` · ${entry.meetingDate}` : ""}
                      </span>
                    )}
                    {isTask && (
                      <button
                        type="button"
                        className={`btn btn-small task-status-toggle ${isDone ? "btn-ghost" : ""}`}
                        style={{ marginLeft: "auto" }}
                        aria-label={
                          isDone ? `Mark "${item.text}" as open` : `Mark "${item.text}" as done`
                        }
                        disabled={pending || !(entry.cycleId || cycleId)}
                        onClick={() => void toggleEntryTaskDone(entry, !isDone)}
                      >
                        {isDone ? "Reopen" : "Mark done"}
                      </button>
                    )}
                  </div>

                  <p className="item-text all-items-text">{item.text}</p>

                  {isTask && (
                    <div className="item-actions">
                      <TaskDetails
                        task={item.text}
                        details={item.details}
                        editable={
                          entry.isCurrentMeeting
                            ? !(sending || view.locked)
                            : !loadedDrafts[entry.meetingId]?.locked
                        }
                        onSave={(details) => saveDetails(entry, details)}
                      />
                    </div>
                  )}

                  {(peopleLabel || item.due || item.source) && (
                    <div className="all-items-meta">
                      {peopleLabel && <span>{peopleLabel}</span>}
                      {item.due && <span>Due: {item.due}</span>}
                      {item.source && (
                        <span>
                          {speakerLabel} · {formatClock(item.source.tStartMs)}
                        </span>
                      )}
                      {entry.isCurrentMeeting && item.source && view.transcriptPresent && (
                        <button
                          type="button"
                          className="btn btn-small btn-ghost"
                          onClick={() => onOpenTranscript(item.source!.tStartMs)}
                        >
                          Jump to transcript
                        </button>
                      )}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </Modal>
  );
}
