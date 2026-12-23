import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createMockKnowledge, parseKnowledgeScenario } from "./mock-knowledge";
import type { KnowledgeAskEvent, KnowledgeModelProgress, KnowledgeProgress } from "./types";

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

async function ask(backend: ReturnType<typeof createMockKnowledge>, question: string) {
  const events: KnowledgeAskEvent[] = [];
  const off = await backend.onKnowledgeAsk((e) => events.push(e));
  await backend.knowledgeAsk("NOMAD", "a1", question);
  await vi.runAllTimersAsync();
  off();
  return events;
}

describe("the mock knowledge base", () => {
  it("shows the passages before the answer, with each mark", async () => {
    const backend = createMockKnowledge();
    for (const [question, mark] of [
      ["What is the budget?", "project"],
      ["What is a Jetson Nano?", "general"],
      ["An unknown thing?", "not_in_files"],
    ] as const) {
      const events = await ask(backend, question);
      expect(events.map((e) => e.stage)).toEqual(["searching", "passages", "answer"]);
      expect(events[2]).toMatchObject({ answer: { mark } });
    }
  });

  it.each([
    ["empty", "no_knowledge_base"],
    ["no-model", "model_missing"],
    ["gpu-busy", "gpu_busy"],
    ["env-not-ready", "environment_not_ready"],
    ["timeout", "timeout"],
  ] as const)("fails in the %s state", async (scenario, error) => {
    const events = await ask(createMockKnowledge({ scenario }), "What is the budget?");
    expect(events.at(-1)).toMatchObject({ stage: "failed", error });
  });

  it("scans words first, then meaning, and can be cancelled", async () => {
    const backend = createMockKnowledge({ scenario: "empty" });
    const events: KnowledgeProgress[] = [];
    await backend.onKnowledgeProgress((p) => events.push(p));
    await backend.knowledgeAddSource("NOMAD", "C:\\Mock\\Folder", "folder");

    await backend.knowledgeStartScan("NOMAD");
    await expect(backend.knowledgeStartScan("NOMAD")).rejects.toMatchObject({ code: "busy" });
    await vi.runAllTimersAsync();
    const phases = events.map((e) => e.scan?.phase ?? e.state);
    expect([...new Set(phases)]).toEqual(["words", "meaning", "done"]);

    await backend.knowledgeStartScan("NOMAD");
    await backend.knowledgeCancelScan("NOMAD");
    expect(events.at(-1)?.state).toBe("cancelled");
    expect((await backend.knowledgeOverview("NOMAD")).scan).toBeNull();
  });

  it("does not download the search model before the environment is updated", async () => {
    const backend = createMockKnowledge({ scenario: "env-not-ready" });
    const events: KnowledgeModelProgress[] = [];
    await backend.onKnowledgeModelProgress((p) => events.push(p));
    await backend.knowledgeDownloadModel();
    await vi.runAllTimersAsync();
    expect(events.at(-1)).toMatchObject({
      state: "failed",
      message: "update the environment first",
    });
  });

  it("reads only known scenarios from the address", () => {
    expect(parseKnowledgeScenario("env-not-ready")).toBe("env-not-ready");
    expect(parseKnowledgeScenario("gpu-busy")).toBe("gpu-busy");
    expect(parseKnowledgeScenario("other")).toBeUndefined();
    expect(parseKnowledgeScenario(null)).toBeUndefined();
  });
});
