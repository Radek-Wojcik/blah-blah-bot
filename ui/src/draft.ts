import type {
  Briefing,
  BriefingTask,
  CertaintyLevel,
  Draft,
  DraftItem,
  DraftSection,
  ItemType,
  ReportMode,
} from "./ipc/types";
import { buildXlsx } from "./xlsx";

export const ITEM_TYPE_LABELS: Record<ItemType, string> = {
  task: "Task",
  decision: "Decision",
  topic: "Topic",
  note: "Note",
  idea: "Idea",
  budget: "Budget",
};

export const ITEM_TYPES = Object.keys(ITEM_TYPE_LABELS) as ItemType[];

/** `hh:mm:ss`, always with hours: the time of a quote in the meeting. */
export function formatClock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const p = (n: number) => String(n).padStart(2, "0");
  return `${p(Math.floor(total / 3600))}:${p(Math.floor((total % 3600) / 60))}:${p(total % 60)}`;
}

/** The due date as shown, or a short note when there is none. */
export function formatDue(due: string | null): string {
  return due === null ? "no due date" : due;
}

/** `YYYY-MM-DD` with a month 1 to 12 and a day 1 to 31, as the backend checks it. */
export function isIsoDate(s: string): boolean {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(s)) return false;
  const month = Number(s.slice(5, 7));
  const day = Number(s.slice(8, 10));
  return month >= 1 && month <= 12 && day >= 1 && day <= 31;
}

export interface CertaintyMark {
  /** `~` for a guess, `?` for an unknown value, empty for a stated one. */
  mark: "" | "~" | "?";
  /** The tooltip. */
  title: string;
}

/** The quiet marker next to an assignee or a due date the model was not sure about. */
export function certaintyMark(level: CertaintyLevel): CertaintyMark {
  if (level === "inferred") return { mark: "~", title: "inferred" };
  if (level === "unknown") return { mark: "?", title: "unknown" };
  return { mark: "", title: "" };
}

/** A quote that was not found in the transcript is marked; an item added by hand is not. */
export function isUnverified(item: DraftItem): boolean {
  return item.source !== null && !item.source.verified;
}

/** The match score of a quote as a whole percentage. */
export function matchPercent(match: number): string {
  return `${Math.round(Math.min(1, Math.max(0, match)) * 100)}%`;
}

export const MODE_LABELS: Record<ReportMode, string> = {
  fixed: "Fixed",
  template: "Template",
  auto: "Auto",
  "by-type": "By type",
};

// ----- columns ---------------------------------------------------------------------------

export interface DraftColumn {
  /** The section id; null for a built-in group of the fixed layout. */
  id: string | null;
  /** Key for React, unique among the columns. */
  key: string;
  /** The type of a built-in group of the fixed layout. */
  type?: ItemType;
  title: string;
  description: string;
  items: DraftItem[];
}

const BUILTIN: { type: ItemType; en: string; pl: string }[] = [
  { type: "decision", en: "Decisions", pl: "Decyzje" },
  { type: "task", en: "Tasks", pl: "Zadania" },
  { type: "topic", en: "Open topics", pl: "Otwarte tematy" },
  { type: "note", en: "Notes", pl: "Notatki" },
  { type: "idea", en: "Ideas", pl: "Pomysły" },
  { type: "budget", en: "Budgets", pl: "Budżety" },
];

/** The fixed layout groups items by type and has no sections to move between. */
export function usesSections(draft: Pick<Draft, "mode" | "sections">): boolean {
  return draft.mode !== "fixed" && draft.sections.length > 0;
}

/** The index of the section an item is shown in: unknown or missing ids go to the last one. */
export function sectionIndexOf(sections: DraftSection[], item: DraftItem): number {
  if (sections.length === 0) return -1;
  const found = sections.findIndex((s) => s.id === item.section);
  return found >= 0 ? found : sections.length - 1;
}

/**
 * What the draft editor lists, in the order of the report: the sections (every one, also an
 * empty one, so an item can be added or dropped into it) or, in the fixed layout, the built-in
 * groups by type (only the non-empty ones).
 */
export function buildColumns(draft: Draft): DraftColumn[] {
  if (!usesSections(draft)) {
    return BUILTIN.map((b) => ({
      id: null,
      key: `type:${b.type}`,
      type: b.type,
      title: draft.language === "pl" ? b.pl : b.en,
      description: "",
      items: draft.items.filter((i) => i.type === b.type),
    })).filter((c) => c.items.length > 0);
  }
  const columns: DraftColumn[] = draft.sections.map((s) => ({
    id: s.id,
    key: `section:${s.id}`,
    title: s.title,
    description: s.description,
    items: [],
  }));
  for (const item of draft.items) columns[sectionIndexOf(draft.sections, item)].items.push(item);
  return columns;
}

/** The sections an item can be moved to: every section but the one it is in. */
export function moveTargets(draft: Draft, item: DraftItem): DraftSection[] {
  if (!usesSections(draft)) return [];
  const at = sectionIndexOf(draft.sections, item);
  return draft.sections.filter((_, i) => i !== at);
}

export const SECTION_ITEM_LIMIT = 5;

