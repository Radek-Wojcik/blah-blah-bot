import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "./backend-context";
import { queueJobStatesSignature, useMeetings } from "./hooks";
import type { Backend } from "./ipc/backend";
import type { JobState, QueueState } from "./ipc/types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function queueOf(jobs: Array<{ meetingId: string; state: JobState; progress?: number }>) {
  return { jobs: jobs.map((j) => ({ progress: 0, ...j })) } as unknown as QueueState;
}

let host: HTMLDivElement | null = null;
afterEach(() => {
  host?.remove();
  host = null;
});

async function mountMeetings() {
  let queueCb: ((q: QueueState) => void) | null = null;
  const listMeetings = vi.fn(async () => []);
  const none = async () => () => {};
  const backend = {
    listMeetings,
    onMeetingsChanged: vi.fn(none),
    onOutboxChanged: vi.fn(none),
    onQueueChanged: vi.fn(async (cb: (q: QueueState) => void) => {
      queueCb = cb;
      return () => {};
    }),
  } as unknown as Backend;
  function Probe() {
    useMeetings();
    return null;
  }
  host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <Probe />
      </BackendProvider>,
    );
  });
  const emit = async (q: QueueState) => {
    await act(async () => {
      queueCb?.(q);
    });
  };
  return { listMeetings, emit, root };
}

describe("queueJobStatesSignature", () => {
  it("ignores progress and order, tracks state", () => {
    const a = queueOf([
      { meetingId: "a", state: "running", progress: 0.1 },
      { meetingId: "b", state: "queued" },
    ]);
    const b = queueOf([
      { meetingId: "b", state: "queued" },
      { meetingId: "a", state: "running", progress: 0.9 },
    ]);
    expect(queueJobStatesSignature(a)).toBe(queueJobStatesSignature(b));
    expect(queueJobStatesSignature(a)).not.toBe(
      queueJobStatesSignature(queueOf([{ meetingId: "a", state: "done" }])),
    );
  });
});

describe("useMeetings queue events", () => {
  it("reloads on a job state change but not on progress-only ticks", async () => {
    const { listMeetings, emit, root } = await mountMeetings();
    expect(listMeetings).toHaveBeenCalledTimes(1);
    await emit(queueOf([{ meetingId: "a", state: "running", progress: 0.1 }]));
    expect(listMeetings).toHaveBeenCalledTimes(2);
    await emit(queueOf([{ meetingId: "a", state: "running", progress: 0.5 }]));
    await emit(queueOf([{ meetingId: "a", state: "running", progress: 0.9 }]));
    expect(listMeetings).toHaveBeenCalledTimes(2);
    await emit(queueOf([{ meetingId: "a", state: "done", progress: 1 }]));
    expect(listMeetings).toHaveBeenCalledTimes(3);
    await act(async () => root.unmount());
  });
});
