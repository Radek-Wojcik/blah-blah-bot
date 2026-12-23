import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../../backend-context";
import type { Backend } from "../../ipc/backend";
import { createMockKnowledge, type KnowledgeScenario } from "../../ipc/mock-knowledge";
import type { KnowledgeAskEvent } from "../../ipc/types";
import { AskView } from "./AskView";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const STEP = 50;

function mock(scenario?: KnowledgeScenario) {
  return createMockKnowledge({ scenario, stepMs: STEP }) as Backend;
}

async function show(backend: Backend, cycleId = "NOMAD") {
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <AskView cycleId={cycleId} />
      </BackendProvider>,
    );
  });
}

const button = (name: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === name);
const text = () => host.textContent ?? "";

async function ask(question: string) {
  const input = host.querySelector("input")!;
  const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    set.call(input, question);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => button("Ask")!.click());
}

async function step() {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(STEP);
  });
}

describe("the Ask screen", () => {
  it("goes from searching to the passages and then the answer", async () => {
    await show(mock());
    expect(button("Ask")!.disabled).toBe(true);

    await ask("What is the budget?");
    expect(text()).toContain("Searching your files");
    await step();
    expect(text()).toContain("Writing the answer");
    expect(text()).toContain("Document: budget.xlsx, Drive, row 14, 2026-11-02");
    expect(host.querySelector('[aria-label="Answer"]')).toBeNull();
    await step();
    expect(text()).not.toContain("Writing the answer");
    expect(text()).toContain("2 motors at 1450 each (budget.xlsx, Drive, row 14)");
    expect(text()).toContain("The spreadsheet still says 5000.");
    expect(button("Cancel")).toBeUndefined();
  });

  it.each([
    ["What is the budget?", "From your project"],
    ["What is a Jetson Nano?", "General knowledge"],
    ["An unknown thing?", "Not in your files"],
  ])("marks the answer to %s with an icon and text", async (question, label) => {
    await show(mock());
    await ask(question);
    await step();
    await step();
    const mark = host.querySelector(".ask-mark")!;
    expect(mark.textContent).toBe(label);
    expect(mark.querySelector("svg path")).not.toBeNull();
  });

  it.each<[KnowledgeScenario, string]>([
    ["gpu-busy", "Graphics card busy"],
    ["timeout", "No answer in time"],
  ])("keeps the passages in the %s state", async (scenario, title) => {
    await show(mock(scenario));
    await ask("What is the budget?");
    await step();
    await step();
    expect(text()).toContain(title);
    expect(text()).toContain("budget.xlsx");
    expect(button("Ask")!.disabled).toBe(false);
  });

  it.each<[KnowledgeScenario, string]>([
    ["empty", "No knowledge base"],
    ["no-model", "Model missing"],
    ["env-not-ready", "Environment not ready"],
  ])("explains the %s state", async (scenario, title) => {
    await show(mock(scenario));
    await ask("What is the budget?");
    await step();
    expect(text()).toContain(title);
  });

  it("shows text from files and the model as plain text only", async () => {
    const hostile = '<img src=x onerror="alert(1)"> [link](https://example.com)';
    let emit: (e: KnowledgeAskEvent) => void = () => {};
    let askId = "";
    const backend = {
      ...mock(),
      onKnowledgeAsk: async (cb: typeof emit) => {
        emit = cb;
        return () => {};
      },
      knowledgeAsk: async (_cycle: string, id: string) => void (askId = id),
    };
    await show(backend);
    await ask("?");
    const base = { askId, cycleId: "NOMAD" };
    await act(async () => {
      emit({
        ...base,
        stage: "passages",
        passages: [
          { kind: "document", file: hostile, location: hostile, date: null, text: hostile },
        ],
      });
      emit({
        ...base,
        stage: "answer",
        answer: {
          mark: "project",
          text: hostile,
          facts: [{ text: hostile, passage: 7 }],
          note: hostile,
        },
      });
    });
    expect(text()).toContain(hostile);
    expect(host.querySelector("img, a")).toBeNull();
  });

  it("cancels a question and ignores its late events", async () => {
    const backend = mock();
    const cancel = vi.spyOn(backend, "knowledgeCancelAsk");
    await show(backend);
    await ask("What is the budget?");
    await act(async () => button("Cancel")!.click());
    await step();
    await step();
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(text()).toContain("Cancelled.");
    expect(text()).not.toContain("budget.xlsx");
  });

  it("drops the running question when the project changes", async () => {
    const backend = mock();
    const cancel = vi.spyOn(backend, "knowledgeCancelAsk");
    await show(backend);
    await ask("What is the budget?");
    await show(backend, "OTHER");
    await step();
    await step();
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(host.querySelector("input")!.value).toBe("");
    expect(text()).not.toContain("budget.xlsx");
  });

  it("shows why a question could not be asked", async () => {
    const backend = mock();
    vi.spyOn(backend, "knowledgeAsk").mockRejectedValue({
      code: "not_implemented",
      message: "the project knowledge base is not available yet",
    });
    await show(backend);
    await ask("What is the budget?");
    expect(text()).toContain("Could not ask. the project knowledge base is not available yet");
    expect(button("Ask")!.disabled).toBe(false);
  });

  it("says something went wrong for a failure it does not know", async () => {
    const backend = mock();
    let send: (event: KnowledgeAskEvent) => void = () => {};
    backend.onKnowledgeAsk = async (cb) => {
      send = cb;
      return () => {};
    };
    const asked = vi.spyOn(backend, "knowledgeAsk").mockResolvedValue();
    await show(backend);
    await ask("What is the budget?");
    const [cycleId, askId] = asked.mock.calls[0];
    await act(async () =>
      send({ cycleId, askId, stage: "failed", error: "not_implemented" as "internal" }),
    );
    expect(text()).toContain("Something went wrong");
  });
});