/**
 * The item a dropped item goes in front of. The backend only accepts a neighbour that is in the
 * target section itself (an item without a section is shown in the last one but is not "in" it),
 * so any other target means "at the end".
 */
export function dropBefore(
  targetSectionId: string,
  over: DraftItem | null,
  moving: DraftItem,
): string | undefined {
  if (over === null || over.id === moving.id) return undefined;
  return over.section === targetSectionId ? over.id : undefined;
}

/**
 * Target arguments for moving an item one step up (`-1`) or down (`1`) within its section,
 * or `null` when the move is not possible (fixed layout or already at the boundary).
 */
export function reorderTarget(
  column: DraftColumn,
  itemIndex: number,
  delta: -1 | 1,
): { sectionId: string; beforeItemId: string | undefined } | null {
  if (column.id === null) return null;
  const to = itemIndex + delta;
  if (to < 0 || to >= column.items.length) return null;
  const moving = column.items[itemIndex];
  if (delta === -1) {
    return {
      sectionId: column.id,
      beforeItemId: dropBefore(column.id, column.items[itemIndex - 1], moving),
    };
  }
  const afterNext = column.items[itemIndex + 2] ?? null;
  return {
    sectionId: column.id,
    beforeItemId: dropBefore(column.id, afterNext, moving),
  };
}

// ----- editing the sections --------------------------------------------------------------

export function addSection(sections: DraftSection[], title: string): DraftSection[] {
  // An empty id asks the backend to make one from the title.
  return [...sections, { id: "", title: title.trim(), description: "" }];
}

export function renameSection(
  sections: DraftSection[],
  index: number,
  title: string,
): DraftSection[] {
  return sections.map((s, i) => (i === index ? { ...s, title } : s));
}

export function removeSection(sections: DraftSection[], index: number): DraftSection[] {
  return sections.filter((_, i) => i !== index);
}

/** Moves a section up (`-1`) or down (`1`); at the ends nothing changes. */
export function moveSection(
  sections: DraftSection[],
  index: number,
  delta: -1 | 1,
): DraftSection[] {
  const to = index + delta;
  if (to < 0 || to >= sections.length) return sections;
  const next = [...sections];
  [next[index], next[to]] = [next[to], next[index]];
  return next;
}

/** Why the sections cannot be saved, or null. */
export function sectionsError(sections: DraftSection[]): string | null {
  if (sections.some((s) => s.title.trim() === "")) return "Every section needs a title.";
  const titles = sections.map((s) => s.title.trim().toLowerCase());
  if (new Set(titles).size !== titles.length) return "Two sections have the same title.";
  return null;
}

/** The number of items that would lose their section if `sections` replaced the current ones. */
export function orphanedItems(draft: Draft, sections: DraftSection[]): number {
  const ids = new Set(sections.map((s) => s.id));
  return draft.items.filter((i) => i.section !== null && !ids.has(i.section)).length;
}

/** The layout a draft has, in words: `Auto`, `Template: budget-review`, `By type: budget`. */
export function describeLayout(draft: Draft): string {
  const label = MODE_LABELS[draft.mode];
  if (draft.mode === "template" && draft.template) return `${label}: ${draft.template}`;
  if (draft.mode === "by-type" && draft.meetingType) return `${label}: ${draft.meetingType}`;
  return label;
}

// ----- "Show all" section modal filtering, sorting, and pagination -----------------------

export const SHOW_ALL_PAGE_SIZE = 50;
export const MEETINGS_DROPDOWN_CHUNK_SIZE = 40;

export type ShowAllSort = "default" | "tag" | "date" | "meeting";

export type ShowAllStatusFilter = "all" | "open" | "done";

export const SHOW_ALL_PERSON_ALL = "";
export const SHOW_ALL_PERSON_EVERYONE = "__everyone__";
export const SHOW_ALL_PERSON_UNASSIGNED = "__unassigned__";

export interface ShowAllPersonOption {
  value: string;
  label: string;
}

export interface IndexedDraftItem {
  item: DraftItem;
  /** Position in the section's original `items` array (used for reordering). */
  originalIndex: number;
}

const ITEM_TYPE_PLURALS: Record<ItemType, string> = {
  task: "tasks",
  decision: "decisions",
  topic: "topics",
  note: "notes",
  idea: "ideas",
  budget: "budgets",
};

/** The briefing task key for a draft task item. */
export function draftTaskKey(meetingId: string, itemId: string): string {
  return `draft:${meetingId}/${itemId}`;
}

/**
 * Extracts the draft item id referenced by a briefing task for `meetingId`, matching
 * `draft:<meetingId>/<itemId>` in `task.id` or `task.keys` first, then `<draftDate>/<itemId>`
 * for legacy/mock entries without `keys`.
 */
