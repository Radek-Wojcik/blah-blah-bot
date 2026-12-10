import type {
  CertaintyLevel,
  Draft,
  DraftItem,
  DraftSection,
  ItemType,
  ReportMode,
} from "./ipc/types";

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

export type ShowAllSort = "default" | "tag" | "date" | "meeting";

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

function meetingKeyOf(item: DraftItem, draftDate: string): string {
  if (item.relatesTo) {
    const match = /^\d{4}-\d{2}-\d{2}/.exec(item.relatesTo.trim());
    if (match) return match[0];
  }
  return draftDate;
}

/**
 * Filters and sorts all items of a section (before pagination) for the "Show all" modal.
 * Search matches text, tag/type (singular & plural), due date, assignee, relatesTo, quote,
 * speaker, and meeting date/id.
 */
export function filterAndSortSectionItems(
  items: DraftItem[],
  opts: {
    query: string;
    sortBy: ShowAllSort;
    draftDate: string;
    meetingId: string;
    people: { id: string; name: string }[];
  },
): IndexedDraftItem[] {
  const peopleById = new Map(opts.people.map((p) => [p.id, p.name]));
  const needle = opts.query.trim().toLowerCase();

  let indexed: IndexedDraftItem[] = items.map((item, originalIndex) => ({
    item,
    originalIndex,
  }));

  if (needle.length > 0) {
    indexed = indexed.filter(({ item }) => {
      const assignedIds =
        item.assignees && item.assignees.length > 0
          ? item.assignees
          : item.assignee
            ? [item.assignee]
            : [];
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
