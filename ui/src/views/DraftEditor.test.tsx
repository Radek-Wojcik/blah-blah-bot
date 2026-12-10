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
    transcriptPresent: false,
    reportWarning: null,
    reportEdited: false,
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
  const btn = [...host.querySelectorAll("button")].find((b) => b.textContent?.trim() === text);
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
      transcriptPresent: false,
      reportWarning: null,
      reportEdited: false,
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

  it("limits section items to 5 and opens a full-screen portal modal for Show all", async () => {
    const view = makeSectionedView(7);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const sectionList = host.querySelector('ul[aria-label="Items of Section A"]')!;
    expect(sectionList.querySelectorAll("li.item").length).toBe(5);

    const showAll = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (7)"),
    )!;
    expect(showAll).toBeTruthy();

    act(() => {
      showAll.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"].modal-fullscreen');
    expect(dialog).toBeTruthy();
    expect(dialog!.querySelectorAll("li.item").length).toBe(7);

    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(document.body.querySelector('[role="dialog"].modal-fullscreen')).toBeNull();
  });

  it("keeps Show all modal open when Escape closes AddItemForm or AssigneePicker inside it", async () => {
    const view = makeSectionedView(6);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const showAll = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (6)"),
    )!;
    act(() => {
      showAll.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"].modal-fullscreen')!;
    expect(dialog).toBeTruthy();

    // Open AddItemForm inside the modal and press Escape: form closes, modal stays open.
    const addBtn = dialog.querySelector<HTMLButtonElement>(
      'button[aria-label="Add item to Section A"]',
    )!;
    act(() => {
      addBtn.click();
    });
    await flush();
    const form = dialog.querySelector<HTMLFormElement>('form[aria-label="Add item to Section A"]')!;
    expect(form).toBeTruthy();
    act(() => {
      form.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(dialog.querySelector('form[aria-label="Add item to Section A"]')).toBeNull();
    expect(document.body.querySelector('[role="dialog"].modal-fullscreen')).toBeTruthy();

    // Open AssigneePicker inside the modal and press Escape: picker closes, modal stays open.
    const pickerBtn = dialog.querySelector<HTMLButtonElement>(
      'button[aria-label="Assignee of: Item 1"]',
    )!;
    act(() => {
      pickerBtn.click();
    });
    await flush();
    expect(document.body.querySelector(".assignee-picker-popover")).toBeTruthy();
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(document.body.querySelector(".assignee-picker-popover")).toBeNull();
    expect(document.body.querySelector('[role="dialog"].modal-fullscreen')).toBeTruthy();

    // Open inline text editor and press Escape: editing cancels, modal stays open.
    const itemBtn = dialog.querySelector<HTMLButtonElement>("button.item-text")!;
    act(() => {
      itemBtn.click();
    });
    await flush();
    const textarea = dialog.querySelector<HTMLTextAreaElement>("textarea.seg-edit")!;
    expect(textarea).toBeTruthy();
    act(() => {
      textarea.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(dialog.querySelector("textarea.seg-edit")).toBeNull();
    expect(document.body.querySelector('[role="dialog"].modal-fullscreen')).toBeTruthy();

    // Open Source popover (with transcriptPresent=false so Jump is disabled) and press Escape:
    // popover closes, modal stays open.
    const sourceBtn = dialog.querySelector<HTMLButtonElement>(
      'button[aria-label="Source of: Item 1"]',
    )!;
    act(() => {
      sourceBtn.click();
    });
    await flush();
    expect(document.body.querySelector(".popover-portal")).toBeTruthy();
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(document.body.querySelector(".popover-portal")).toBeNull();
    expect(document.body.querySelector('[role="dialog"].modal-fullscreen')).toBeTruthy();
  });

  it("reorders items via Move up/down inside the Show all modal", async () => {
    const view = makeSectionedView(6);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const moveDraftItem = vi.spyOn(backend, "moveDraftItem").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const showAll = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (6)"),
    )!;
    act(() => {
      showAll.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"].modal-fullscreen')!;
    const moveDown6 = dialog.querySelector<HTMLButtonElement>(
      'button[aria-label="Move down: Item 5"]',
    )!;
    act(() => {
      moveDown6.click();
    });
    await flush();
    expect(moveDraftItem).toHaveBeenCalledWith("m1", "i5", "sec-a", undefined);
  });

  function setInput(el: HTMLInputElement, value: string) {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    act(() => {
      setter.call(el, value);
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  it("Show all: Add item first, 50 per page, search and sort span all pages", async () => {
    const view = makeSectionedView(120);
    view.draft.items[104] = { ...view.draft.items[104], type: "decision", text: "Pick the vendor" };
    view.draft.items[3] = { ...view.draft.items[3], due: "2026-12-01" };
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);

    mountEditor(backend);
    await flush();
    const showAll = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (120)"),
    )!;
    act(() => {
      showAll.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"].modal-fullscreen')!;
    expect(dialog.querySelectorAll("li.item").length).toBe(50);
    // The add button comes before the list of items.
    const add = dialog.querySelector('button[aria-label="Add item to Section A"]')!;
    const list = dialog.querySelector('ul[aria-label="All items of Section A"]')!;
    expect(add.compareDocumentPosition(list) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    const next = [...dialog.querySelectorAll("button")].find((b) => b.textContent === "Next page")!;
    act(() => {
      next.click();
    });
    await flush();
    expect(dialog.textContent).toContain("51-100 of 120");

    // A search from page 2 finds an item that lives on page 3 and returns to page 1.
    setInput(
      dialog.querySelector<HTMLInputElement>('input[aria-label="Search items"]')!,
      "decisions",
    );
    await flush();
    expect(dialog.querySelectorAll("li.item").length).toBe(1);
    expect(dialog.textContent).toContain("Pick the vendor");

    setInput(dialog.querySelector<HTMLInputElement>('input[aria-label="Search items"]')!, "");
    await flush();
    const sort = dialog.querySelector<HTMLSelectElement>('select[aria-label="Sort items"]')!;
    act(() => {
      sort.value = "date";
      sort.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    const first = dialog.querySelector("li.item")!;
    expect(first.textContent).toContain("Item 4");
  });

  it("BUG-20 & BUG-19: always renders Show all at the top of each section and styles the search input", async () => {
    const view = makeSectionedView(2);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);

    mountEditor(backend);
    await flush();

    const headerA = host.querySelector('section[aria-label="Section A"] header.column-head')!;
    const showAllA = [...headerA.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (2)"),
    )!;
    expect(showAllA).toBeTruthy();

    const headerB = host.querySelector('section[aria-label="Section B"] header.column-head')!;
    const showAllB = [...headerB.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (0)"),
    )!;
    expect(showAllB).toBeTruthy();

    act(() => {
      showAllA.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"].modal-fullscreen')!;
    const search = dialog.querySelector<HTMLInputElement>('input[aria-label="Search items"]')!;
    expect(search.classList.contains("show-all-search")).toBe(true);
    expect(search.placeholder).toBe("Search items...");
  });

  it("W-8: supports multi-select tags, person filter, one-click open/done toggle, and Excel export", async () => {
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
      },
      {
        ...view.draft.items[3],
        id: "i4",
        type: "idea",
        text: "Try dark mode",
        assignee: null,
        assignees: [],
      },
    ];
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
    const setTaskDone = vi.spyOn(backend, "setTaskDone").mockResolvedValue();
    const saveFileAs = vi.spyOn(backend, "saveFileAs").mockResolvedValue("C:\\Exports\\sync.xlsx");
    const saveExportFile = vi
      .spyOn(backend, "saveExportFile")
      .mockResolvedValue("C:\\Exports\\sync.xlsx");

    mountEditor(backend);
    await flush();

    const showAll = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (4)"),
    )!;
    act(() => {
      showAll.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"].modal-fullscreen')!;

    // Multi-select tag chips: select Decision and Idea together.
    const tagGroup = dialog.querySelector('[aria-label="Filter by tag"]')!;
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
    expect(dialog.querySelectorAll("li.item").length).toBe(2);
    expect(dialog.textContent).toContain("Pick stack");
    expect(dialog.textContent).toContain("Try dark mode");

    // Clear filters.
    const clearBtn = [...dialog.querySelectorAll("button")].find(
      (b) => b.textContent === "Clear filters",
    )!;
    act(() => {
      clearBtn.click();
    });
    await flush();
    expect(dialog.querySelectorAll("li.item").length).toBe(4);

    // Filter by person: Alice.
    const personSelect = dialog.querySelector<HTMLSelectElement>(
      'select[aria-label="Filter by person"]',
    )!;
    act(() => {
      personSelect.value = "alice";
      personSelect.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    expect(dialog.querySelectorAll("li.item").length).toBe(1);
    expect(dialog.textContent).toContain("Alice task");

    // Reset person filter and toggle Alice task to Done in one click.
    act(() => {
      personSelect.value = "";
      personSelect.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    const toggleBtn = dialog.querySelector<HTMLButtonElement>(
      "button[aria-label='Mark \"Alice task\" as done']",
    )!;
    act(() => {
      toggleBtn.click();
    });
    await flush();
    expect(setTaskDone).toHaveBeenCalledWith("NOMAD", "draft:m1/i1", true);

    // Filter by Done tasks -> only Alice task appears; Open -> only Bob task appears.
    const statusGroup = dialog.querySelector('[aria-label="Filter by task status"]')!;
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
    expect(dialog.querySelectorAll("li.item").length).toBe(1);
    expect(dialog.textContent).toContain("Alice task");

    act(() => {
      openBtn.click();
    });
    await flush();
    expect(dialog.querySelectorAll("li.item").length).toBe(1);
    expect(dialog.textContent).toContain("Bob task");

    // Export to Excel (.xlsx) via Save dialog + mock.
    const exportToggle = [...dialog.querySelectorAll("button")].find(
      (b) => b.textContent === "Export (.xlsx)",
    )!;
    act(() => {
      exportToggle.click();
    });
    await flush();
    const saveBtn = [...dialog.querySelectorAll("button")].find(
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
    expect(dialog.textContent).toContain("Saved to C:\\Exports\\sync.xlsx");
  });

  it("N-8: Show all scope toggle lists all project meetings' tasks and marks GitHub-linked tasks done", async () => {
    const view = makeSectionedView(2);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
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
          id: "2026-11-20/i2",
          text: "Shipped earlier task",
          due: null,
          overdue: false,
          source: "meeting" as const,
          issue: null,
          url: null,
          meeting: "2026-11-20",
          closedByMeeting: null,
          keys: ["draft:m-old/i2"],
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

    const showAll = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all (2)"),
    )!;
    act(() => {
      showAll.click();
    });
    await flush();

    const dialog = document.body.querySelector('[role="dialog"]')!;
    const scopeGroup = dialog.querySelector('[aria-label="Task scope"]')!;
    expect(scopeGroup).toBeTruthy();

    const allMeetingsBtn = [...scopeGroup.querySelectorAll("button")].find(
      (b) => b.textContent === "All project meetings",
    )!;
    act(() => {
      allMeetingsBtn.click();
    });
    await flush();

    expect(dialog.textContent).toContain("Order the battery");
    expect(dialog.textContent).toContain("#12");
    expect(dialog.textContent).toContain("Shipped earlier task");

    // BUG-31 check: strikethrough class is on the text span, not on the outer row wrapping Done badge.
    const doneBadge = dialog.querySelector(".badge-job-done")!;
    expect(doneBadge.closest(".brief-done-text")).toBeNull();
    expect(dialog.querySelector(".brief-done-text")?.textContent).toBe("Shipped earlier task");

    // Mark GitHub-linked task #12 done right from the Show all dialog.
    const markDoneBtn = dialog.querySelector<HTMLButtonElement>(
      "button[aria-label='Mark \"Order the battery\" as done']",
    )!;
    // A second click while the first is in flight is ignored.
    act(() => {
      markDoneBtn.click();
      markDoneBtn.click();
    });
    await flush();

    expect(setTaskDone).toHaveBeenCalledTimes(1);
    expect(setTaskDone).toHaveBeenCalledWith("NOMAD", "#12", true);
    // The briefing still lists #12 as open (the sync is not done yet): the click is not lost.
    expect(
      dialog.querySelector("button[aria-label='Mark \"Order the battery\" as open']"),
    ).toBeTruthy();
  });

  it("keeps the local state when the GitHub sync of Mark done fails after the local save", async () => {
    const view = makeSectionedView(2);
    const backend = createMockBackend();
    vi.spyOn(backend, "getDraft").mockResolvedValue(view);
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
    const showAll = [...host.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("Show all"),
    )!;
    act(() => {
      showAll.click();
    });
    await flush();
    const dialog = document.body.querySelector('[role="dialog"]')!;
    const toggle = dialog.querySelector<HTMLButtonElement>(".task-status-toggle");
    expect(toggle).toBeTruthy();
    act(() => {
      toggle!.click();
    });
    await flush();
    expect(dialog.querySelector(".task-status-toggle")?.textContent).toBe("Done");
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