export function itemIdForMeetingTask(
  task: Pick<BriefingTask, "id" | "source" | "keys">,
  meetingId: string,
  draftDate: string,
): string | null {
  const draftPrefix = `draft:${meetingId}/`;
  if (task.id.startsWith(draftPrefix)) {
    return task.id.slice(draftPrefix.length);
  }
  if (task.keys) {
    for (const key of task.keys) {
      if (key.startsWith(draftPrefix)) {
        return key.slice(draftPrefix.length);
      }
    }
  }
  // A task that carries a `draft:` key of another meeting is unambiguously not this one's:
  // two meetings of the same day share the date prefix of their folder.
  const namesOtherMeeting = task.keys?.some((key) => key.startsWith("draft:")) ?? false;
  if (
    !namesOtherMeeting &&
    task.source === "meeting" &&
    draftDate &&
    task.id.startsWith(`${draftDate}/`)
  ) {
    const slash = task.id.lastIndexOf("/");
    if (slash >= 0 && slash + 1 < task.id.length) {
      return task.id.slice(slash + 1);
    }
  }
  return null;
}

/**
 * Extracts the set of draft item ids that are marked done in the cycle briefing
 * (matching `draft:<meetingId>/<itemId>` on `id` or `keys`, including GitHub-linked issues,
 * or a published report task `<date>/<itemId>`).
 */
export function doneItemIdsFromBriefing(
  briefing: Pick<Briefing, "done"> | null,
  meetingId: string,
  draftDate: string,
): Set<string> {
  const done = new Set<string>();
  if (!briefing) return done;
  for (const task of briefing.done) {
    const itemId = itemIdForMeetingTask(task, meetingId, draftDate);
    if (itemId) done.add(itemId);
  }
  return done;
}

/**
 * Resolves the canonical briefing task key (e.g. `#12`, `2026-12-10/i1`, or `draft:<m>/<id>`)
 * for an item of the current meeting so toggling done reuses the same key (and GitHub sync)
 * as the project panel. Falls back to `draft:<meetingId>/<itemId>`.
 */
export function briefingTaskKeyForItem(
  briefing: Pick<Briefing, "groups" | "done"> | null,
  meetingId: string,
  itemId: string,
  draftDate: string,
): string {
  if (briefing) {
    for (const group of briefing.groups) {
      for (const task of group.tasks) {
        if (itemIdForMeetingTask(task, meetingId, draftDate) === itemId) {
          return task.id;
        }
      }
    }
    for (const task of briefing.done) {
      if (itemIdForMeetingTask(task, meetingId, draftDate) === itemId) {
        return task.id;
      }
    }
  }
  return draftTaskKey(meetingId, itemId);
}

export interface ProjectBriefingTaskEntry {
  task: BriefingTask;
  assignee: string;
  participantId: string | null;
  done: boolean;
}

/**
 * Collects, filters, and sorts all open and done tasks from a project's `Briefing` for the
 * "All project meetings" scope of the meeting's "Show all" tasks dialog.
 */
export function filterAndSortProjectTasks(
  briefing: Pick<Briefing, "groups" | "done"> | null,
  options: {
    query: string;
    sortBy: ShowAllSort;
    person?: string;
    status?: ShowAllStatusFilter;
    /** Local state that is newer than the briefing (a click whose effect is still syncing). */
    doneOverrides?: Readonly<Record<string, boolean>>;
  },
): ProjectBriefingTaskEntry[] {
  if (!briefing) return [];
  const overrides = options.doneOverrides ?? {};
  const all: ProjectBriefingTaskEntry[] = [];
  for (const g of briefing.groups) {
    for (const task of g.tasks) {
      all.push({
        task,
        assignee: g.name,
        participantId: g.participantId,
        done: overrides[task.id] ?? false,
      });
    }
  }
  for (const task of briefing.done) {
    all.push({
      task,
      assignee: "Completed",
      participantId: null,
      done: overrides[task.id] ?? true,
    });
  }

  const needle = options.query.trim().toLowerCase();
  const person = options.person ?? SHOW_ALL_PERSON_ALL;
  const status = options.status ?? "all";

  const filtered = all.filter((entry) => {
    if (status === "open" && entry.done) return false;
    if (status === "done" && !entry.done) return false;

    // A done task carries no owner in the briefing, and "Everyone" means nothing for a task
    // of another meeting: the person filter narrows the open tasks only.
    if (person !== SHOW_ALL_PERSON_ALL && person !== SHOW_ALL_PERSON_EVERYONE && !entry.done) {
      if (person === SHOW_ALL_PERSON_UNASSIGNED) {
        if (entry.assignee.toLowerCase() !== "unassigned") return false;
      } else if (person.startsWith("name:")) {
        if (entry.assignee.toLowerCase() !== person.slice(5)) return false;
      } else if (
        entry.participantId !== person &&
        entry.assignee.toLowerCase() !== person.toLowerCase()
      ) {
        return false;
      }
    }

    if (needle) {
      const hay = [
        entry.task.text,
        entry.assignee,
        entry.task.due ?? "",
        entry.task.meeting ?? "",
        entry.task.issue !== null ? `#${entry.task.issue}` : "",
        entry.task.closedByMeeting ?? "",
        entry.done ? "done completed" : "open",
      ]
        .join(" ")
        .toLowerCase();
      if (!hay.includes(needle)) return false;
    }

    return true;
  });

  if (options.sortBy === "date") {
    filtered.sort((a, b) => {
      const da = a.task.due ?? "";
      const db = b.task.due ?? "";
      if (da === db) return a.task.text.localeCompare(b.task.text);
      if (!da) return 1;
      if (!db) return -1;
      return da.localeCompare(db);
    });
  } else if (options.sortBy === "meeting") {
    filtered.sort((a, b) => {
      const ma = a.task.meeting ?? "";
      const mb = b.task.meeting ?? "";
      if (ma === mb) return a.task.text.localeCompare(b.task.text);
      if (!ma) return 1;
      if (!mb) return -1;
      return mb.localeCompare(ma);
    });
  } else {
    // Default: open tasks first (overdue, earliest due, text), then done tasks.
    filtered.sort((a, b) => {
      if (a.done !== b.done) return a.done ? 1 : -1;
      if (!a.done) {
        if (a.task.overdue !== b.task.overdue) return a.task.overdue ? -1 : 1;
        if (a.task.due !== b.task.due) {
          if (a.task.due === null) return 1;
          if (b.task.due === null) return -1;
          return a.task.due.localeCompare(b.task.due);
        }
      }
      return a.task.text.localeCompare(b.task.text);
    });
  }

  return filtered;
}

