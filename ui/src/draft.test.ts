import { describe, expect, it } from "vitest";
import {
  collectProjectPersonOptions,
  EXPORT_COLUMNS,
  SECTION_ITEM_LIMIT,
  SHOW_ALL_PERSON_EVERYONE,
  SHOW_ALL_PERSON_UNASSIGNED,
  addSection,
  briefingTaskKeyForItem,
  browseEntryKey,
  buildBrowseExportRows,
  buildBrowseExportXlsx,
  buildColumns,
  buildDraftExportRows,
  buildDraftExportXlsx,
  certaintyMark,
  collectBrowseItems,
  collectPersonOptions,
  describeLayout,
  doneEntryKeysFromBriefing,
  doneItemIdsFromBriefing,
  dropBefore,
  exportFileName,
  filterAndSortBrowseItems,
  filterAndSortProjectTasks,
  filterAndSortSectionItems,
  formatClock,
  formatDue,
  formatSourceSpeaker,
  formatItemPeople,
  isIsoDate,
  isoDateFromUnixMs,
  isUnverified,
  matchPercent,
  moveSection,
  moveTargets,
  orphanedItems,
  paginateItems,
  removeSection,
  renameSection,
  reorderTarget,
  sectionIndexOf,
  sectionsError,
  usesSections,
} from "./draft";
import { demoDraft } from "./ipc/mock-draft";
import type { Briefing, Draft, DraftItem } from "./ipc/types";

const draft = (patch: Partial<Draft> = {}): Draft => ({ ...demoDraft("m5"), ...patch });
const item = (d: Draft, id: string): DraftItem => d.items.find((i) => i.id === id)!;

describe("times and dates", () => {
  it("formats the time of a quote as hh:mm:ss", () => {
    expect(formatClock(0)).toBe("00:00:00");
    expect(formatClock(41_000)).toBe("00:00:41");
    expect(formatClock(3_725_900)).toBe("01:02:05");
    expect(formatClock(-5)).toBe("00:00:00");
  });

  it("says so when there is no due date", () => {
    expect(formatDue("2026-11-20")).toBe("2026-11-20");
    expect(formatDue(null)).toBe("no due date");
  });

  it("accepts only whole ISO dates", () => {
    expect(isIsoDate("2026-11-20")).toBe(true);
    expect(isIsoDate("2026-13-01")).toBe(false);
    expect(isIsoDate("2026-11-32")).toBe(false);
    expect(isIsoDate("2026-1-2")).toBe(false);
    expect(isIsoDate("")).toBe(false);
  });

  it("shows the match score as a whole percentage", () => {
    expect(matchPercent(0.956)).toBe("96%");
    expect(matchPercent(1.4)).toBe("100%");
    expect(matchPercent(-1)).toBe("0%");
  });
});

describe("certainty markers", () => {
  it("marks an inferred value with ~ and an unknown one with ?, a stated one not at all", () => {
    expect(certaintyMark("inferred")).toEqual({ mark: "~", title: "inferred" });
    expect(certaintyMark("unknown")).toEqual({ mark: "?", title: "unknown" });
    expect(certaintyMark("stated").mark).toBe("");
  });

  it("marks only a quote that was looked for and not found", () => {
    const d = draft();
    expect(isUnverified(item(d, "i05"))).toBe(true);
    expect(isUnverified(item(d, "i01"))).toBe(false);
    // Added by hand: no source, so no marker.
    expect(isUnverified(item(d, "i12"))).toBe(false);
  });
});

describe("columns", () => {
  it("lists every section in order, items in the order of the draft", () => {
    const cols = buildColumns(draft());
    expect(cols.map((c) => c.title)).toEqual([
      "Thruster tests",
      "Ground segment",
      "Budget and procurement",
      "Follow-ups",
    ]);
    expect(cols[0].items.map((i) => i.id)).toEqual(["i01", "i02", "i11"]);
    expect(cols.reduce((n, c) => n + c.items.length, 0)).toBe(12);
  });

  it("shows an item without a section, or with an unknown one, in the last section", () => {
    const d = draft();
    item(d, "i01").section = null;
    item(d, "i02").section = "gone";
    const cols = buildColumns(d);
    expect(cols[3].items.map((i) => i.id)).toEqual(expect.arrayContaining(["i01", "i02"]));
    expect(sectionIndexOf(d.sections, item(d, "i01"))).toBe(3);
    expect(sectionIndexOf([], item(d, "i01"))).toBe(-1);
  });

  it("keeps an empty section, so an item can be dropped into it", () => {
    const d = draft({
      sections: [...draft().sections, { id: "later", title: "Later", description: "" }],
    });
    const cols = buildColumns(d);
    expect(cols[cols.length - 1].items).toEqual([]);
  });

  it("groups by type in the fixed layout, without the empty groups, in the report language", () => {
    const fixed = draft({ mode: "fixed" });
    expect(usesSections(fixed)).toBe(false);
    expect(buildColumns(fixed).map((c) => c.title)).toEqual([
      "Decisions",
      "Tasks",
      "Open topics",
      "Notes",
      "Ideas",
      "Budgets",
    ]);
    const pl = buildColumns(draft({ mode: "fixed", language: "pl" }));
    expect(pl[0].title).toBe("Decyzje");
    const only = draft({ mode: "fixed", items: draft().items.filter((i) => i.type === "task") });
    expect(buildColumns(only).map((c) => c.type)).toEqual(["task"]);
  });

  it("uses the built-in groups when a non-fixed draft has no sections", () => {
    expect(usesSections(draft({ sections: [] }))).toBe(false);
    expect(usesSections(draft({ mode: "template" }))).toBe(true);
  });
});

