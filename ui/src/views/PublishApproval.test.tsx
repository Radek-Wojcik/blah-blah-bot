// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { LocalApproval, PublishPlan } from "../ipc/types";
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

async function flush(rounds = 8) {
  for (let i = 0; i < rounds; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function show(approval: LocalApproval | null) {
  const backend = createMockBackend();
  const base = await backend.publishPlan("m5");
  const plan: PublishPlan = { ...base, approval };
  vi.spyOn(backend, "publishPlan").mockResolvedValue(plan);
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <PublishPanel meetingId="m5" cycleId="NOMAD" draftVersion={1} hasNewDraft={false} />
      </BackendProvider>,
    );
  });
  await flush();
  return { backend, plan };
}

const button = (name: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === name);

describe("approval of a project that publishes nowhere", () => {
  it("offers Approve instead of Publish and reports the copy", async () => {
    const approval = {
      approvedUnixMs: null,
      changed: false,
      folder: "D:\\notes",
      disconnected: [],
    };
    const { backend, plan } = await show(approval);
    const approve = vi.spyOn(backend, "approveMeeting").mockResolvedValue({
      plan: { ...plan, approval: { ...approval, approvedUnixMs: 1 } },
      copiedTo: "D:\\notes\\approved\\m5",
      folderProblem: null,
    });
    const send = vi.spyOn(backend, "publishMeeting");
    expect(button("Publish")).toBeUndefined();
    await act(async () => button("Approve")!.click());
    await flush();
    expect(approve).toHaveBeenCalledWith("m5");
    expect(send).not.toHaveBeenCalled();
    expect(host.textContent).toContain("Copied to D:\\notes\\approved\\m5");
    expect(button("Approve again")).toBeDefined();
  });

  it("says when an edit needs a new approval", async () => {
    await show({ approvedUnixMs: 1, changed: true, folder: null, disconnected: [] });
    expect(host.textContent).toContain("Changed since approval");
    expect(button("Approve again")).toBeDefined();
  });

  it("names a target that is not connected", async () => {
    await show({ approvedUnixMs: null, changed: false, folder: null, disconnected: ["discord"] });
    expect(host.textContent).toContain("Discord is not connected");
    expect(host.textContent).not.toContain("publishes nowhere");
  });

  it("is not shown for a project that publishes", async () => {
    await show(null);
    expect(button("Approve")).toBeUndefined();
  });
});