/** The people of the open tasks of a project briefing, for the person filter. */
export function collectProjectPersonOptions(
  briefing: Pick<Briefing, "groups"> | null,
): ShowAllPersonOption[] {
  const opts: ShowAllPersonOption[] = [];
  for (const g of briefing?.groups ?? []) {
    if (g.kind === "unassigned") continue;
    if (g.kind === "participant" && g.participantId) {
      opts.push({ value: g.participantId, label: g.name });
    } else {
      opts.push({ value: `name:${g.name.trim().toLowerCase()}`, label: g.name });
    }
  }
  return opts;
}

function assignedIdsOf(item: DraftItem): string[] {
  if (item.assignees && item.assignees.length > 0) return item.assignees;
  return item.assignee ? [item.assignee] : [];
}

/** Human-readable person list for an item (used in filters and Excel export). */
export function formatItemPeople(item: DraftItem, people: { id: string; name: string }[]): string {
  if (item.assignEveryone) return "Everyone";
  const peopleById = new Map(people.map((p) => [p.id, p.name]));
  const ids = assignedIdsOf(item);
  if (ids.length > 0) {
    return ids.map((id) => peopleById.get(id) ?? id).join(", ");
  }
  if (item.assigneeName && item.assigneeName.trim() !== "") {
    return item.assigneeName.trim();
  }
  return "";
}

/** Builds the person filter options from known participants plus any spoken-only names in `items`. */
export function collectPersonOptions(
  items: DraftItem[],
  people: { id: string; name: string }[],
): ShowAllPersonOption[] {
  const opts: ShowAllPersonOption[] = people.map((p) => ({ value: p.id, label: p.name }));
  const knownNames = new Set(people.map((p) => p.name.trim().toLowerCase()));
  const spokenAdded = new Set<string>();
  for (const item of items) {
    const raw = item.assigneeName?.trim() ?? "";
    if (!raw) continue;
    const key = raw.toLowerCase();
    if (knownNames.has(key) || spokenAdded.has(key)) continue;
    spokenAdded.add(key);
    opts.push({ value: `name:${key}`, label: raw });
  }
  return opts;
}

function meetingKeyOf(item: DraftItem, draftDate: string): string {
  if (item.relatesTo) {
    const match = /^\d{4}-\d{2}-\d{2}/.exec(item.relatesTo.trim());
    if (match) return match[0];
  }
  return draftDate;
}

export interface ShowAllFilterOptions {
  query: string;
  sortBy: ShowAllSort;
  draftDate: string;
  meetingId: string;
  people: { id: string; name: string }[];
  /** Multi-select tag filter; empty or omitted means all tags. */
  tags?: readonly ItemType[];
  /** Person filter: `""` (all), participant id, `"__everyone__"`, `"__unassigned__"`, or `"name:<lower>"`. */
  person?: string;
  /** Task status filter: `"all"`, `"open"`, or `"done"`. */
  status?: ShowAllStatusFilter;
  /** Draft item ids currently marked done. */
  doneItemIds?: ReadonlySet<string>;
}

/**
 * Filters and sorts all items of a section (before pagination) for the "Show all" modal.
 * Search matches text, tag/type (singular & plural), due date, assignee, relatesTo, quote,
 * speaker, and meeting date/id.
 */