describe("moving items", () => {
  it("offers every section but the one the item is in", () => {
    const d = draft();
    expect(moveTargets(d, item(d, "i01")).map((s) => s.id)).toEqual([
      "ground-segment",
      "budget",
      "follow-ups",
    ]);
    // An item shown in the last section by default cannot be moved there.
    item(d, "i01").section = null;
    expect(moveTargets(d, item(d, "i01")).map((s) => s.id)).not.toContain("follow-ups");
  });

  it("offers no target in the fixed layout", () => {
    const d = draft({ mode: "fixed" });
    expect(moveTargets(d, item(d, "i01"))).toEqual([]);
  });

  it("drops in front of a neighbour only when it is in the target section", () => {
    const d = draft();
    const moving = item(d, "i01");
    expect(dropBefore("budget", item(d, "i04"), moving)).toBe("i04");
    expect(dropBefore("budget", item(d, "i03"), moving)).toBeUndefined();
    expect(dropBefore("budget", null, moving)).toBeUndefined();
    expect(dropBefore("thruster-tests", moving, moving)).toBeUndefined();
  });
});

describe("editing the sections", () => {
  const sections = draft().sections;

  it("adds a section with an empty id, so the backend makes one from the title", () => {
    const next = addSection(sections, "  Risks ");
    expect(next).toHaveLength(5);
    expect(next[4]).toEqual({ id: "", title: "Risks", description: "" });
  });

  it("renames without touching the id", () => {
    const next = renameSection(sections, 1, "Ground station");
    expect(next[1]).toMatchObject({ id: "ground-segment", title: "Ground station" });
    expect(sections[1].title).toBe("Ground segment");
  });

  it("removes and reorders", () => {
    expect(removeSection(sections, 0).map((s) => s.id)).toEqual([
      "ground-segment",
      "budget",
      "follow-ups",
    ]);
    expect(moveSection(sections, 2, -1).map((s) => s.id)).toEqual([
      "thruster-tests",
      "budget",
      "ground-segment",
      "follow-ups",
    ]);
    expect(moveSection(sections, 0, -1)).toBe(sections);
    expect(moveSection(sections, 3, 1)).toBe(sections);
  });

  it("refuses an empty or repeated title", () => {
    expect(sectionsError(sections)).toBeNull();
    expect(sectionsError(renameSection(sections, 0, "  "))).toMatch(/needs a title/);
    expect(sectionsError(renameSection(sections, 0, "FOLLOW-UPS"))).toMatch(/same title/);
  });

  it("counts the items that lose their section", () => {
    const d = draft();
    expect(orphanedItems(d, sections)).toBe(0);
    expect(orphanedItems(d, removeSection(sections, 2))).toBe(4);
  });
});

describe("describeLayout", () => {
  it("names the mode and what it uses", () => {
    expect(describeLayout(draft())).toBe("Auto");
    expect(describeLayout(draft({ mode: "template", template: "budget-review" }))).toBe(
      "Template: budget-review",
    );
    expect(describeLayout(draft({ mode: "by-type", meetingType: "budget" }))).toBe(
      "By type: budget",
    );
    expect(describeLayout(draft({ mode: "fixed" }))).toBe("Fixed");
  });
});

