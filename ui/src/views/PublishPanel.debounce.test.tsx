// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { PublishPlan } from "../ipc/types";
import { PLAN_DEBOUNCE_MS, PublishPanel } from "./PublishPanel";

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

async function flush(rounds = 6) {
  for (let i = 0; i < rounds; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

function render(backend: ReturnType<typeof createMockBackend>, draftVersion: number) {
  return act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <PublishPanel
          meetingId="m5"
          cycleId="NOMAD"
          draftVersion={draftVersion}
          hasNewDraft={false}
        />
      </BackendProvider>,
    );
  });
}

describe("PublishPanel plan refresh", () => {
  it("asks once after a burst of changes and ignores a stale answer", async () => {
    const backend = createMockBackend();
    const base = await backend.publishPlan("m5");
    const withNote = (note: string): PublishPlan => ({ ...base, notes: [note] });
    const pending: Array<(p: PublishPlan) => void> = [];
    const spy = vi
      .spyOn(backend, "publishPlan")
      .mockImplementation(() => new Promise<PublishPlan>((resolve) => pending.push(resolve)));

    // The first plan is asked for at once.
    await render(backend, 1);
    expect(spy).toHaveBeenCalledTimes(1);
    pending[0](withNote("first"));
    await flush();
    expect(host.textContent).toContain("first");

    // Typing: five changes in a row, each sooner than the debounce, ask for nothing yet.
    for (let v = 2; v <= 6; v += 1) {
      await render(backend, v);
      await act(async () => {
        vi.advanceTimersByTime(PLAN_DEBOUNCE_MS - 100);
      });
    }
    expect(spy).toHaveBeenCalledTimes(1);

    // Once it calms down, exactly one request goes out.
    await act(async () => {
      vi.advanceTimersByTime(PLAN_DEBOUNCE_MS);
    });
    expect(spy).toHaveBeenCalledTimes(2);

    // A newer change asks again while that request is still open; its answer comes first and
    // the slow older answer arrives afterwards without overwriting it.
    await render(backend, 7);
    await act(async () => {
      vi.advanceTimersByTime(PLAN_DEBOUNCE_MS);
    });
    expect(spy).toHaveBeenCalledTimes(3);
    pending[2](withNote("newer"));
    await flush();
    expect(host.textContent).toContain("newer");
    pending[1](withNote("stale"));
    await flush();
    expect(host.textContent).toContain("newer");
    expect(host.textContent).not.toContain("stale");
  });

  const button = (label: string) =>
    [...host.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.trim() === label,
    );

  function deferredPlans(backend: ReturnType<typeof createMockBackend>) {
    const pending: Array<(p: PublishPlan) => void> = [];
    const spy = vi
      .spyOn(backend, "publishPlan")
      .mockImplementation(() => new Promise<PublishPlan>((resolve) => pending.push(resolve)));
    return { pending, spy };
  }

  async function calmDown() {
    await act(async () => {
      vi.advanceTimersByTime(PLAN_DEBOUNCE_MS);
    });
  }

  it("does not let a command result replace a plan fetched after an edit", async () => {
    const backend = createMockBackend();
    const base = await backend.publishPlan("m5");
    // No public-repository block and nothing undecided: Publish sends at once, without a dialog.
    const withNote = (note: string): PublishPlan => ({
      ...base,
      summary: { ...base.summary, proposalsPending: 0 },
      blocks: [],
      notes: [note],
    });
    const { pending, spy } = deferredPlans(backend);
    let finish: (() => void) | undefined;
    vi.spyOn(backend, "publishMeeting").mockImplementation(
      () =>
        new Promise((resolve) => {
          finish = () => resolve({ plan: withNote("from-command"), queued: 1 });
        }),
    );

    await render(backend, 1);
    pending[0](withNote("first"));
    await flush();
    await act(async () => button("Publish")!.click());
    expect(finish).toBeDefined();

    await render(backend, 2);
    await calmDown();
    pending[1](withNote("after-edit"));
    await flush();
    expect(host.textContent).toContain("after-edit");

    await act(async () => finish!());
    await flush();
    expect(host.textContent).toContain("after-edit");
    expect(host.textContent).not.toContain("from-command");
    expect(spy).toHaveBeenCalledTimes(3);
  });

  it("asks before publishing while status changes are undecided", async () => {
    const backend = createMockBackend();
    const base = await backend.publishPlan("m5");
    expect(base.summary.proposalsPending).toBe(3);
    const publish = vi
      .spyOn(backend, "publishMeeting")
      .mockResolvedValue({ plan: base, queued: 1 });
    const { pending } = deferredPlans(backend);
    const inDialog = (label: string) =>
      [...document.body.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
        (b) => b.textContent?.trim() === label,
      );

    await render(backend, 1);
    pending[0]({ ...base, blocks: [] });
    await flush();

    await act(async () => button("Publish")!.click());
    expect(document.body.textContent).toContain("3 status changes are not decided.");
    expect(publish).not.toHaveBeenCalled();
    await act(async () => inDialog("Cancel")!.click());
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
    expect(publish).not.toHaveBeenCalled();

    await act(async () => button("Publish")!.click());
    await act(async () => inDialog("Publish anyway")!.click());
    await flush();
    expect(publish).toHaveBeenCalledTimes(1);
  });

  it("does not ask about undecided changes of an already published meeting", async () => {
    const backend = createMockBackend();
    const base = await backend.publishPlan("m5");
    const publish = vi
      .spyOn(backend, "publishMeeting")
      .mockResolvedValue({ plan: base, queued: 1 });
    const { pending } = deferredPlans(backend);

    await render(backend, 1);
    pending[0]({ ...base, locked: true, blocks: [] });
    await flush();

    await act(async () => button("Publish")!.click());
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
    expect(publish).toHaveBeenCalledTimes(1);
  });

  it("keeps Publish disabled while the plan is older than the last edit", async () => {
    const backend = createMockBackend();
    const base = await backend.publishPlan("m5");
    const { pending } = deferredPlans(backend);

    await render(backend, 1);
    pending[0](base);
    await flush();
    expect(button("Publish")!.disabled).toBe(false);

    await render(backend, 2);
    expect(button("Publish")!.disabled).toBe(true);
    await calmDown();
    expect(button("Publish")!.disabled).toBe(true);
    pending[1](base);
    await flush();
    expect(button("Publish")!.disabled).toBe(false);
  });

  it("keeps Update published disabled while the plan is older than the last edit", async () => {
    const backend = createMockBackend();
    const base = await backend.publishPlan("m5");
    const published: PublishPlan = {
      ...base,
      locked: true,
      update: {
        title: "Update",
        lines: [],
        notes: [],
        blocks: [],
        unsentChanges: true,
        busyCode: null,
        busyMessage: null,
      } as unknown as PublishPlan["update"],
    };
    const { pending } = deferredPlans(backend);

    await render(backend, 1);
    pending[0](published);
    await flush();
    expect(button("Update published...")!.disabled).toBe(false);

    await render(backend, 2);
    expect(button("Update published...")!.disabled).toBe(true);
    await calmDown();
    pending[1](published);
    await flush();
    expect(button("Update published...")!.disabled).toBe(false);
  });
});