export function filterAndSortSectionItems(
  items: DraftItem[],
  opts: ShowAllFilterOptions,
): IndexedDraftItem[] {
  const peopleById = new Map(opts.people.map((p) => [p.id, p.name]));
  const needle = opts.query.trim().toLowerCase();
  const tagSet = opts.tags && opts.tags.length > 0 ? new Set(opts.tags) : null;
  const personFilter = opts.person ?? SHOW_ALL_PERSON_ALL;
  const statusFilter = opts.status ?? "all";
  const doneSet = opts.doneItemIds;

  let indexed: IndexedDraftItem[] = items.map((item, originalIndex) => ({
    item,
    originalIndex,
  }));

  if (tagSet) {
    indexed = indexed.filter(({ item }) => tagSet.has(item.type));
  }

  if (personFilter !== SHOW_ALL_PERSON_ALL) {
    const personName = peopleById.get(personFilter)?.trim().toLowerCase();
    indexed = indexed.filter(({ item }) => {
      const assignedIds = assignedIdsOf(item);
      const spoken = item.assigneeName?.trim().toLowerCase() ?? "";
      if (personFilter === SHOW_ALL_PERSON_EVERYONE) {
        return Boolean(item.assignEveryone);
      }
      if (personFilter === SHOW_ALL_PERSON_UNASSIGNED) {
        return !item.assignEveryone && assignedIds.length === 0 && spoken === "";
      }
      if (personFilter.startsWith("name:")) {
        return spoken === personFilter.slice("name:".length);
      }
      return (
        Boolean(item.assignEveryone) ||
        assignedIds.includes(personFilter) ||
        (personName !== undefined && spoken === personName)
      );
    });
  }

  if (statusFilter !== "all") {
    indexed = indexed.filter(({ item }) => {
      if (item.type !== "task") return false;
      const isDone = Boolean(doneSet?.has(item.id));
      return statusFilter === "done" ? isDone : !isDone;
    });
  }

  if (needle.length > 0) {
    indexed = indexed.filter(({ item }) => {
      const assignedIds = assignedIdsOf(item);
      const assigneeNames = assignedIds.map((id) => peopleById.get(id) ?? id).join(" ");
      const haystack = [
        item.text,
        item.type,
        ITEM_TYPE_LABELS[item.type],
        ITEM_TYPE_PLURALS[item.type],
        item.due ?? "",
        item.relatesTo ?? "",
        assigneeNames,
        item.assigneeName ?? "",
        item.assignEveryone ? "everyone" : "",
        item.source?.quote ?? "",
        item.source?.speaker ?? "",
        opts.draftDate,
        opts.meetingId,
      ]
        .join(" ")
        .toLowerCase();
      return haystack.includes(needle);
    });
  }

  if (opts.sortBy === "default") {
    return indexed;
  }

  return [...indexed].sort((a, b) => {
    if (opts.sortBy === "tag") {
      const cmp = ITEM_TYPE_LABELS[a.item.type].localeCompare(ITEM_TYPE_LABELS[b.item.type]);
      return cmp !== 0 ? cmp : a.originalIndex - b.originalIndex;
    }
    if (opts.sortBy === "date") {
      const da = a.item.due;
      const db = b.item.due;
      if (da !== db) {
        if (da === null) return 1;
        if (db === null) return -1;
        const cmp = da.localeCompare(db);
        if (cmp !== 0) return cmp;
      }
      const ta = a.item.source?.tStartMs ?? Number.MAX_SAFE_INTEGER;
      const tb = b.item.source?.tStartMs ?? Number.MAX_SAFE_INTEGER;
      if (ta !== tb) return ta - tb;
      return a.originalIndex - b.originalIndex;
    }
    // sortBy === "meeting"
    const ma = meetingKeyOf(a.item, opts.draftDate);
    const mb = meetingKeyOf(b.item, opts.draftDate);
    const cmp = ma.localeCompare(mb);
    if (cmp !== 0) return cmp;
    const ta = a.item.source?.tStartMs ?? Number.MAX_SAFE_INTEGER;
    const tb = b.item.source?.tStartMs ?? Number.MAX_SAFE_INTEGER;
    if (ta !== tb) return ta - tb;
    return a.originalIndex - b.originalIndex;
  });
}

// ----- Excel (.xlsx) export of Show all sections -----------------------------------------

export const EXPORT_COLUMNS = [
  "Section",
  "Text",
  "Tags",
  "Person(s)",
  "Status",
  "Meeting",
  "Date",
] as const;

export interface DraftExportOptions {
  columns: readonly DraftColumn[];
  meetingTitle: string;
  draftDate: string;
  meetingId: string;
  people: { id: string; name: string }[];
  doneItemIds?: ReadonlySet<string>;
  filter?: {
    query?: string;
    tags?: readonly ItemType[];
    person?: string;
    status?: ShowAllStatusFilter;
    sortBy?: ShowAllSort;
  };
}

/** Builds tabular export rows with columns: Section, Text, Tags, Person(s), Status, Meeting, Date. */
export function buildDraftExportRows(opts: DraftExportOptions): string[][] {
  const meetingLabel = opts.meetingTitle.trim() || opts.meetingId;
  const rows: string[][] = [];
  for (const col of opts.columns) {
    const entries = opts.filter
      ? filterAndSortSectionItems(col.items, {
          query: opts.filter.query ?? "",
          sortBy: opts.filter.sortBy ?? "default",
          draftDate: opts.draftDate,
          meetingId: opts.meetingId,
          people: opts.people,
          tags: opts.filter.tags,
          person: opts.filter.person,
          status: opts.filter.status,
          doneItemIds: opts.doneItemIds,
        })
      : col.items.map((item, originalIndex) => ({ item, originalIndex }));

    for (const { item } of entries) {
      const status = item.type === "task" ? (opts.doneItemIds?.has(item.id) ? "Done" : "Open") : "";
      const date = item.due ?? opts.draftDate;
      rows.push([
        col.title,
        item.text,
        ITEM_TYPE_LABELS[item.type],
        formatItemPeople(item, opts.people),
        status,
        meetingLabel,
        date,
      ]);
    }
  }
  return rows;
}