describe("reorderTarget", () => {
  it("computes the neighbour for moving up or down within a section", () => {
    const col = buildColumns(draft())[0];
    expect(col.id).toBe("thruster-tests");
    expect(col.items.length).toBeGreaterThanOrEqual(3);
    expect(reorderTarget(col, 0, -1)).toBeNull();
    expect(reorderTarget(col, col.items.length - 1, 1)).toBeNull();
    expect(reorderTarget(col, 1, -1)).toEqual({
      sectionId: "thruster-tests",
      beforeItemId: col.items[0].id,
    });
    expect(reorderTarget(col, 0, 1)).toEqual({
      sectionId: "thruster-tests",
      beforeItemId: col.items[2].id,
    });
    expect(reorderTarget(col, col.items.length - 2, 1)).toEqual({
      sectionId: "thruster-tests",
      beforeItemId: undefined,
    });
  });

  it("returns null in fixed mode and exposes SECTION_ITEM_LIMIT as 5", () => {
    const fixedCol = buildColumns(draft({ mode: "fixed" }))[0];
    expect(reorderTarget(fixedCol, 0, 1)).toBeNull();
    expect(SECTION_ITEM_LIMIT).toBe(5);
  });
});

describe("Show all filtering, sorting and pagination", () => {
  const opts = (query: string, sortBy: "default" | "tag" | "date" | "meeting") => ({
    query,
    sortBy,
    draftDate: "2026-11-13",
    meetingId: "m5",
    people: [],
  });

  it("finds items by tag and text across the whole list", () => {
    const d = draft();
    const all = d.items;
    const decisions = filterAndSortSectionItems(all, opts("decisions", "default"));
    expect(decisions.length).toBeGreaterThan(0);
    expect(decisions.every((x) => x.item.type === "decision")).toBe(true);
    expect(filterAndSortSectionItems(all, opts("", "default"))).toHaveLength(all.length);
    expect(filterAndSortSectionItems(all, opts("zzz-no-such-text", "default"))).toHaveLength(0);
  });

  it("sorts by tag label and keeps the original index", () => {
    const d = draft();
    const sorted = filterAndSortSectionItems(d.items, opts("", "tag"));
    const labels = sorted.map((x) => x.item.type);
    expect([...labels].sort()).toHaveLength(labels.length);
    for (const x of sorted) expect(d.items[x.originalIndex]).toBe(x.item);
  });

  it("paginates by 50 and clamps the page", () => {
    const items = Array.from({ length: 120 }, (_, i) => i);
    const p3 = paginateItems(items, 3);
    expect(p3.pageItems).toHaveLength(20);
    expect([p3.start, p3.end, p3.totalPages]).toEqual([101, 120, 3]);
    expect(paginateItems(items, 99).page).toBe(3);
    expect(paginateItems([], 1)).toMatchObject({ start: 0, end: 0, totalPages: 1 });
  });

  it("formats raw source speaker ids as friendly labels and resolves speakerMap", () => {
    // 0-based diarization IDs for 0, 1, 11 keep zero-padding.
    expect(formatSourceSpeaker("SPEAKER_0")).toBe("Speaker_00");
    expect(formatSourceSpeaker("SPEAKER_00")).toBe("Speaker_00");
    expect(formatSourceSpeaker("SPEAKER_1")).toBe("Speaker_01");
    expect(formatSourceSpeaker("SPEAKER_01")).toBe("Speaker_01");
    expect(formatSourceSpeaker("SPEAKER_11")).toBe("Speaker_11");
    expect(formatSourceSpeaker("SPEAKER_03")).toBe("Speaker_03");
    // Track prefixes stay distinct (do not collapse mic:SPEAKER_00 and sys:SPEAKER_00).
    expect(formatSourceSpeaker("mic:SPEAKER_00")).toBe("mic:Speaker_00");
    expect(formatSourceSpeaker("sys:SPEAKER_00")).toBe("sys:Speaker_00");
    expect(formatSourceSpeaker("mic: SPEAKER_00")).toBe("mic:Speaker_00");
    expect(formatSourceSpeaker("sys:speaker_12")).toBe("sys:Speaker_12");
    // Real names and 1-based localized labels are preserved verbatim.
    expect(formatSourceSpeaker("Alice Example")).toBe("Alice Example");
    expect(formatSourceSpeaker("Speaker 1")).toBe("Speaker 1");
    // Speaker map resolution (exact and track-qualified).
    const speakerMap = {
      "mic:SPEAKER_00": "Alice Example",
      "sys:SPEAKER_00": "Bob Example",
    };
    expect(formatSourceSpeaker("mic:SPEAKER_00", { speakerMap })).toBe("Alice Example");
    expect(formatSourceSpeaker("SPEAKER_00", { speakerMap, track: "sys" })).toBe("Bob Example");
  });

  it("filters by multiple tags, person, and open/done status simultaneously", () => {
    const people = [
      { id: "alice", name: "Alice" },
      { id: "bob", name: "Bob" },
    ];
    const base: DraftItem = {
      id: "i1",
      type: "task",
      text: "Ship feature",
      details: null,
      assignee: "alice",
      assignees: ["alice"],
      assigneeName: null,
      due: "2026-12-01",
      certainty: { assignee: "stated", due: "stated" },
      section: "s1",
      relatesTo: null,
      source: null,
      edited: false,
    };
    const items: DraftItem[] = [
      base,
      { ...base, id: "i2", text: "Review PR", assignee: "bob", assignees: ["bob"] },
      {
        ...base,
        id: "i3",
        type: "decision",
        text: "Use OOXML",
        assignee: null,
        assignees: [],
      },
      {
        ...base,
        id: "i4",
        type: "idea",
        text: "All-hands demo",
        assignee: null,
        assignees: [],
        assignEveryone: true,
      },
      {
        ...base,
        id: "i5",
        text: "Call vendor",
        assignee: null,
        assignees: [],
        assigneeName: "External Sam",
      },
    ];
    const doneItemIds = new Set(["i2"]);

    // Multi-select tags
    const multiTag = filterAndSortSectionItems(items, {
      query: "",
      sortBy: "default",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      tags: ["decision", "idea"],
    });
    expect(multiTag.map((x) => x.item.id)).toEqual(["i3", "i4"]);

    // Person filter includes direct assignment + assignEveryone
    const forAlice = filterAndSortSectionItems(items, {
      query: "",
      sortBy: "default",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      person: "alice",
    });
    expect(forAlice.map((x) => x.item.id)).toEqual(["i1", "i4"]);

    // Everyone / Unassigned / spoken-only
    const everyone = filterAndSortSectionItems(items, {
      query: "",
      sortBy: "default",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      person: SHOW_ALL_PERSON_EVERYONE,
    });
    expect(everyone.map((x) => x.item.id)).toEqual(["i4"]);

    const unassigned = filterAndSortSectionItems(items, {
      query: "",
      sortBy: "default",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      person: SHOW_ALL_PERSON_UNASSIGNED,
    });
    expect(unassigned.map((x) => x.item.id)).toEqual(["i3"]);

    const personOpts = collectPersonOptions(items, people);
    expect(personOpts).toEqual([
      { value: "alice", label: "Alice" },
      { value: "bob", label: "Bob" },
      { value: "name:external sam", label: "External Sam" },
    ]);
    const spoken = filterAndSortSectionItems(items, {
      query: "",
      sortBy: "default",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      person: "name:external sam",
    });
    expect(spoken.map((x) => x.item.id)).toEqual(["i5"]);

    // Open vs Done task status filter
    const openTasks = filterAndSortSectionItems(items, {
      query: "",
      sortBy: "default",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      status: "open",
      doneItemIds,
    });
    expect(openTasks.map((x) => x.item.id)).toEqual(["i1", "i5"]);

    const doneTasks = filterAndSortSectionItems(items, {
      query: "",
      sortBy: "default",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      status: "done",
      doneItemIds,
    });
    expect(doneTasks.map((x) => x.item.id)).toEqual(["i2"]);
  });

  it("extracts done draft item ids from briefing", () => {
    const briefing: Pick<Briefing, "done"> = {
      done: [
        {
          id: "draft:m5/i2",
          text: "Task 2",
          due: null,
          overdue: false,
          source: "draft",
          issue: null,
          url: null,
          meeting: null,
        },
        {
          id: "2026-11-13/i9",
          text: "Task 9",
          due: null,
          overdue: false,
          source: "meeting",
          issue: null,
          url: null,
          meeting: "2026-11-13",
        },
      ],
    };
    const done = doneItemIdsFromBriefing(briefing, "m5", "2026-11-13");
    expect([...done].sort()).toEqual(["i2", "i9"]);
  });
});

