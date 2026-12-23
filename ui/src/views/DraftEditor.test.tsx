import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import type { Backend } from "../ipc/backend";
import { createMockBackend } from "../ipc/mock";
import type { DraftItem, DraftView, ParticipantView, PublishPlan } from "../ipc/types";
import { DraftEditor } from "./DraftEditor";
import { PublishPanel } from "./PublishPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

async function flush(rounds = 6) {
  for (let i = 0; i < rounds; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

function makeTask(patch: Partial<DraftItem> = {}): DraftItem {
  return {
    id: "i001",
    type: "task",
    text: "Opróżnić plecak",
    details: null,
    assignee: null,
    assigneeName: "Marek",
    due: null,
    certainty: { assignee: "stated", due: "unknown" },
    section: null,
    relatesTo: null,
    source: {
      track: "mic",
      speaker: "alex",
      tStartMs: 1000,
      tEndMs: 4000,
      quote: "Marek ma do zrobienia zadanie numer 37, opróżnić plecak.",
      verified: true,
      match: 1.0,
    },
    edited: false,
    ...patch,
  };
}

function makeView(item: DraftItem, extra: Partial<DraftView> = {}): DraftView {
  return {
    draft: {
      meetingId: "m1",
      cycle: "NOMAD",
      date: "2026-11-13",
      language: "pl",
      mode: "fixed",
      template: null,
      meetingType: null,
      sections: [],
      summary: "Summary.",
      items: [item],
      warnings: [],
    },
    reportMarkdown: "# Report",
    hasNewDraft: false,
    participants: [{ id: "alex", name: "Alex" }],
    headerPeople: [],
    recorderUnnamed: false,
    transcriptPresent: false,
    reportWarning: null,
    reportEdited: false,
    neutralEdited: false,
    locked: false,
    ...extra,
  };
}

function mountEditor(backend: Backend) {
  act(() => {
    root.render(
      <BackendProvider value={backend}>
        <DraftEditor
          meetingId="m1"
          onOpenTranscript={() => undefined}
          onOpenQueue={() => undefined}
        />
      </BackendProvider>,
    );
  });
}

function clickButton(text: string) {
  const btn = [...document.body.querySelectorAll("button")].find(
    (b) => b.textContent?.trim() === text,
  );
  expect(btn).toBeTruthy();
  act(() => {
    btn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
  return btn!;
}

describe("DraftEditor assigneeName", () => {
  it("shows external assigneeName and adds them to project people", async () => {
    const view = makeView(makeTask());
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const createParticipant = vi.spyOn(backend, "createParticipant").mockResolvedValue({
      id: "NOMAD:marek",
      name: "Marek",
      sampleCount: 0,
      speechMs: 0,
      cycleId: "NOMAD",
      cycleParticipantId: "marek",
    });
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue({
      ...view,
      draft: {
        ...view.draft,
        items: [makeTask({ assignee: "marek", assigneeName: null })],
      },
    });

    mountEditor(backend);
    await flush();

    expect(host.textContent).toContain("Marek (not in project people)");
    clickButton("Add to project people");
    await flush();

    expect(createParticipant).toHaveBeenCalledWith("Marek", "NOMAD");
    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", { assignee: "marek" });
  });

  it("keeps all assignees when adding two non-member people to project people", async () => {
    const view = makeView(makeTask({ assigneeName: "Marek Nowak, Ewa Zielinska" }));
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const createParticipant = vi
      .spyOn(backend, "createParticipant")
      .mockResolvedValueOnce({
        id: "NOMAD:marek-nowak",
        name: "Marek Nowak",
        sampleCount: 0,
        speechMs: 0,
        cycleId: "NOMAD",
        cycleParticipantId: "marek-nowak",
      })
      .mockResolvedValueOnce({
        id: "NOMAD:ewa-zielinska",
        name: "Ewa Zielinska",
        sampleCount: 0,
        speechMs: 0,
        cycleId: "NOMAD",
        cycleParticipantId: "ewa-zielinska",
      });
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue({
      ...view,
      draft: {
        ...view.draft,
        items: [
          makeTask({
            assignee: "marek-nowak",
            assignees: ["marek-nowak", "ewa-zielinska"],
            assigneeName: null,
          }),
        ],
      },
    });

    mountEditor(backend);
    await flush();

    expect(host.textContent).toContain("Marek Nowak, Ewa Zielinska (not in project people)");
    clickButton("Add to project people");
    await flush();

    expect(createParticipant).toHaveBeenCalledTimes(2);
    expect(createParticipant).toHaveBeenNthCalledWith(1, "Marek Nowak", "NOMAD");
    expect(createParticipant).toHaveBeenNthCalledWith(2, "Ewa Zielinska", "NOMAD");
    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", {
      assignees: ["marek-nowak", "ewa-zielinska"],
    });
  });

  it("keeps the people created before a later one failed and reports the error", async () => {
    const view = makeView(makeTask({ assigneeName: "Marek Nowak, Ewa Zielinska" }));
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    vi.spyOn(backend, "createParticipant")
      .mockResolvedValueOnce({
        id: "NOMAD:marek-nowak",
        name: "Marek Nowak",
        sampleCount: 0,
        speechMs: 0,
        cycleId: "NOMAD",
        cycleParticipantId: "marek-nowak",
      })
      .mockRejectedValueOnce(new Error("disk full"));
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();
    clickButton("Add to project people");
    await flush();

    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", { assignee: "marek-nowak" });
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("disk full");
  });

  it("tells the user when the name has no usable person in it", async () => {
    const view = makeView(makeTask({ assigneeName: "and" }));
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const createParticipant = vi.spyOn(backend, "createParticipant");

    mountEditor(backend);
    await flush();
    clickButton("Add to project people");
    await flush();

    expect(createParticipant).not.toHaveBeenCalled();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("at least one person");
  });

  it("splits names on separators but keeps a capital I as an initial", async () => {
    const view = makeView(
      makeTask({ assigneeName: "Ala & Bob; Cy oraz Dan and Eve i Jan I Kowalski" }),
    );
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const createParticipant = vi
      .spyOn(backend, "createParticipant")
      .mockImplementation(async (name: string) => ({
        id: `NOMAD:${name}`,
        name,
        sampleCount: 0,
        speechMs: 0,
        cycleId: "NOMAD",
        cycleParticipantId: name,
      }));
    vi.spyOn(backend, "updateDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();
    clickButton("Add to project people");
    await flush();

    expect(createParticipant.mock.calls.map((c) => c[0])).toEqual([
      "Ala",
      "Bob",
      "Cy",
      "Dan",
      "Eve",
      "Jan I Kowalski",
    ]);
  });

  it("shows the banner and Clear keeps existing assignees when a name is still unresolved", async () => {
    const view = makeView(
      makeTask({ assignee: "ewa", assignees: ["ewa", "ola"], assigneeName: "Marek" }),
    );
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();
    expect(host.textContent).toContain("Marek (not in project people)");
    const clear = host.querySelector<HTMLButtonElement>(
      'button[aria-label^="Clear the assignee name"]',
    );
    expect(clear).not.toBeNull();
    act(() => {
      clear!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flush();
    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", { assignees: ["ewa", "ola"] });
  });

  it("reuses existing participant case-insensitively without calling createParticipant", async () => {
    const view = makeView(makeTask({ assigneeName: "marek" }), {
      participants: [
        { id: "alex", name: "Alex" },
        { id: "marek", name: "Marek" },
      ],
    });
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const createParticipant = vi.spyOn(backend, "createParticipant");
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    clickButton("Add to project people");
    await flush();

    expect(createParticipant).not.toHaveBeenCalled();
    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", { assignee: "marek" });
  });

  it("recovers from duplicate participant error via listParticipants", async () => {
    const view = makeView(makeTask());
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    vi.spyOn(backend, "createParticipant").mockRejectedValue({
      code: "duplicate",
      message: "a participant with this name already exists",
    });
    const existing: ParticipantView = {
      id: "NOMAD:marek-1",
      name: "Marek",
      sampleCount: 0,
      speechMs: 0,
      cycleId: "NOMAD",
      cycleParticipantId: "marek-1",
    };
    const listParticipants = vi.spyOn(backend, "listParticipants").mockResolvedValue([existing]);
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    clickButton("Add to project people");
    await flush();

    expect(listParticipants).toHaveBeenCalledWith("NOMAD");
    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", { assignee: "marek-1" });
  });

  it("clears the assignee name with the Clear button", async () => {
    const view = makeView(makeTask());
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    clickButton("Clear");
    await flush();

    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", { assignee: null });
  });

  it("keeps the Add button outside the assignee label", async () => {
    const view = makeView(makeTask());
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const add = [...host.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Add to project people",
    );
    expect(add).toBeTruthy();
    expect(add!.closest("label")).toBeNull();
  });

  it("disables Add to project people when draft is locked", async () => {
    const view = makeView(makeTask(), { locked: true });
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const btn = [...host.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Add to project people",
    );
    expect(btn).toBeTruthy();
    expect(btn?.disabled).toBe(true);
  });

  it("supports multi-assignee and Everyone via AssigneePicker on tasks and AddItemForm", async () => {
    const view = makeView(makeTask({ assignee: "alex", assignees: ["alex"], assigneeName: null }), {
      participants: [
        { id: "alex", name: "Alex Example" },
        { id: "sam", name: "Sam Sample" },
      ],
    });
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const updateDraftItem = vi.spyOn(backend, "updateDraftItem").mockResolvedValue(view);
    const addDraftItem = vi.spyOn(backend, "addDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    // Open AssigneePicker on the existing task card and add Sam alongside Alex.
    const picker = host.querySelector<HTMLElement>(".assignee-picker")!;
    expect(picker.closest("label")).toBeNull();
    const trigger = host.querySelector<HTMLButtonElement>(".assignee-picker-trigger")!;
    expect(trigger.textContent).toContain("Alex Example");
    act(() => {
      trigger.click();
    });
    await flush();

    // Clicking empty space inside the open popover must NOT synthetically click the trigger
    // and close the popover.
    const popover = document.body.querySelector<HTMLElement>(".assignee-picker-popover")!;
    expect(popover).not.toBeNull();
    act(() => {
      popover.click();
    });
    await flush();
    expect(document.body.querySelector(".assignee-picker-popover")).not.toBeNull();

    const checkboxes = [
      ...document.body.querySelectorAll<HTMLInputElement>(
        '.assignee-picker-popover input[type="checkbox"]',
      ),
    ];
    // Order: Everyone, Alex Example, Sam Sample
    expect(checkboxes).toHaveLength(3);
    act(() => {
      checkboxes[2].click();
    });
    await flush();
    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", {
      assignees: ["alex", "sam"],
      assignEveryone: false,
    });

    // Toggle Everyone on the existing task.
    act(() => {
      checkboxes[0].click();
    });
    await flush();
    expect(updateDraftItem).toHaveBeenCalledWith("m1", "i001", {
      assignees: [],
      assignEveryone: true,
    });

    // Open AddItemForm, pick Everyone, and submit a new task.
    const addItemBtn = host.querySelector<HTMLButtonElement>("button.add-item")!;
    act(() => {
      addItemBtn.click();
    });
    await flush();

    const textInput = host.querySelector<HTMLInputElement>(
      'input[aria-label="Text of the new item"]',
    )!;
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    act(() => {
      setter.call(textInput, "Team sync task");
      textInput.dispatchEvent(new Event("input", { bubbles: true }));
    });

    const newTaskPicker = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Assignee of the new task"]',
    )!;
    act(() => {
      newTaskPicker.click();
    });
    await flush();

    const formCheckboxes = [
      ...document.body.querySelectorAll<HTMLInputElement>(
        '[aria-label="Select assignees (Assignee of the new task)"] input[type="checkbox"]',
      ),
    ];
    act(() => {
      formCheckboxes[0].click();
    });
    await flush();

    const form = host.querySelector<HTMLFormElement>("form.add-form")!;
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();

    expect(addDraftItem).toHaveBeenCalledWith("m1", {
      type: "task",
      text: "Team sync task",
      section: null,
      assignees: [],
      assignEveryone: true,
    });
  });
});

describe("DraftEditor reordering & section limits", () => {
  function makeSectionedView(count: number): DraftView {
    const items: DraftItem[] = Array.from({ length: count }, (_, idx) =>
      makeTask({
        id: `i${idx + 1}`,
        text: `Item ${idx + 1}`,
        section: "sec-a",
        assigneeName: null,
      }),
    );
    return {
      draft: {
        meetingId: "m1",
        cycle: "NOMAD",
        date: "2026-11-13",
        language: "en",
        mode: "template",
        template: "default",
        meetingType: null,
        sections: [
          { id: "sec-a", title: "Section A", description: "" },
          { id: "sec-b", title: "Section B", description: "" },
        ],
        summary: "Summary.",
        items,
        warnings: [],
      },
      reportMarkdown: "# Report",
      hasNewDraft: false,
      participants: [{ id: "alex", name: "Alex" }],
      headerPeople: [],
      recorderUnnamed: false,
      transcriptPresent: false,
      reportWarning: null,
      reportEdited: false,
      neutralEdited: false,
      locked: false,
    };
  }

  it("reorders items via Move up/down buttons and Alt+Arrow keys", async () => {
    const view = makeSectionedView(3);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const moveDraftItem = vi.spyOn(backend, "moveDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const up1 = host.querySelector<HTMLButtonElement>('button[aria-label="Move up: Item 1"]')!;
    const down1 = host.querySelector<HTMLButtonElement>('button[aria-label="Move down: Item 1"]')!;
    const up2 = host.querySelector<HTMLButtonElement>('button[aria-label="Move up: Item 2"]')!;
    const down3 = host.querySelector<HTMLButtonElement>('button[aria-label="Move down: Item 3"]')!;

    expect(up1.disabled).toBe(true);
    expect(down3.disabled).toBe(true);

    act(() => {
      down1.click();
    });
    await flush();
    expect(moveDraftItem).toHaveBeenCalledWith("m1", "i1", "sec-a", "i3");

    act(() => {
      up2.click();
    });
    await flush();
    expect(moveDraftItem).toHaveBeenCalledWith("m1", "i2", "sec-a", "i1");

    const dragBtn2 = host.querySelector<HTMLButtonElement>('button[aria-label="Drag: Item 2"]')!;
    act(() => {
      dragBtn2.dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowDown", altKey: true, bubbles: true }),
      );
    });
    await flush();
    expect(moveDraftItem).toHaveBeenCalledWith("m1", "i2", "sec-a", undefined);
  });

  function setInput(el: HTMLInputElement, value: string) {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    act(() => {
      setter.call(el, value);
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  it("N-13: removes per-section Show all buttons and opens one Browse all items panel next to Items", async () => {
    const view = makeSectionedView(7);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    vi.spyOn(backend, "listMeetings").mockResolvedValue([]);

    mountEditor(backend);
    await flush();

    // Sections still cap at 5 items, with NO per-section "Show all" buttons.
    const sectionList = document.body.querySelector('ul[aria-label="Items of Section A"]')!;
    expect(sectionList.querySelectorAll("li.item").length).toBe(5);
    const perSectionShowAll = [...document.body.querySelectorAll("button")].filter((b) =>
      b.textContent?.includes("Show all"),
    );
    expect(perSectionShowAll).toHaveLength(0);

    // A single "Browse all items" button, at the far right of the view switcher.
    const viewBar = document.body.querySelector('.pane-toggle[aria-label="View"]')!;
    const browseBtn = [...viewBar.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Browse all items",
    )!;
    expect(browseBtn).toBeTruthy();
    expect(viewBar.lastElementChild).toBe(browseBtn);
    expect(browseBtn.classList.contains("browse-all")).toBe(true);

    act(() => {
      browseBtn.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(dialog).toBeTruthy();
    expect(dialog.querySelector(".modal-title")?.textContent).toBe("Browse all items");
    expect(dialog.querySelectorAll("li.item").length).toBe(7);

    // Close button closes the modal while keeping the Items pane visible underneath.
    const closeBtn = [...dialog.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Close",
    )!;
    act(() => {
      closeBtn.click();
    });
    await flush();
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
    expect(document.body.querySelector('ul[aria-label="Items of Section A"]')).toBeTruthy();
  });

  it("N-18: Browse all items modal paginates 50 per page and searches/sorts across all sections and pages", async () => {
    const view = makeSectionedView(120);
    view.draft.items[104] = {
      ...view.draft.items[104],
      type: "decision",
      text: "Pick the vendor",
      section: "sec-b",
    };
    view.draft.items[3] = { ...view.draft.items[3], due: "2026-12-01" };
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    vi.spyOn(backend, "listMeetings").mockResolvedValue([]);

    mountEditor(backend);
    await flush();

    const browseBtn = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Browse all items",
    )!;
    act(() => {
      browseBtn.click();
    });
    await flush();

    const panel = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(panel.querySelectorAll("li.item").length).toBe(50);

    const search = panel.querySelector<HTMLInputElement>('input[aria-label="Search items"]')!;
    expect(search.classList.contains("show-all-search")).toBe(true);

    const next = [...panel.querySelectorAll("button")].find((b) => b.textContent === "Next page")!;
    act(() => {
      next.click();
    });
    await flush();
    expect(panel.textContent).toContain("51-100 of 120");

    // Search from page 2 finds an item on page 3 in Section B and returns to page 1.
    setInput(search, "decisions");
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(1);
    expect(panel.textContent).toContain("Pick the vendor");

    // Clear search and filter by Section B via section picker.
    setInput(search, "");
    await flush();
    const secGroup = panel.querySelector('[aria-label="Filter by section"]')!;
    const secBChip = [...secGroup.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Section B"),
    )!;
    act(() => {
      secBChip.click();
    });
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(1);
    expect(panel.textContent).toContain("Pick the vendor");

    // Reset to All sections and sort by date.
    const allSecChip = [...secGroup.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "All sections",
    )!;
    act(() => {
      allSecChip.click();
    });
    await flush();
    const sort = panel.querySelector<HTMLSelectElement>('select[aria-label="Sort items"]')!;
    act(() => {
      sort.value = "date";
      sort.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    const first = panel.querySelector("li.item")!;
    expect(first.textContent).toContain("Item 4");
  });

  it("N-13 & BUG-39: supports multi-select tags, person filter, one-click open/done toggle, and tidy vertical Excel export", async () => {
    const view = makeSectionedView(4);
    view.participants = [
      { id: "alice", name: "Alice" },
      { id: "bob", name: "Bob" },
    ];
    view.draft.items = [
      {
        ...view.draft.items[0],
        id: "i1",
        type: "task",
        text: "Alice task",
        assignee: "alice",
        assignees: ["alice"],
      },
      {
        ...view.draft.items[1],
        id: "i2",
        type: "task",
        text: "Bob task",
        assignee: "bob",
        assignees: ["bob"],
      },
      {
        ...view.draft.items[2],
        id: "i3",
        type: "decision",
        text: "Pick stack",
        assignee: null,
        assignees: [],
        section: "sec-b",
      },
      {
        ...view.draft.items[3],
        id: "i4",
        type: "idea",
        text: "Try dark mode",
        assignee: null,
        assignees: [],
        section: "sec-b",
      },
    ];
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    vi.spyOn(backend, "listMeetings").mockResolvedValue([]);
    const setTaskDone = vi.spyOn(backend, "setTaskDone").mockResolvedValue();
    const saveFileAs = vi.spyOn(backend, "saveFileAs").mockResolvedValue("C:\\Exports\\sync.xlsx");
    const saveExportFile = vi
      .spyOn(backend, "saveExportFile")
      .mockResolvedValue("C:\\Exports\\sync.xlsx");

    mountEditor(backend);
    await flush();

    const browseBtn = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Browse all items",
    )!;
    act(() => {
      browseBtn.click();
    });
    await flush();

    const panel = document.body.querySelector<HTMLElement>('[role="dialog"]')!;

    // Multi-select tag chips: select Decision and Idea together.
    const tagGroup = panel.querySelector('[aria-label="Filter by tag"]')!;
    const decisionChip = [...tagGroup.querySelectorAll("button")].find(
      (b) => b.textContent === "Decision",
    )!;
    const ideaChip = [...tagGroup.querySelectorAll("button")].find(
      (b) => b.textContent === "Idea",
    )!;
    act(() => {
      decisionChip.click();
      ideaChip.click();
    });
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(2);
    expect(panel.textContent).toContain("Pick stack");
    expect(panel.textContent).toContain("Try dark mode");

    // Clear filters.
    const clearBtn = [...panel.querySelectorAll("button")].find(
      (b) => b.textContent === "Clear filters",
    )!;
    act(() => {
      clearBtn.click();
    });
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(4);

    // Filter by person: Alice.
    const personSelect = panel.querySelector<HTMLSelectElement>(
      'select[aria-label="Filter by person"]',
    )!;
    act(() => {
      personSelect.value = "alice";
      personSelect.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(1);
    expect(panel.textContent).toContain("Alice task");

    // Reset person filter and toggle Alice task to Done in one click via visible Mark done button.
    act(() => {
      personSelect.value = "";
      personSelect.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    const toggleBtn = panel.querySelector<HTMLButtonElement>(
      "button[aria-label='Mark \"Alice task\" as done']",
    )!;
    expect(toggleBtn.textContent?.trim()).toBe("Mark done");
    act(() => {
      toggleBtn.click();
    });
    await flush();
    expect(setTaskDone).toHaveBeenCalledWith("NOMAD", "draft:m1/i1", true);
    const reopenBtn = panel.querySelector<HTMLButtonElement>(
      "button[aria-label='Mark \"Alice task\" as open']",
    )!;
    expect(reopenBtn.textContent?.trim()).toBe("Reopen");

    // Clicking Reopen sends done=false and the button returns to "Mark done".
    act(() => {
      reopenBtn.click();
    });
    await flush();
    expect(setTaskDone).toHaveBeenLastCalledWith("NOMAD", "draft:m1/i1", false);
    const markDoneAgain = panel.querySelector<HTMLButtonElement>(
      "button[aria-label='Mark \"Alice task\" as done']",
    )!;
    expect(markDoneAgain.textContent?.trim()).toBe("Mark done");
    act(() => {
      markDoneAgain.click();
    });
    await flush();

    // Filter by Done tasks -> only Alice task appears; Open -> only Bob task appears.
    const statusGroup = panel.querySelector('[aria-label="Filter by task status"]')!;
    const doneBtn = [...statusGroup.querySelectorAll("button")].find(
      (b) => b.textContent === "Done",
    )!;
    const openBtn = [...statusGroup.querySelectorAll("button")].find(
      (b) => b.textContent === "Open",
    )!;
    act(() => {
      doneBtn.click();
    });
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(1);
    expect(panel.textContent).toContain("Alice task");

    act(() => {
      openBtn.click();
    });
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(1);
    expect(panel.textContent).toContain("Bob task");

    // BUG-39: Export to Excel (.xlsx) renders a tidy vertical form inside the panel (no .check margin-left: auto).
    const exportToggle = [...panel.querySelectorAll("button")].find(
      (b) => b.textContent === "Export (.xlsx)",
    )!;
    act(() => {
      exportToggle.click();
    });
    await flush();
    const exportRegion = panel.querySelector('[role="region"][aria-label="Export to Excel"]')!;
    expect(exportRegion).toBeTruthy();
    expect(exportRegion.querySelector(".all-items-export-grid")).not.toBeNull();
    expect(exportRegion.querySelector(".check")).toBeNull();
    expect(exportRegion.textContent).not.toContain("Current only");

    const saveBtn = [...exportRegion.querySelectorAll("button")].find(
      (b) => b.textContent === "Save Excel (.xlsx)",
    )!;
    act(() => {
      saveBtn.click();
    });
    await flush();
    expect(saveFileAs).toHaveBeenCalledWith(
      expect.objectContaining({ extension: "xlsx", title: "Export items to Excel" }),
    );
    expect(saveExportFile).toHaveBeenCalledTimes(1);
    const [destPath, bytes] = saveExportFile.mock.calls[0];
    expect(destPath).toBe("C:\\Exports\\sync.xlsx");
    expect(bytes.slice(0, 4)).toEqual([0x50, 0x4b, 0x03, 0x04]);
    expect(panel.textContent).toContain("Saved to C:\\Exports\\sync.xlsx");
  });

  it("N-18 & BUG-43: defaults to current meeting, picks other meetings from dropdown, shows meeting origin, and toggles GitHub-linked tasks", async () => {
    const currentView = makeSectionedView(1);
    currentView.draft.meetingId = "m1";
    currentView.draft.date = "2026-12-10";
    currentView.draft.items[0].text = "Current meeting item";

    const otherView = makeSectionedView(2);
    otherView.draft.meetingId = "m0";
    otherView.draft.date = "2026-12-01";
    otherView.draft.items = [
      {
        ...otherView.draft.items[0],
        id: "i1",
        type: "task",
        text: "Order the battery",
        due: "2026-12-20",
      },
      {
        ...otherView.draft.items[1],
        id: "i2",
        type: "task",
        text: "Shipped earlier task",
        due: null,
      },
    ];

    const backend = createMockBackend();
    vi.spyOn(backend, "getMeeting").mockResolvedValue({
      summary: {
        id: "m1",
        title: "Weekly sync",
        startedUnixMs: Date.UTC(2026, 11, 10, 10, 0, 0),
        durationMs: 1800_000,
        state: "stopped",
        trackCount: 1,
        screenshotCount: 0,
        cycleId: "NOMAD",
        hasDraft: true,
      },
      tracks: [],
      screenshots: [],
    });
    vi.spyOn(backend, "listMeetings").mockResolvedValue([
      {
        id: "m1",
        title: "Weekly sync",
        startedUnixMs: Date.UTC(2026, 11, 10, 10, 0, 0),
        durationMs: 1800_000,
        state: "stopped",
        trackCount: 1,
        screenshotCount: 0,
        cycleId: "NOMAD",
        hasDraft: true,
      },
      {
        id: "m0",
        title: "Battery kickoff",
        startedUnixMs: Date.UTC(2026, 11, 1, 10, 0, 0),
        durationMs: 1800_000,
        state: "stopped",
        trackCount: 1,
        screenshotCount: 0,
        cycleId: "NOMAD",
        hasDraft: true,
      },
    ]);
    vi.spyOn(backend, "getDraft").mockImplementation(async (id) =>
      id === "m0" ? otherView : currentView,
    );
    const briefing = {
      cycleId: "NOMAD",
      cycleName: "Nomad",
      today: "2026-12-10",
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
              url: "https://github.com/org/repo/issues/12",
              meeting: "2026-12-01",
              closedByMeeting: null,
              keys: ["2026-12-01/i1", "draft:m0/i1"],
            },
          ],
        },
      ],
      openCount: 1,
      overdueCount: 0,
      done: [
        {
          id: "2026-12-01/i2",
          text: "Shipped earlier task",
          due: null,
          overdue: false,
          source: "meeting" as const,
          issue: null,
          url: null,
          meeting: "2026-12-01",
          closedByMeeting: null,
          keys: ["draft:m0/i2"],
        },
      ],
      topics: [],
      hasRemote: true,
      stateAsOf: "2026-12-10",
      offline: false,
      fromCache: false,
      pull: null,
      error: null,
      warnings: [],
    };
    vi.spyOn(backend, "getBriefing").mockResolvedValue(briefing);
    const setTaskDone = vi.spyOn(backend, "setTaskDone").mockResolvedValue();

    mountEditor(backend);
    await flush();

    const browseBtn = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Browse all items",
    )!;
    act(() => {
      browseBtn.click();
    });
    await flush();

    const panel = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    // By default, only the current meeting is selected.
    expect(panel.querySelectorAll("li.item").length).toBe(1);
    expect(panel.textContent).toContain("Current meeting item");
    expect(panel.textContent).not.toContain("Order the battery");

    // Open meetings dropdown and pick m0 -> loads m0 on demand and displays meeting origin (title + date).
    const meetingsGroup = panel.querySelector('[role="group"][aria-label="Meetings"]')!;
    const dropdownTrigger = meetingsGroup.querySelector<HTMLButtonElement>(
      'button[aria-label="Choose meetings"]',
    )!;
    act(() => {
      dropdownTrigger.click();
    });
    await flush();
    const listbox = meetingsGroup.querySelector('[role="group"][aria-label="Available meetings"]')!;
    const m0Label = [...listbox.querySelectorAll("label")].find((l) =>
      l.textContent?.includes("Battery kickoff"),
    )!;
    const m0Checkbox = m0Label.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    act(() => {
      m0Checkbox.click();
    });
    await flush();
    await flush();

    expect(panel.querySelectorAll("li.item").length).toBe(3);
    expect(panel.textContent).toContain("Order the battery");
    expect(panel.textContent).toContain("Shipped earlier task");

    const originBadges = [...panel.querySelectorAll('[data-meeting-origin="m0"]')];
    expect(originBadges).toHaveLength(2);
    expect(originBadges[0].textContent).toContain("Battery kickoff");
    expect(originBadges[0].textContent).toContain("2026-12-01");

    // Current meeting item does not show another-meeting badge.
    expect(panel.querySelector('[data-meeting-origin="m1"]')).toBeNull();

    // Mark GitHub-linked task #12 done from another meeting; double-click while in flight is ignored.
    const markDoneBtn = panel.querySelector<HTMLButtonElement>(
      "button[aria-label='Mark \"Order the battery\" as done']",
    )!;
    expect(markDoneBtn.textContent?.trim()).toBe("Mark done");
    act(() => {
      markDoneBtn.click();
      markDoneBtn.click();
    });
    await flush();

    expect(setTaskDone).toHaveBeenCalledTimes(1);
    expect(setTaskDone).toHaveBeenCalledWith("NOMAD", "#12", true);
    const reopenOrderBtn = panel.querySelector<HTMLButtonElement>(
      "button[aria-label='Mark \"Order the battery\" as open']",
    );
    expect(reopenOrderBtn).toBeTruthy();
    expect(reopenOrderBtn?.textContent?.trim()).toBe("Reopen");

    // Clear all unchecks every meeting and shows the empty scope notice.
    const clearAllBtn = [...meetingsGroup.querySelectorAll("button")].find(
      (b) => b.textContent === "Clear all",
    )!;
    act(() => {
      clearAllBtn.click();
    });
    await flush();
    expect(panel.querySelectorAll("li.item").length).toBe(0);
    expect(panel.textContent).toContain("No meetings selected");
  });

  it("N-18: lazily renders meetings dropdown in chunks of 40, filters by title, and loads drafts only when selected", async () => {
    const currentView = makeSectionedView(1);
    currentView.draft.meetingId = "m1";
    currentView.draft.date = "2026-12-10";

    const otherMeetings = Array.from({ length: 120 }, (_, i) => ({
      id: `m-extra-${i + 1}`,
      title: i === 75 ? "Special Architecture Review" : `Project sync ${i + 1}`,
      startedUnixMs: Date.UTC(2026, 10, 1, 10, 0, 0) - i * 3600_000,
      durationMs: 1800_000,
      state: "stopped" as const,
      trackCount: 1,
      screenshotCount: 0,
      cycleId: "NOMAD",
      hasDraft: true,
    }));

    const selectedOtherView = makeSectionedView(1);
    selectedOtherView.draft.meetingId = "m-extra-76";
    selectedOtherView.draft.items[0].text = "Architecture decision item";

    const backend = createMockBackend();
    const getDraft = vi
      .spyOn(backend, "getDraft")
      .mockImplementation(async (id) => (id === "m-extra-76" ? selectedOtherView : currentView));
    vi.spyOn(backend, "listMeetings").mockResolvedValue(otherMeetings);

    mountEditor(backend);
    await flush();
    // Initial draft load is only for m1.
    expect(getDraft).toHaveBeenCalledTimes(1);
    expect(getDraft).toHaveBeenCalledWith("m1");

    const browseBtn = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Browse all items",
    )!;
    act(() => {
      browseBtn.click();
    });
    await flush();

    // Opening the modal must not fetch drafts for the 120 other meetings.
    expect(getDraft).toHaveBeenCalledTimes(1);

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    const trigger = dialog.querySelector<HTMLButtonElement>(
      'button[aria-label="Choose meetings"]',
    )!;
    act(() => {
      trigger.click();
    });
    await flush();

    const listbox = dialog.querySelector<HTMLElement>(
      '[role="group"][aria-label="Available meetings"]',
    )!;
    // 121 available meetings (current + 120 others), but only the first chunk of 40 is rendered.
    expect(listbox.querySelectorAll('input[type="checkbox"]').length).toBe(40);

    // Click "Load more" -> renders 80 meetings.
    const loadMoreBtn = [...dialog.querySelectorAll("button")].find((b) =>
      b.textContent?.startsWith("Load more"),
    )!;
    expect(loadMoreBtn).toBeTruthy();
    act(() => {
      loadMoreBtn.click();
    });
    await flush();
    expect(listbox.querySelectorAll('input[type="checkbox"]').length).toBe(80);

    // Filter meetings by title -> finds the 76th meeting without loading all drafts.
    const searchInput = dialog.querySelector<HTMLInputElement>(
      'input[aria-label="Search meetings"]',
    )!;
    setInput(searchInput, "Architecture Review");
    await flush();
    const filteredChecks = listbox.querySelectorAll<HTMLInputElement>('input[type="checkbox"]');
    expect(filteredChecks.length).toBe(1);
    expect(listbox.textContent).toContain("Special Architecture Review");

    // Selecting it fetches ONLY that meeting's draft.
    act(() => {
      filteredChecks[0].click();
    });
    await flush();
    await flush();
    expect(getDraft).toHaveBeenCalledTimes(2);
    expect(getDraft).toHaveBeenLastCalledWith("m-extra-76");
    expect(dialog.textContent).toContain("Architecture decision item");
  });

  it("N-18: scrolling the meetings dropdown to the end loads the next chunk, and Escape closes only the dropdown first", async () => {
    const currentView = makeSectionedView(1);
    currentView.draft.meetingId = "m1";
    const otherMeetings = Array.from({ length: 120 }, (_, i) => ({
      id: `m-extra-${i + 1}`,
      title: `Project sync ${i + 1}`,
      startedUnixMs: Date.UTC(2026, 10, 1, 10, 0, 0) - i * 3600_000,
      durationMs: 1800_000,
      state: "stopped" as const,
      trackCount: 1,
      screenshotCount: 0,
      cycleId: "NOMAD",
      hasDraft: true,
    }));
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(currentView);
    vi.spyOn(backend, "listMeetings").mockResolvedValue(otherMeetings);

    mountEditor(backend);
    await flush();
    const browseBtn = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Browse all items",
    )!;
    act(() => {
      browseBtn.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    const trigger = dialog.querySelector<HTMLButtonElement>(
      'button[aria-label="Choose meetings"]',
    )!;
    act(() => {
      trigger.click();
    });
    await flush();

    const group = dialog.querySelector<HTMLElement>(
      '[role="group"][aria-label="Available meetings"]',
    )!;
    expect(group.querySelectorAll('input[type="checkbox"]').length).toBe(40);
    // jsdom reports zero layout metrics, so the list counts as scrolled to its end.
    act(() => {
      group.dispatchEvent(new Event("scroll"));
    });
    await flush();
    expect(group.querySelectorAll('input[type="checkbox"]').length).toBe(80);

    // First Escape closes only the dropdown and returns focus to its trigger.
    const searchInput = dialog.querySelector<HTMLInputElement>(
      'input[aria-label="Search meetings"]',
    )!;
    act(() => {
      searchInput.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(document.body.querySelector('[role="dialog"]')).not.toBeNull();
    expect(dialog.querySelector('[aria-label="Meeting picker"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Second Escape closes the modal.
    act(() => {
      trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
  });

  it("keeps the local state when the GitHub sync of Mark done fails after the local save", async () => {
    const view = makeSectionedView(2);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    vi.spyOn(backend, "listMeetings").mockResolvedValue([]);
    const taskId = view.draft.items.find((i) => i.type === "task")?.id;
    const makeBriefing = (done: boolean) => ({
      cycleId: "NOMAD",
      cycleName: "Nomad",
      today: "2026-12-10",
      groups: [],
      openCount: 0,
      overdueCount: 0,
      done: done
        ? [
            {
              id: `draft:${view.draft.meetingId}/${taskId}`,
              text: "T",
              due: null,
              overdue: false,
              source: "draft" as const,
              issue: null,
              url: null,
              meeting: null,
              closedByMeeting: null,
              keys: [`draft:${view.draft.meetingId}/${taskId}`],
            },
          ]
        : [],
      topics: [],
      hasRemote: true,
      stateAsOf: "2026-12-10",
      offline: false,
      fromCache: false,
      pull: null,
      error: null,
      warnings: [],
    });
    let saved = false;
    vi.spyOn(backend, "getBriefing").mockImplementation(async () => makeBriefing(saved));
    vi.spyOn(backend, "setTaskDone").mockImplementation(async () => {
      saved = true;
      throw new Error("Saved locally, but could not update GitHub");
    });
    mountEditor(backend);
    await flush();
    const browseBtn = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Browse all items",
    )!;
    act(() => {
      browseBtn.click();
    });
    await flush();
    const panel = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    const toggle = panel.querySelector<HTMLButtonElement>(".task-status-toggle");
    expect(toggle).toBeTruthy();
    expect(toggle?.textContent?.trim()).toBe("Mark done");
    act(() => {
      toggle!.click();
    });
    await flush();
    expect(panel.querySelector(".task-status-toggle")?.textContent?.trim()).toBe("Reopen");
  });
});

describe("PublishPanel Automatic mode visibility", () => {
  function makePlan(githubMode: "auto" | "on-approval", source: "project" | "global"): PublishPlan {
    return {
      meetingId: "m1",
      cycleId: "NOMAD",
      targets: [
        {
          target: "github",
          mode: githubMode,
          source,
          global: "auto",
          available: true,
          configured: true,
        },
        {
          target: "discord",
          mode: null,
          source: "global",
          global: "on-approval",
          available: false,
          configured: false,
        },
        {
          target: "notion",
          mode: null,
          source: "global",
          global: "on-approval",
          available: false,
          configured: false,
        },
      ],
      summary: {
        commit: true,
        pushes: true,
        files: ["meetings/2026-11-13.md"],
        issues: [],
        statuses: [],
        topicsAdded: [],
        topicsSet: [],
        topics: null,
        discord: false,
        discordMode: null,
        discordThread: false,
        proposalsPending: 0,
        notion: [],
      },
      blocks: [],
      notes: [],
      repo: {
        key: "default",
        github: "org/repo",
        visibility: "private",
        confirmed: true,
        hasRemote: true,
      },
      locked: false,
      newDraftPending: false,
      ops: [],
    };
  }

  it("hides Publishing heading and switches for Automatic projects and keeps What will be published", async () => {
    const backend = createMockBackend();
    vi.spyOn(backend, "publishPlan").mockResolvedValue(makePlan("auto", "global"));

    act(() => {
      root.render(
        <BackendProvider value={backend}>
          <PublishPanel meetingId="m1" cycleId="NOMAD" draftVersion={1} hasNewDraft={false} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.querySelector('ul[aria-label="Targets"]')).toBeNull();
    expect(host.textContent).not.toContain("Publishing");
    expect(host.querySelector("h3")?.textContent).toBe("What will be published");
    expect(
      [...host.querySelectorAll("button")].some((b) => b.textContent?.trim() === "Publish"),
    ).toBe(true);
  });

  it("treats auto + off as Automatic and keeps Publish button until sent", async () => {
    const plan = makePlan("auto", "project");
    plan.targets[1] = {
      target: "discord",
      mode: "off",
      source: "project",
      global: "on-approval",
      available: false,
      configured: true,
    };
    const backend = createMockBackend();
    vi.spyOn(backend, "publishPlan").mockResolvedValue(plan);

    act(() => {
      root.render(
        <BackendProvider value={backend}>
          <PublishPanel meetingId="m1" cycleId="NOMAD" draftVersion={1} hasNewDraft={false} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.querySelector('ul[aria-label="Targets"]')).toBeNull();
    expect(host.textContent).not.toContain("Publishing");
    expect(host.querySelector("h3")?.textContent).toBe("What will be published");
    expect(
      [...host.querySelectorAll("button")].some((b) => b.textContent?.trim() === "Publish"),
    ).toBe(true);

    // When locked (after publishing), the manual Publish button disappears.
    const lockedPlan = { ...plan, locked: true };
    vi.spyOn(backend, "publishPlan").mockResolvedValue(lockedPlan);
    vi.spyOn(backend, "outboxState").mockResolvedValue({
      ops: [
        {
          id: 1,
          meetingId: "m1",
          kind: "commit_meeting",
          target: "github",
          state: "done",
          label: "Commit report",
          opKey: "commit:m1",
          attempts: 1,
          nextAttemptUnixMs: null,
          lastError: null,
          result: null,
          afterId: null,
          createdUnixMs: 0,
          updatedUnixMs: 0,
        },
      ],
      offline: [],
      nowUnixMs: 1000,
    });
    act(() => {
      root.render(
        <BackendProvider value={backend}>
          <PublishPanel
            key="sent"
            meetingId="m1"
            cycleId="NOMAD"
            draftVersion={2}
            hasNewDraft={false}
          />
        </BackendProvider>,
      );
    });
    await flush();

    expect(
      [...host.querySelectorAll("button")].some((b) => b.textContent?.trim() === "Publish"),
    ).toBe(false);
    expect(host.querySelector("h3")?.textContent).toBe("What was published");
  });

  it("hides Publishing section and switches for on-approval projects too, showing What will be published", async () => {
    const backend = createMockBackend();
    vi.spyOn(backend, "publishPlan").mockResolvedValue(makePlan("on-approval", "project"));

    act(() => {
      root.render(
        <BackendProvider value={backend}>
          <PublishPanel meetingId="m1" cycleId="NOMAD" draftVersion={1} hasNewDraft={false} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.querySelector('ul[aria-label="Targets"]')).toBeNull();
    expect(host.textContent).not.toContain("Publishing");
    expect(host.querySelector("h3")?.textContent).toBe("What will be published");
  });
});

describe("DraftEditor speaker refresh", () => {
  it("reloads draft tasks, summary and meeting voices when draft-changed fires after naming speakers", async () => {
    const backend = createMockBackend();
    let draftListener: ((meetingId: string) => void) | undefined;
    vi.spyOn(backend, "onDraftChanged").mockImplementation(async (cb) => {
      draftListener = cb;
      return () => {
        draftListener = undefined;
      };
    });
    const beforeTask = makeTask({
      text: "Speaker_01 prepares the release",
      assignee: null,
      assigneeName: "Speaker_01",
      source: {
        track: "system",
        speaker: "system:SPEAKER_01",
        tStartMs: 1000,
        tEndMs: 4000,
        quote: "I will prepare the release.",
        verified: true,
        match: 1.0,
      },
    });
    const afterTask = makeTask({
      text: "Alice Example prepares the release",
      assignee: "alice",
      assigneeName: null,
      source: {
        track: "system",
        speaker: "Alice Example",
        tStartMs: 1000,
        tEndMs: 4000,
        quote: "I will prepare the release.",
        verified: true,
        match: 1.0,
      },
    });
    vi.spyOn(backend, "getDraft")
      .mockResolvedValueOnce(
        makeView(beforeTask, {
          draft: {
            ...makeView(beforeTask).draft,
            summary: "Speaker_01 reviewed the plan.",
          },
          reportMarkdown: "# Report\n\nSpeaker_01 reviewed the plan.",
        }),
      )
      .mockResolvedValueOnce(
        makeView(afterTask, {
          draft: {
            ...makeView(afterTask).draft,
            summary: "Alice Example reviewed the plan.",
          },
          participants: [
            { id: "alex", name: "Alex" },
            { id: "alice", name: "Alice Example" },
          ],
          reportMarkdown: "# Report\n\nAlice Example reviewed the plan.",
        }),
      );
    const getVoices = vi
      .spyOn(backend, "getMeetingVoices")
      .mockResolvedValueOnce({
        meetingId: "m1",
        cycleId: "NOMAD",
        voices: [
          {
            voiceId: "system:SPEAKER_01",
            track: "system",
            label: "SPEAKER_01",
            speechMs: 5000,
            decision: "unknown",
            score: null,
            matchedParticipantId: null,
            suggestedParticipantId: null,
            suggestedParticipantName: null,
            suggestedFromProjects: [],
            assignedParticipantId: null,
            assignedParticipantName: null,
            confirmed: false,
            mergedInto: null,
            clips: [],
          },
        ],
        participants: [],
        allConfirmed: false,
      })
      .mockResolvedValueOnce({
        meetingId: "m1",
        cycleId: "NOMAD",
        voices: [
          {
            voiceId: "system:SPEAKER_01",
            track: "system",
            label: "SPEAKER_01",
            speechMs: 5000,
            decision: "auto",
            score: 0.95,
            matchedParticipantId: "NOMAD:alice",
            suggestedParticipantId: null,
            suggestedParticipantName: null,
            suggestedFromProjects: [],
            assignedParticipantId: "NOMAD:alice",
            assignedParticipantName: "Alice Example",
            confirmed: true,
            mergedInto: null,
            clips: [],
          },
        ],
        participants: [],
        allConfirmed: true,
      });

    mountEditor(backend);
    await flush();

    expect(host.textContent).toContain("Speaker_01");
    expect(getVoices).toHaveBeenCalledTimes(1);

    await act(async () => {
      draftListener?.("m1");
    });
    await flush();

    expect(getVoices).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain("Alice Example prepares the release");
    expect(host.textContent).not.toContain("Speaker_01");
  });
});

describe("DraftEditor browse all items over the rendered report", () => {
  const closers: [string, () => void][] = [
    [
      "the x button",
      () => {
        const x = document.body.querySelector<HTMLButtonElement>(".modal-close");
        expect(x).not.toBeNull();
        act(() => x!.click());
      },
    ],
    [
      "the Close button",
      () => {
        clickButton("Close");
      },
    ],
    [
      "Escape",
      () => {
        act(() => {
          window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        });
      },
    ],
  ];

  it.each(closers)("closes with %s and opens again", async (_name, close) => {
    const errors = vi.spyOn(console, "error");
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(makeView(makeTask()));

    mountEditor(backend);
    await flush();
    clickButton("Rendered report");
    await flush();

    for (let round = 0; round < 2; round += 1) {
      clickButton("Browse all items");
      await flush();
      expect(document.body.querySelectorAll(".modal-backdrop")).toHaveLength(1);

      close();
      await flush();
      expect(document.body.querySelector(".modal-backdrop")).toBeNull();
    }

    expect(errors.mock.calls.filter((c) => String(c[0]).includes("same key"))).toEqual([]);
  });
});

describe("DraftEditor report header", () => {
  it("hints at the missing owner and lists the detected people beside a hand-edited report", async () => {
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(
      makeView(makeTask(), {
        headerPeople: ["Kasia Demo", "Speaker 2"],
        recorderUnnamed: true,
        reportEdited: true,
      }),
    );

    mountEditor(backend);
    await flush();
    clickButton("Rendered report");
    await flush();

    expect(host.textContent).toContain("You are not listed in the report header");
    expect(host.querySelector(".report-edited-note")?.textContent).toContain(
      "People detected in this meeting now: Kasia Demo, Speaker 2.",
    );
  });
});

describe("DraftEditor neutral summary editing", () => {
  const editor = () =>
    host.querySelector<HTMLTextAreaElement>('textarea[aria-label="Neutral summary"]')!;
  const type = (value: string) => {
    const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    act(() => {
      set.call(editor(), value);
      editor().dispatchEvent(new Event("input", { bubbles: true }));
    });
  };

  async function open() {
    const backend = createMockBackend();
    let stored: string | null = null;
    const view = () => makeView(makeTask(), { neutralEdited: stored !== null });
    vi.spyOn(backend, "getDraft").mockImplementation(async () => view());
    vi.spyOn(backend, "renderReport").mockImplementation(async () => stored ?? "# Generated");
    const save = vi.spyOn(backend, "saveNeutralSummary").mockImplementation(async (_id, text) => {
      stored = text;
      return view();
    });
    const reset = vi.spyOn(backend, "resetNeutralSummary").mockImplementation(async () => {
      stored = null;
      return view();
    });
    const saveReport = vi.spyOn(backend, "saveReportMarkdown");
    mountEditor(backend);
    await flush();
    clickButton("Rendered report");
    await flush();
    clickButton("Neutral summary");
    await flush();
    return { backend, save, reset, saveReport };
  }

  it("keeps an edit, across the report types, and resets it", async () => {
    const { save, reset, saveReport } = await open();
    expect(editor().value).toBe("# Generated");

    type("# Mine");
    clickButton("Classic report");
    clickButton("Neutral summary");
    await flush();
    expect(editor().value).toBe("# Mine");
    clickButton("Preview");
    await flush();
    expect(save).toHaveBeenCalledWith("m1", "# Mine");
    expect(saveReport).not.toHaveBeenCalled();
    expect(host.textContent).toContain("Mine");
    expect(host.textContent).toContain("You edited this summary by hand");

    clickButton("Text");
    clickButton("Reset to generated summary");
    clickButton("Discard edits");
    await flush();
    expect(reset).toHaveBeenCalledWith("m1");
    expect(editor().value).toBe("# Generated");
    expect(host.textContent).not.toContain("You edited this summary by hand");
  });

  it("stores the text on screen before the file is written", async () => {
    const { backend, save } = await open();
    vi.spyOn(backend, "saveFileAs").mockResolvedValue("C:/out/summary.md");
    const write = vi.spyOn(backend, "saveNeutralSummaryAs").mockResolvedValue("C:/out/summary.md");

    type("# Mine");
    clickButton("Download summary (.md)");
    await flush(20);

    expect(write).toHaveBeenCalled();
    expect(save.mock.invocationCallOrder[0]).toBeLessThan(write.mock.invocationCallOrder[0]!);
  });

  it("exports nothing while the edit cannot be saved", async () => {
    const { backend, save } = await open();
    save.mockRejectedValue(new Error("disk full"));
    const write = vi.spyOn(backend, "saveNeutralSummaryAs");

    type("# Mine");
    clickButton("Download summary (.md)");
    await flush(20);

    expect(write).not.toHaveBeenCalled();
    expect(editor().value).toBe("# Mine");
    expect(host.textContent).toContain("disk full");
  });
});

describe("DraftEditor chat preview", () => {
  it("is rendered again when the people change beside a hand-edited report", async () => {
    const backend = createMockBackend();
    const view = (headerPeople: string[]) =>
      makeView(makeTask(), { headerPeople, reportEdited: true });
    const getDraft = vi.spyOn(backend, "getDraft").mockResolvedValue(view(["Speaker 1"]));
    const renderReport = vi.spyOn(backend, "renderReport").mockResolvedValue("chat text");
    let draftChanged: ((id: string) => void) | undefined;
    vi.spyOn(backend, "onDraftChanged").mockImplementation((cb) => {
      draftChanged = cb;
      return Promise.resolve(() => undefined);
    });

    mountEditor(backend);
    await flush();
    clickButton("Rendered report");
    await flush();
    const format = host.querySelector<HTMLSelectElement>('select[aria-label="Report format"]')!;
    act(() => {
      format.value = "chat";
      format.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    expect(renderReport).toHaveBeenCalledTimes(1);

    getDraft.mockResolvedValue(view(["Kasia Demo"]));
    await act(async () => {
      draftChanged?.("m1");
    });
    await flush();
    expect(renderReport).toHaveBeenCalledTimes(2);
  });
});

describe("DraftEditor task details", () => {
  const detailButtons = (scope: ParentNode) =>
    [...scope.querySelectorAll("button")].filter((b) =>
      /^(Add details to|Details of):/.test(b.getAttribute("aria-label") ?? ""),
    );
  const press = async (el: Element | null | undefined) => {
    expect(el).toBeTruthy();
    act(() => {
      el!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flush();
  };

  it("offers details on tasks only, and keeps them editable after publishing", async () => {
    const view = makeView(makeTask({ details: "Before Friday." }), { published: true });
    view.draft.items.push(makeTask({ id: "i002", type: "note", text: "A note", source: null }));
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const buttons = detailButtons(host);
    expect(buttons.map((b) => b.textContent)).toEqual(["Details"]);
    await press(buttons[0]);
    const edit = [...document.querySelectorAll('[role="dialog"] button')].find(
      (b) => b.textContent === "Edit",
    ) as HTMLButtonElement;
    expect(edit.disabled).toBe(false);
  });

  it("saves from Browse all items, inside that dialog", async () => {
    const view = makeView(makeTask({ details: "Before Friday." }));
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const update = vi.spyOn(backend, "updateDraftItem").mockResolvedValue({
      ...view,
      draft: { ...view.draft, items: [makeTask()] },
    });

    mountEditor(backend);
    await flush();
    clickButton("Browse all items");
    await flush();

    const modal = document.querySelector(".modal-backdrop")!;
    await press(detailButtons(modal)[0]);
    const popover = modal.querySelector(".task-details-card")!;
    await press([...popover.querySelectorAll("button")].find((b) => b.textContent === "Clear"));

    expect(update).toHaveBeenCalledWith("m1", "i001", { details: null });
    expect(detailButtons(modal).map((b) => b.textContent)).toEqual(["Add details"]);
  });
});