/** Builds a real `.xlsx` workbook for the selected sections and optional active filters. */
export function buildDraftExportXlsx(opts: DraftExportOptions): Uint8Array {
  const rows = buildDraftExportRows(opts);
  const sheetName = opts.columns.length === 1 ? opts.columns[0].title : "Meeting items";
  return buildXlsx({
    sheetName,
    headers: EXPORT_COLUMNS,
    rows,
  });
}

// ----- Combined "Browse all items" multi-meeting builders --------------------------------

/** Formats a Unix timestamp in milliseconds as an ISO `YYYY-MM-DD` date string (UTC). */
export function isoDateFromUnixMs(ms: number): string {
  if (!Number.isFinite(ms)) return "";
  return new Date(ms).toISOString().slice(0, 10);
}

/** Unique key for a draft item across multiple meetings. */
export function browseEntryKey(meetingId: string, itemId: string): string {
  return `${meetingId}:${itemId}`;
}

export interface AllItemsMeetingSource {
  meetingId: string;
  meetingTitle: string;
  meetingDate: string;
  cycleId: string;
  isCurrent: boolean;
  draft: Draft;
  people: { id: string; name: string }[];
}

export interface BrowseItemEntry {
  key: string;
  item: DraftItem;
  meetingId: string;
  meetingTitle: string;
  meetingDate: string;
  cycleId: string;
  isCurrentMeeting: boolean;
  /** Normalized section key (lowercased title) for cross-meeting section filtering. */
  sectionKey: string;
  sectionTitle: string;
  /** Stable ordering index within the collected entries. */
  order: number;
}

export interface BrowseSectionOption {
  key: string;
  title: string;
  count: number;
}

export interface CollectedBrowseData {
  entries: BrowseItemEntry[];
  sections: BrowseSectionOption[];
  people: { id: string; name: string }[];
  personOptions: ShowAllPersonOption[];
}

/**
 * Flattens all sections and items across the given meetings using `buildColumns`, merging
 * section titles and participant lists for the combined "Browse all items" panel.
 */
export function collectBrowseItems(sources: readonly AllItemsMeetingSource[]): CollectedBrowseData {
  const entries: BrowseItemEntry[] = [];
  const sectionMap = new Map<string, BrowseSectionOption>();
  const peopleMap = new Map<string, { id: string; name: string }>();

  for (const source of sources) {
    for (const person of source.people) {
      if (!peopleMap.has(person.id)) {
        peopleMap.set(person.id, person);
      }
    }
    const cols = buildColumns(source.draft);
    const meetingTitle = source.meetingTitle.trim() || source.meetingId;
    const meetingDate = source.meetingDate || source.draft.date;
    for (const col of cols) {
      const sectionKey = col.title.trim().toLowerCase() || col.key;
      const existing = sectionMap.get(sectionKey);
      if (existing) {
        existing.count += col.items.length;
      } else {
        sectionMap.set(sectionKey, {
          key: sectionKey,
          title: col.title,
          count: col.items.length,
        });
      }
      for (const item of col.items) {
        entries.push({
          key: browseEntryKey(source.meetingId, item.id),
          item,
          meetingId: source.meetingId,
          meetingTitle,
          meetingDate,
          cycleId: source.cycleId || source.draft.cycle,
          isCurrentMeeting: source.isCurrent,
          sectionKey,
          sectionTitle: col.title,
          order: entries.length,
        });
      }
    }
  }

  const people = [...peopleMap.values()];
  const personOptions = collectPersonOptions(
    entries.map((e) => e.item),
    people,
  );
  return {
    entries,
    sections: [...sectionMap.values()],
    people,
    personOptions,
  };
}

/** Collects done entry keys (`${meetingId}:${itemId}`) across all given meetings from a briefing. */
export function doneEntryKeysFromBriefing(
  briefing: Pick<Briefing, "done"> | null,
  sources: readonly Pick<AllItemsMeetingSource, "meetingId" | "meetingDate">[],
): Set<string> {
  const done = new Set<string>();
  if (!briefing) return done;
  for (const source of sources) {
    const ids = doneItemIdsFromBriefing(briefing, source.meetingId, source.meetingDate);
    for (const id of ids) {
      done.add(browseEntryKey(source.meetingId, id));
    }
  }
  return done;
}

export interface BrowseFilterOptions {
  /** Selected meeting ids; when omitted, all entries pass. */
  meetingIds?: ReadonlySet<string>;
  /** Selected section keys; empty or omitted means all sections. */
  sections?: readonly string[];
  /** Multi-select tag filter; empty or omitted means all tags. */
  tags?: readonly ItemType[];
  /** Person filter: `""` (all), participant id, `"__everyone__"`, `"__unassigned__"`, or `"name:<lower>"`. */
  person?: string;
  /** Task status filter: `"all"`, `"open"`, or `"done"`. */
  status?: ShowAllStatusFilter;
  /** Free-text search query. */
  query: string;
  /** Sort order: `"default"`, `"tag"`, `"date"`, or `"meeting"`. */
  sortBy: ShowAllSort;
  /** Combined participants list for resolving assignee ids to names. */
  people: { id: string; name: string }[];
  /** Entry keys (`${meetingId}:${itemId}`) currently marked done. */
  doneEntryKeys?: ReadonlySet<string>;
}