function readZipEntries(bytes: Uint8Array): Map<string, string> {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const decoder = new TextDecoder();
  const entries = new Map<string, string>();
  let offset = 0;
  while (offset + 4 <= bytes.length && view.getUint32(offset, true) === 0x04034b50) {
    const size = view.getUint32(offset + 18, true);
    const nameLen = view.getUint16(offset + 26, true);
    const extraLen = view.getUint16(offset + 28, true);
    const name = decoder.decode(bytes.subarray(offset + 30, offset + 30 + nameLen));
    const dataStart = offset + 30 + nameLen + extraLen;
    const content = decoder.decode(bytes.subarray(dataStart, dataStart + size));
    entries.set(name, content);
    offset = dataStart + size;
  }
  return entries;
}

describe("Excel (.xlsx) export builder", () => {
  it("builds rows with exact required columns and respects active filters", () => {
    const people = [{ id: "alice", name: "Alice" }];
    const taskItem: DraftItem = {
      id: "i1",
      type: "task",
      text: "Check <valves> & pumps",
      details: null,
      assignee: "alice",
      assignees: ["alice"],
      assigneeName: null,
      due: "2026-12-05",
      certainty: { assignee: "stated", due: "stated" },
      section: "s1",
      relatesTo: null,
      source: null,
      edited: false,
    };
    const decisionItem: DraftItem = {
      ...taskItem,
      id: "i2",
      type: "decision",
      text: "Freeze spec",
      assignee: null,
      assignees: [],
      due: null,
    };
    const cols = [
      { id: "s1", key: "section:s1", title: "Engineering", description: "", items: [taskItem] },
      { id: "s2", key: "section:s2", title: "Decisions", description: "", items: [decisionItem] },
    ];

    expect(EXPORT_COLUMNS).toEqual([
      "Section",
      "Text",
      "Tags",
      "Person(s)",
      "Status",
      "Meeting",
      "Date",
    ]);

    const allRows = buildDraftExportRows({
      columns: cols,
      meetingTitle: "Weekly Sync",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      doneItemIds: new Set(["i1"]),
    });
    expect(allRows).toEqual([
      [
        "Engineering",
        "Check <valves> & pumps",
        "Task",
        "Alice",
        "Done",
        "Weekly Sync",
        "2026-12-05",
      ],
      ["Decisions", "Freeze spec", "Decision", "", "", "Weekly Sync", "2026-11-13"],
    ]);

    const filteredRows = buildDraftExportRows({
      columns: cols,
      meetingTitle: "Weekly Sync",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people,
      doneItemIds: new Set(["i1"]),
      filter: { tags: ["decision"] },
    });
    expect(filteredRows).toHaveLength(1);
    expect(filteredRows[0][0]).toBe("Decisions");
    expect(formatItemPeople(taskItem, people)).toBe("Alice");
    expect(exportFileName("Nomad Rover", "2026-11-13")).toBe("Tasks-Nomad-Rover-2026-11-13.xlsx");
    expect(exportFileName("Ops: Q4/2026", "2026-11-13")).toBe("Tasks-Ops-Q4-2026-2026-11-13.xlsx");
    expect(exportFileName("", "")).toBe("Tasks-General.xlsx");
  });

  it("generates a valid OOXML .xlsx archive with escaped cell text", () => {
    const bytes = buildDraftExportXlsx({
      columns: [
        {
          id: "s1",
          key: "section:s1",
          title: "Ops: Q4/2026",
          description: "",
          items: [
            {
              id: "i1",
              type: "task",
              text: 'Verify "A & B" < 5',
              details: null,
              assignee: "alice",
              assignees: ["alice"],
              assigneeName: null,
              due: "2026-12-01",
              certainty: { assignee: "stated", due: "stated" },
              section: "s1",
              relatesTo: null,
              source: null,
              edited: false,
            },
          ],
        },
      ],
      meetingTitle: "Ops Review",
      draftDate: "2026-11-13",
      meetingId: "m5",
      people: [{ id: "alice", name: "Alice" }],
    });

    // ZIP local header signature PK\x03\x04
    expect(Array.from(bytes.slice(0, 4))).toEqual([0x50, 0x4b, 0x03, 0x04]);
    const entries = readZipEntries(bytes);
    expect([...entries.keys()].sort()).toEqual([
      "[Content_Types].xml",
      "_rels/.rels",
      "xl/_rels/workbook.xml.rels",
      "xl/styles.xml",
      "xl/workbook.xml",
      "xl/worksheets/sheet1.xml",
    ]);
    const sheet = entries.get("xl/worksheets/sheet1.xml")!;
    expect(sheet).toContain("Section");
    expect(sheet).toContain("Person(s)");
    expect(sheet).toContain("Verify &quot;A &amp; B&quot; &lt; 5");
    expect(sheet).toContain("Open");
    expect(sheet).toContain("Ops Review");
  });

  it("matches done items via keys (GitHub issues) without confusing same-day meetings", () => {
    const briefing = {
      groups: [
        {
          kind: "participant" as const,
          participantId: "alice",
          name: "Alice",
          github: "alice-gh",
          overdueCount: 0,
          tasks: [
            {
              id: "#12",
              text: "Order the battery",
              due: "2026-12-20",
              overdue: false,
              source: "issue" as const,
              issue: 12,
              url: "https://example.invalid/issues/12",
              meeting: "2026-12-10",
              closedByMeeting: null,
              keys: ["2026-12-10/i1", "draft:m1/i1"],
            },
          ],
        },
      ],
      done: [
        {
          id: "#9",
          text: "Shipped task",
          due: null,
          overdue: false,
          source: "issue" as const,
          issue: 9,
          url: null,
          meeting: "2026-12-10",
          closedByMeeting: null,
          keys: ["2026-12-10/i2", "draft:m1/i2"],
        },
        {
          id: "2026-12-10-2/i3",
          text: "Second meeting task",
          due: null,
          overdue: false,
          source: "meeting" as const,
          issue: null,
          url: null,
          meeting: "2026-12-10-2",
          closedByMeeting: null,
          keys: ["draft:m2/i3"],
        },
      ],
    };

    const doneM1 = doneItemIdsFromBriefing(briefing, "m1", "2026-12-10");
    expect([...doneM1]).toEqual(["i2"]);
    expect(briefingTaskKeyForItem(briefing, "m1", "i1", "2026-12-10")).toBe("#12");
    expect(briefingTaskKeyForItem(briefing, "m1", "i99", "2026-12-10")).toBe("draft:m1/i99");

    const allOpen = filterAndSortProjectTasks(briefing, {
      query: "",
      sortBy: "default",
      status: "open",
    });
    expect(allOpen.map((e) => e.task.id)).toEqual(["#12"]);

    const allTasks = filterAndSortProjectTasks(briefing, {
      query: "second",
      sortBy: "default",
      status: "all",
    });
    expect(allTasks.map((e) => e.task.id)).toEqual(["2026-12-10-2/i3"]);
  });

  it("does not mix up two meetings of the same day when they share the date prefix", () => {
    const task = (id: string, keys: string[]) => ({
      id,
      text: "Same text",
      due: null,
      overdue: false,
      source: "meeting" as const,
      issue: null,
      url: null,
      meeting: "2026-12-10",
      closedByMeeting: null,
      keys,
    });
    // m1 published into the folder 2026-12-10; m2 (same date) has its own fresh item i1.
    const done = { groups: [], done: [task("2026-12-10/i1", ["draft:m1/i1"])] };
    expect([...doneItemIdsFromBriefing(done, "m2", "2026-12-10")]).toEqual([]);
    expect([...doneItemIdsFromBriefing(done, "m1", "2026-12-10")]).toEqual(["i1"]);
    const open = {
      groups: [
        {
          kind: "unassigned" as const,
          participantId: null,
          name: "Unassigned",
          github: null,
          overdueCount: 0,
          tasks: [task("2026-12-10/i1", ["draft:m1/i1"])],
        },
      ],
      done: [],
    };
    expect(briefingTaskKeyForItem(open, "m2", "i1", "2026-12-10")).toBe("draft:m2/i1");
    expect(briefingTaskKeyForItem(open, "m1", "i1", "2026-12-10")).toBe("2026-12-10/i1");
  });

  it("keeps done tasks under a person filter and honours local overrides", () => {
    const base = {
      due: null,
      overdue: false,
      source: "issue" as const,
      url: null,
      meeting: null,
      closedByMeeting: null,
    };
    const briefing = {
      groups: [
        {
          kind: "participant" as const,
          participantId: "alice",
          name: "Alice",
          github: null,
          overdueCount: 0,
          tasks: [{ ...base, id: "#1", text: "Open one", issue: 1 }],
        },
      ],
      done: [{ ...base, id: "#2", text: "Done one", issue: 2 }],
    };
    const byAlice = filterAndSortProjectTasks(briefing, {
      query: "",
      sortBy: "default",
      person: "alice",
    });
    expect(byAlice.map((e) => e.task.id)).toEqual(["#1", "#2"]);
    const everyone = filterAndSortProjectTasks(briefing, {
      query: "",
      sortBy: "default",
      person: "__everyone__",
    });
    expect(everyone).toHaveLength(2);
    const overridden = filterAndSortProjectTasks(briefing, {
      query: "",
      sortBy: "default",
      doneOverrides: { "#2": false },
    });
    expect(overridden.find((e) => e.task.id === "#2")?.done).toBe(false);
    expect(collectProjectPersonOptions(briefing)).toEqual([{ value: "alice", label: "Alice" }]);
  });
});

