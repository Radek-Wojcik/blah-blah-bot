import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import {
  type AllItemsMeetingSource,
  type BrowseItemEntry,
  ITEM_TYPES,
  ITEM_TYPE_LABELS,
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
}

/**
 * Combined search, filter, sort, and Excel export panel across all sections of the current
 * meeting and optionally any other meetings in the project.
 */
export function AllItemsPanel(props: AllItemsPanelProps) {
  const { meetingId, meetingTitle, view, speakerMap, onOpenTranscript, onError } = props;
  const backend = useBackend();
  const cycleId = view.draft.cycle;
  const currentTitle = meetingTitle.trim() || meetingId;
  const currentDate = view.draft.date;

  const [otherMeetings, setOtherMeetings] = useState<AvailableMeeting[]>([]);
  const [selectedMeetingIds, setSelectedMeetingIds] = useState<string[]>(() => [meetingId]);
  const [loadedDrafts, setLoadedDrafts] = useState<Record<string, DraftView>>({});
  const [failedDraftIds, setFailedDraftIds] = useState<ReadonlySet<string>>(() => new Set());
  const [meetingsError, setMeetingsError] = useState<string | null>(null);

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
  const inFlightTaskKeysRef = useRef<Set<string>>(new Set());
  const briefingRequestRef = useRef(0);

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
        (id) => id !== meetingId && !(id in loadedDrafts) && !failedDraftIds.has(id),
      ),
    [selectedMeetingIds, meetingId, loadedDrafts, failedDraftIds],
  );
  const loadingMeetings = missingMeetingIds.length > 0;

  useEffect(() => {
    if (missingMeetingIds.length === 0) return;

    let cancelled = false;
    void Promise.allSettled(
      missingMeetingIds.map(async (id) => ({ id, view: await backend.getDraft(id) })),
    ).then((results) => {
      if (cancelled) return;
      const added: Record<string, DraftView> = {};
      const failed: string[] = [];
      let firstError: string | null = null;
      for (let i = 0; i < results.length; i += 1) {
        const res = results[i];
        const id = missingMeetingIds[i];
        if (res.status === "fulfilled") {
          added[res.value.id] = res.value.view;
        } else {
          failed.push(id);
          if (!(isIpcError(res.reason) && res.reason.code === "no_draft") && !firstError) {
            firstError = errorMessage(res.reason);
          }
        }
      }
      if (Object.keys(added).length > 0) {
        setLoadedDrafts((prev) => ({ ...prev, ...added }));
      }
      if (failed.length > 0) {
        setFailedDraftIds((prev) => {
          const next = new Set(prev);
          for (const id of failed) next.add(id);
          return next;
        });
      }
      setMeetingsError(firstError);
    });

    return () => {
      cancelled = true;
    };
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

  const pager = useMemo(() => paginateItems(filtered, page), [filtered, page]);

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
          onError(errorMessage(e));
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

  const toggleMeeting = useCallback((id: string, checked: boolean) => {
    setSelectedMeetingIds((prev) => {
      if (checked) return prev.includes(id) ? prev : [...prev, id];
      return prev.filter((x) => x !== id);
    });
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

  const allMeetingsSelected =
    availableMeetings.length > 0 && selectedMeetingIds.length === availableMeetings.length;

  return (
    <section className="panel all-items-panel" aria-label="Browse all items">
      <div className="panel-body">
        <header className="all-items-header">
          <div className="all-items-title-group">
            <h3 className="sub-head tight">Browse all items</h3>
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
              <span className="show-all-filter-label">
                Meetings ({selectedMeetingIds.length} of {availableMeetings.length})
              </span>
              <div className="all-items-scope-actions">
                <button
                  type="button"
                  className="btn btn-small btn-ghost"
                  disabled={allMeetingsSelected}
                  onClick={() => {
                    setSelectedMeetingIds(availableMeetings.map((m) => m.id));
                    setPage(1);
                  }}
                >
                  Select all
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
            <div className="all-items-meeting-grid">
              {availableMeetings.map((m) => {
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
              })}
            </div>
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
                      <button
                        type="button"
                        className={`badge task-status-toggle ${
                          isDone ? "badge-job-done" : "badge-job-running"
                        }`}
                        aria-pressed={isDone}
                        aria-label={
                          isDone ? `Mark "${item.text}" as open` : `Mark "${item.text}" as done`
                        }
                        disabled={pending}
                        onClick={() => void toggleEntryTaskDone(entry, !isDone)}
                      >
                        {isDone ? "Done" : "Open"}
                      </button>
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
                  </div>

                  <p className="item-text all-items-text">{item.text}</p>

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

        {pager.total > 0 && pager.totalPages > 1 && (
          <nav className="pager all-items-pager" aria-label="Pages">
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
      </div>
    </section>
  );
}