/**
 * Filters and sorts items across sections and meetings for the combined "Browse all items" panel.
 */
export function filterAndSortBrowseItems(
  entries: readonly BrowseItemEntry[],
  opts: BrowseFilterOptions,
): BrowseItemEntry[] {
  const peopleById = new Map(opts.people.map((p) => [p.id, p.name]));
  const needle = opts.query.trim().toLowerCase();
  const sectionSet = opts.sections && opts.sections.length > 0 ? new Set(opts.sections) : null;
  const tagSet = opts.tags && opts.tags.length > 0 ? new Set(opts.tags) : null;
  const personFilter = opts.person ?? SHOW_ALL_PERSON_ALL;
  const statusFilter = opts.status ?? "all";
  const doneSet = opts.doneEntryKeys;

  let result = opts.meetingIds
    ? entries.filter((e) => opts.meetingIds!.has(e.meetingId))
    : [...entries];

  if (sectionSet) {
    result = result.filter((e) => sectionSet.has(e.sectionKey));
  }

  if (tagSet) {
    result = result.filter((e) => tagSet.has(e.item.type));
  }

  if (personFilter !== SHOW_ALL_PERSON_ALL) {
    const personName = peopleById.get(personFilter)?.trim().toLowerCase();
    result = result.filter(({ item }) => {
      const assignedIds = assignedIdsOf(item);
      const spoken = item.assigneeName?.trim().toLowerCase() ?? "";
      if (personFilter === SHOW_ALL_PERSON_EVERYONE) {
        return Boolean(item.assignEveryone);
      }
      if (personFilter === SHOW_ALL_PERSON_UNASSIGNED) {
        return !item.assignEveryone && assignedIds.length === 0 && spoken === "";
      }
      if (personFilter.startsWith("name:")) {
        return spoken === personFilter.slice("name:".length);
      }
      return (
        Boolean(item.assignEveryone) ||
        assignedIds.includes(personFilter) ||
        (personName !== undefined && spoken === personName)
      );
    });
  }

  if (statusFilter !== "all") {
    result = result.filter((entry) => {
      if (entry.item.type !== "task") return false;
      const isDone = Boolean(doneSet?.has(entry.key));
      return statusFilter === "done" ? isDone : !isDone;
    });
  }

  if (needle.length > 0) {
    result = result.filter((entry) => {
      const { item } = entry;
      const assignedIds = assignedIdsOf(item);
      const assigneeNames = assignedIds.map((id) => peopleById.get(id) ?? id).join(" ");
      const haystack = [
        item.text,
        item.type,
        ITEM_TYPE_LABELS[item.type],
        ITEM_TYPE_PLURALS[item.type],
        entry.sectionTitle,
        entry.meetingTitle,
        entry.meetingDate,
        entry.meetingId,
        item.due ?? "",
        item.relatesTo ?? "",
        assigneeNames,
        item.assigneeName ?? "",
        item.assignEveryone ? "everyone" : "",
        item.source?.quote ?? "",
        item.source?.speaker ?? "",
      ]
        .join(" ")
        .toLowerCase();
      return haystack.includes(needle);
    });
  }

  if (opts.sortBy === "default") {
    return result;
  }

  return [...result].sort((a, b) => {
    if (opts.sortBy === "tag") {
      const cmp = ITEM_TYPE_LABELS[a.item.type].localeCompare(ITEM_TYPE_LABELS[b.item.type]);
      return cmp !== 0 ? cmp : a.order - b.order;
    }
    if (opts.sortBy === "date") {
      const da = a.item.due;
      const db = b.item.due;
      if (da !== db) {
        if (da === null) return 1;
        if (db === null) return -1;
        const cmp = da.localeCompare(db);
        if (cmp !== 0) return cmp;
      }
      if (a.meetingDate !== b.meetingDate) {
        if (!a.meetingDate) return 1;
        if (!b.meetingDate) return -1;
        const cmp = a.meetingDate.localeCompare(b.meetingDate);
        if (cmp !== 0) return cmp;
      }
      const ta = a.item.source?.tStartMs ?? Number.MAX_SAFE_INTEGER;
      const tb = b.item.source?.tStartMs ?? Number.MAX_SAFE_INTEGER;
      if (ta !== tb) return ta - tb;
      return a.order - b.order;
    }
    // sortBy === "meeting": newest meeting first, then title, then original order within meeting.
    if (a.meetingDate !== b.meetingDate) {
      if (!a.meetingDate) return 1;
      if (!b.meetingDate) return -1;
      const cmp = b.meetingDate.localeCompare(a.meetingDate);
      if (cmp !== 0) return cmp;
    }
    const titleCmp = a.meetingTitle.localeCompare(b.meetingTitle);
    if (titleCmp !== 0) return titleCmp;
    const idCmp = a.meetingId.localeCompare(b.meetingId);
    if (idCmp !== 0) return idCmp;
    return a.order - b.order;
  });
}

export interface BrowseExportOptions {
  entries: readonly BrowseItemEntry[];
  sectionKeys: readonly string[];
  people: { id: string; name: string }[];
  doneEntryKeys?: ReadonlySet<string>;
  filter?: Omit<BrowseFilterOptions, "sections" | "people" | "doneEntryKeys">;
}