describe("archived done tasks", () => {
  const base = {
    due: null,
    overdue: false,
    source: "draft" as const,
    issue: null,
    url: null,
    meeting: "2026-12-10",
    closedByMeeting: null,
  };
  const briefing = {
    groups: [],
    done: [
      { ...base, id: "draft:m1/i1", text: "Old done", keys: [], archived: true },
      { ...base, id: "draft:m2/i1", text: "Fresh done", keys: [] },
    ],
  };

  it("doneItemIdsFromBriefing still counts archived tasks", () => {
    expect([...doneItemIdsFromBriefing(briefing, "m1", "2026-12-10")]).toEqual(["i1"]);
    expect([...doneItemIdsFromBriefing(briefing, "m2", "2026-12-10")]).toEqual(["i1"]);
  });

  it("filterAndSortProjectTasks lists archived tasks under the done filter", () => {
    const done = filterAndSortProjectTasks(briefing, {
      query: "",
      sortBy: "default",
      status: "done",
    });
    expect(done.map((e) => e.task.id).sort()).toEqual(["draft:m1/i1", "draft:m2/i1"]);
  });
});

describe("N-13 combined Browse all items builders (multi-meeting scope, filters, sort, export)", () => {
  const mkItem = (patch: Partial<DraftItem> & { id: string; text: string }): DraftItem => ({
    type: "task",
    details: null,
    assignee: null,
    assignees: [],
    assigneeName: null,
    due: null,
    certainty: { assignee: "stated", due: "stated" },
    section: "s1",
    relatesTo: null,
    source: null,
    edited: false,
    ...patch,
  });

  const makeSources = () => {
    const people = [
      { id: "alice", name: "Alice" },
      { id: "bob", name: "Bob" },
    ];
    const currentDraft: Draft = {
      meetingId: "m5",
      cycle: "NOMAD",
      date: "2026-11-13",
      language: "en",
      mode: "auto",
      template: null,
      meetingType: null,
      sections: [
        { id: "s1", title: "Follow-ups", description: "" },
        { id: "s2", title: "Decisions", description: "" },
      ],
      summary: "Current meeting summary",
      items: [
        mkItem({
          id: "i1",
          type: "task",
          text: "Calibrate thruster sensor",
          details: null,
          assignee: "alice",
          assignees: ["alice"],
          due: "2026-11-20",
          section: "s1",
        }),
        mkItem({
          id: "i2",
          type: "decision",
          text: "Use titanium bolts",
          section: "s2",
        }),
      ],
      warnings: [],
    };
    const earlierDraft: Draft = {
      meetingId: "m2",
      cycle: "NOMAD",
      date: "2026-11-09",
      language: "en",
      mode: "auto",
      template: null,
      meetingType: null,
      sections: [
        { id: "s1", title: "Follow-ups", description: "" },
        { id: "s3", title: "Budget", description: "" },
      ],
      summary: "Earlier meeting summary",
      items: [
        mkItem({
          id: "i1",
          type: "task",
          text: "Order battery cells",
          details: null,
          assignee: "bob",
          assignees: ["bob"],
          due: "2026-11-15",
          section: "s1",
        }),
        mkItem({
          id: "i3",
          type: "budget",
          text: "Reserve 4k for test stand",
          assigneeName: "External Sam",
          section: "s3",
        }),
      ],
      warnings: [],
    };
    return [
      {
        meetingId: "m5",
        meetingTitle: "ORBIT weekly sync",
        meetingDate: "2026-11-13",
        cycleId: "NOMAD",
        isCurrent: true,
        draft: currentDraft,
        people,
      },
      {
        meetingId: "m2",
        meetingTitle: "Ground station planning",
        meetingDate: "2026-11-09",
        cycleId: "NOMAD",
        isCurrent: false,
        draft: earlierDraft,
        people,
      },
    ];
  };

  it("collects items across meetings, merges matching sections, and tags other-meeting provenance", () => {
    const sources = makeSources();
    const collected = collectBrowseItems(sources);

    expect(collected.entries).toHaveLength(4);
    expect(collected.sections).toEqual([
      { key: "follow-ups", title: "Follow-ups", count: 2 },
      { key: "decisions", title: "Decisions", count: 1 },
      { key: "budget", title: "Budget", count: 1 },
    ]);
    expect(collected.personOptions).toEqual([
      { value: "alice", label: "Alice" },
      { value: "bob", label: "Bob" },
      { value: "name:external sam", label: "External Sam" },
    ]);

    const otherEntries = collected.entries.filter((e) => !e.isCurrentMeeting);
    expect(otherEntries).toHaveLength(2);
    expect(otherEntries.every((e) => e.meetingTitle === "Ground station planning")).toBe(true);
    expect(otherEntries.every((e) => e.meetingDate === "2026-11-09")).toBe(true);
    expect(isoDateFromUnixMs(Date.UTC(2026, 10, 13, 12, 0, 0))).toBe("2026-11-13");
  });

  it("filters by meeting scope, sections, tags, person, status, and free-text search", () => {
    const sources = makeSources();
    const { entries, people } = collectBrowseItems(sources);
    const doneEntryKeys = new Set([browseEntryKey("m2", "i1")]);

    // Meeting scope: only current meeting m5
    const currentOnly = filterAndSortBrowseItems(entries, {
      meetingIds: new Set(["m5"]),
      query: "",
      sortBy: "default",
      people,
    });
    expect(currentOnly.map((e) => e.key)).toEqual(["m5:i1", "m5:i2"]);

    // Section filter across meetings
    const followUps = filterAndSortBrowseItems(entries, {
      sections: ["follow-ups"],
      query: "",
      sortBy: "default",
      people,
    });
    expect(followUps.map((e) => e.key)).toEqual(["m5:i1", "m2:i1"]);

    // Tag filter
    const decisionsAndBudget = filterAndSortBrowseItems(entries, {
      tags: ["decision", "budget"],
      query: "",
      sortBy: "default",
      people,
    });
    expect(decisionsAndBudget.map((e) => e.key)).toEqual(["m5:i2", "m2:i3"]);

    // Person filter (participant and spoken-only)
    const bobItems = filterAndSortBrowseItems(entries, {
      person: "bob",
      query: "",
      sortBy: "default",
      people,
    });
    expect(bobItems.map((e) => e.key)).toEqual(["m2:i1"]);

    const samItems = filterAndSortBrowseItems(entries, {
      person: "name:external sam",
      query: "",
      sortBy: "default",
      people,
    });
    expect(samItems.map((e) => e.key)).toEqual(["m2:i3"]);

    // Task status filter
    const doneOnly = filterAndSortBrowseItems(entries, {
      status: "done",
      doneEntryKeys,
      query: "",
      sortBy: "default",
      people,
    });
    expect(doneOnly.map((e) => e.key)).toEqual(["m2:i1"]);

    // Free-text search matches meeting title, section title, and text
    const byMeetingName = filterAndSortBrowseItems(entries, {
      query: "ground station",
      sortBy: "default",
      people,
    });
    expect(byMeetingName.map((e) => e.key)).toEqual(["m2:i1", "m2:i3"]);
  });

  it("sorts across meetings by tag, date, and meeting", () => {
    const sources = makeSources();
    const { entries, people } = collectBrowseItems(sources);

    const byTag = filterAndSortBrowseItems(entries, { query: "", sortBy: "tag", people });
    expect(byTag.map((e) => e.item.type)).toEqual(["budget", "decision", "task", "task"]);

    // Date sort puts earliest due dates first, then items without due date by meeting date
    const byDate = filterAndSortBrowseItems(entries, { query: "", sortBy: "date", people });
    expect(byDate.map((e) => e.key)).toEqual(["m2:i1", "m5:i1", "m2:i3", "m5:i2"]);

    // Meeting sort groups newest meeting first
    const byMeeting = filterAndSortBrowseItems(entries, { query: "", sortBy: "meeting", people });
    expect(byMeeting.map((e) => e.meetingId)).toEqual(["m5", "m5", "m2", "m2"]);
  });

  it("resolves done entry keys across meetings from a briefing and builds multi-meeting xlsx export", () => {
    const sources = makeSources();
    const { entries, people } = collectBrowseItems(sources);
    const briefing: Pick<Briefing, "done"> = {
      done: [
        {
          id: "#42",
          text: "Order battery cells",
          due: "2026-11-15",
          overdue: false,
          source: "issue",
          issue: 42,
          url: null,
          meeting: "2026-11-09",
          keys: ["draft:m2/i1"],
        },
      ],
    };
    const doneKeys = doneEntryKeysFromBriefing(briefing, sources);
    expect([...doneKeys]).toEqual(["m2:i1"]);

    const rows = buildBrowseExportRows({
      entries,
      sectionKeys: ["follow-ups", "budget"],
      people,
      doneEntryKeys: doneKeys,
    });
    expect(rows).toEqual([
      [
        "Follow-ups",
        "Calibrate thruster sensor",
        "Task",
        "Alice",
        "Open",
        "ORBIT weekly sync",
        "2026-11-20",
      ],
      [
        "Follow-ups",
        "Order battery cells",
        "Task",
        "Bob",
        "Done",
        "Ground station planning",
        "2026-11-15",
      ],
      [
        "Budget",
        "Reserve 4k for test stand",
        "Budget",
        "External Sam",
        "",
        "Ground station planning",
        "2026-11-09",
      ],
    ]);

    const xlsxBytes = buildBrowseExportXlsx({
      entries,
      sectionKeys: ["follow-ups"],
      people,
      doneEntryKeys: doneKeys,
    });
    expect(Array.from(xlsxBytes.slice(0, 4))).toEqual([0x50, 0x4b, 0x03, 0x04]);
    const zipEntries = readZipEntries(xlsxBytes);
    expect(zipEntries.get("xl/worksheets/sheet1.xml")).toContain("Ground station planning");
  });
});
