import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import type { Backend } from "../ipc/backend";
import { createMockBackend } from "../ipc/mock";
import type { DraftItem, DraftView, ParticipantView } from "../ipc/types";
import { DraftEditor } from "./DraftEditor";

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
    const popover = host.querySelector<HTMLElement>(".assignee-picker-popover")!;
    expect(popover).not.toBeNull();
    act(() => {
      popover.click();
    });
    await flush();
    expect(host.querySelector(".assignee-picker-popover")).not.toBeNull();

    const checkboxes = [
      ...host.querySelectorAll<HTMLInputElement>('.assignee-picker-popover input[type="checkbox"]'),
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
      ...host.querySelectorAll<HTMLInputElement>(
        'form.add-form .assignee-picker-popover input[type="checkbox"]',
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