/** Builds tabular export rows across sections and meetings for Excel export. */
export function buildBrowseExportRows(opts: BrowseExportOptions): string[][] {
  const sectionSet = new Set(opts.sectionKeys);
  const inSections = opts.entries.filter((e) => sectionSet.has(e.sectionKey));
  const selected = opts.filter
    ? filterAndSortBrowseItems(inSections, {
        ...opts.filter,
        people: opts.people,
        doneEntryKeys: opts.doneEntryKeys,
      })
    : inSections;

  return selected.map((entry) => {
    const status =
      entry.item.type === "task" ? (opts.doneEntryKeys?.has(entry.key) ? "Done" : "Open") : "";
    const date = entry.item.due ?? entry.meetingDate;
    return [
      entry.sectionTitle,
      entry.item.text,
      ITEM_TYPE_LABELS[entry.item.type],
      formatItemPeople(entry.item, opts.people),
      status,
      entry.meetingTitle,
      date,
    ];
  });
}

/** Builds a real `.xlsx` workbook from combined multi-meeting browse entries. */
export function buildBrowseExportXlsx(opts: BrowseExportOptions): Uint8Array {
  const rows = buildBrowseExportRows(opts);
  const uniqueSections = new Set(
    opts.entries.filter((e) => opts.sectionKeys.includes(e.sectionKey)).map((e) => e.sectionTitle),
  );
  const sheetName = uniqueSections.size === 1 ? [...uniqueSections][0] : "Meeting items";
  return buildXlsx({
    sheetName,
    headers: EXPORT_COLUMNS,
    rows,
  });
}

/** Default `.xlsx` filename offered in the Save as dialog: `Tasks-<ProjectName>-<Date>.xlsx`. */
export function exportFileName(projectName: string | null | undefined, date: string): string {
  const cleaned = (projectName ?? "")
    .normalize("NFKC")
    .replace(/[^\p{L}\p{N}]+/gu, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60)
    .replace(/-+$/, "");
  const isoDate = /^\d{4}-\d{2}-\d{2}$/.test((date ?? "").trim()) ? date.trim() : "";
  return `${["Tasks", cleaned === "" ? "General" : cleaned, isoDate].filter((p) => p !== "").join("-")}.xlsx`;
}

export interface PageSlice<T> {
  pageItems: T[];
  page: number;
  totalPages: number;
  /** 1-based start index, or 0 when `total === 0`. */
  start: number;
  /** 1-based end index, or 0 when `total === 0`. */
  end: number;
  total: number;
}

/** Slices `items` into pages of `pageSize` (default 50), clamping `page` to `[1, totalPages]`. */
export function paginateItems<T>(
  items: T[],
  page: number,
  pageSize = SHOW_ALL_PAGE_SIZE,
): PageSlice<T> {
  const size = Math.max(1, pageSize);
  const total = items.length;
  const totalPages = Math.max(1, Math.ceil(total / size));
  const safePage = Math.min(Math.max(1, Math.floor(page)), totalPages);
  const offset = (safePage - 1) * size;
  const pageItems = items.slice(offset, offset + size);
  return {
    pageItems,
    page: safePage,
    totalPages,
    start: total === 0 ? 0 : offset + 1,
    end: offset + pageItems.length,
    total,
  };
}

export interface FormatSourceSpeakerOptions {
  /** Optional map of voice/participant IDs to display names. */
  speakerMap?: Record<string, string>;
  /** Optional track name used to look up unqualified diarization IDs in `speakerMap`. */
  track?: string;
}

/**
 * Formats a source speaker label for display. Resolves against `speakerMap` when provided,
 * normalizes raw diarization IDs (`SPEAKER_00` -> `Speaker_00`, `SPEAKER_1` -> `Speaker_01`,
 * `mic:SPEAKER_00` -> `mic:Speaker_00`) while keeping localized 1-based labels (`Speaker 1`)
 * and distinct track prefixes (`mic:SPEAKER_00` vs `sys:SPEAKER_00`) separate.
 */
export function formatSourceSpeaker(speaker: string, options?: FormatSourceSpeakerOptions): string {
  const trimmed = speaker.trim();
  let resolved = trimmed;
  const map = options?.speakerMap;
  if (map) {
    if (trimmed in map) {
      resolved = map[trimmed];
    } else if (!trimmed.includes(":") && options?.track) {
      const qualified = `${options.track}:${trimmed}`;
      if (qualified in map) {
        resolved = map[qualified];
      }
    }
  }
  const clean = resolved.trim();
  const match =
    /^(?:([A-Za-z0-9_-]+):\s*)?(speaker|mówca|mowca|participant|uczestnik)([\s_-]+)(\d+)$/i.exec(
      clean,
    );
  if (!match) return clean;
  const [, trackPrefix, , sep, digits] = match;
  // Keep 1-based localized space labels (e.g. "Speaker 1") separate from 0-based diarization IDs.
  if (!trackPrefix && sep.trim() === "" && !digits.startsWith("0")) {
    return clean;
  }
  const padded = String(Number(digits)).padStart(2, "0");
  return trackPrefix ? `${trackPrefix}:Speaker_${padded}` : `Speaker_${padded}`;
}
