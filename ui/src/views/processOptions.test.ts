import { describe, expect, it } from "vitest";
import { createMockBackend } from "../ipc/mock";
import { isConfigured } from "../llm";
import { processOptions } from "./ProcessDialogs";

describe("processOptions", () => {
  it("sends the backend the dialog shows, so that a project's own cannot replace it", async () => {
    const settings = (await createMockBackend({ clockRate: 0 }).getProcessingSettings()).llm!;
    const local = { ...settings, defaultKind: "managed" as const };
    const configured = { ...local, managed: { ...local.managed, modelPath: "model.gguf" } };
    expect(processOptions(configured, "managed")).toEqual({ llm: { kind: "managed" } });
    expect(processOptions(configured, "external")).toEqual({ llm: { kind: "external" } });

    // Nothing configured by default: "no draft" is sent as a choice.
    const none = { ...local, managed: { ...local.managed, modelPath: "" } };
    expect(isConfigured(none, "managed")).toBe(false);
    expect(processOptions(none, "managed")).toEqual({ noDraft: true });
  });
});
