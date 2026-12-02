import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { SOURCES_POLL_INTERVAL_MS } from "../hooks";
import { createMockBackend } from "../ipc/mock";
import type { SourceInfo } from "../ipc/types";
import { RecordView } from "../views/RecordView";
import { RecorderPanel } from "./RecorderPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

async function flushMicrotasks(ticks = 6) {
  for (let i = 0; i < ticks; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

function setDocumentHidden(hidden: boolean) {
  Object.defineProperty(document, "hidden", {
    configurable: true,
    get: () => hidden,
  });
  document.dispatchEvent(new Event("visibilitychange"));
}

beforeEach(() => {
  vi.useFakeTimers();
  setDocumentHidden(false);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  setDocumentHidden(false);
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("RecorderPanel source refresh and polling", () => {
  it("renders a refresh icon button next to Sources with a loading state and immediate reload", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    let currentSources: SourceInfo[] = [
      { id: "mic:default", kind: "microphone", label: "Microphone (USB)", active: true },
    ];
    let resolveDeferred: ((s: SourceInfo[]) => void) | null = null;
    const listSpy = vi.spyOn(backend, "listSources").mockImplementation(() => {
      if (listSpy.mock.calls.length === 2) {
        return new Promise<SourceInfo[]>((resolve) => {
          resolveDeferred = resolve;
        });
      }
      return Promise.resolve(currentSources);
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });
    await flushMicrotasks();

    expect(listSpy).toHaveBeenCalledTimes(1);
    const refreshBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Refresh sources"]',
    )!;
    expect(refreshBtn).not.toBeNull();
    expect(refreshBtn.querySelector("svg")).not.toBeNull();
    expect(refreshBtn.disabled).toBe(false);
    expect(host.textContent).not.toContain("Zoom");

    // Click refresh: enters loading state while listSources() is pending.
    currentSources = [
      ...currentSources,
      { id: "app:9001", kind: "application", label: "Zoom", active: true, meetingApp: true },
    ];
    await act(async () => {
      refreshBtn.click();
    });
    expect(listSpy).toHaveBeenCalledTimes(2);
    expect(refreshBtn.getAttribute("aria-disabled")).toBe("true");
    expect(refreshBtn.getAttribute("aria-busy")).toBe("true");
    // The click guard ignores clicks while a refresh is pending.
    await act(async () => {
      refreshBtn.click();
    });
    expect(listSpy).toHaveBeenCalledTimes(2);
    expect(refreshBtn.querySelector("svg")?.getAttribute("data-spinning")).toBe("true");

    // Resolve deferred reload: loading state clears and new app appears.
    await act(async () => {
      resolveDeferred!(currentSources);
      await Promise.resolve();
    });
    await flushMicrotasks();

    expect(refreshBtn.getAttribute("aria-disabled")).toBe("false");
    expect(refreshBtn.getAttribute("aria-busy")).toBe("false");
    expect(host.textContent).toContain("Zoom");
  });

  it("resets the refreshing state when listSources() fails", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const listSpy = vi.spyOn(backend, "listSources").mockImplementation(() => {
      if (listSpy.mock.calls.length === 2) return Promise.reject(new Error("boom"));
      return Promise.resolve([]);
    });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });
    await flushMicrotasks();
    const btn = host.querySelector<HTMLButtonElement>('button[aria-label="Refresh sources"]')!;
    await act(async () => {
      btn.click();
    });
    await flushMicrotasks();
    expect(listSpy).toHaveBeenCalledTimes(2);
    expect(btn.getAttribute("aria-disabled")).toBe("false");
    expect(btn.getAttribute("aria-busy")).toBe("false");
  });

  it("does not start overlapping polls while a listing is pending", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const listSpy = vi.spyOn(backend, "listSources").mockImplementation(() => {
      if (listSpy.mock.calls.length === 2) return new Promise<SourceInfo[]>(() => {});
      return Promise.resolve([]);
    });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });
    await flushMicrotasks();
    await act(async () => {
      vi.advanceTimersByTime(SOURCES_POLL_INTERVAL_MS);
    });
    expect(listSpy).toHaveBeenCalledTimes(2);
    await act(async () => {
      vi.advanceTimersByTime(SOURCES_POLL_INTERVAL_MS * 3);
    });
    expect(listSpy).toHaveBeenCalledTimes(2);
  });

  it("clears the poll timer and visibility listener on unmount", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const listSpy = vi.spyOn(backend, "listSources").mockResolvedValue([]);
    const removeSpy = vi.spyOn(document, "removeEventListener");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });
    await flushMicrotasks();
    expect(listSpy).toHaveBeenCalledTimes(1);
    act(() => root.unmount());
    expect(removeSpy.mock.calls.some(([type]) => type === "visibilitychange")).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
    await act(async () => {
      vi.advanceTimersByTime(SOURCES_POLL_INTERVAL_MS * 3);
    });
    document.dispatchEvent(new Event("visibilitychange"));
    expect(listSpy).toHaveBeenCalledTimes(1);
    root = createRoot(host);
  });

  it("polls sources every 5s while idle and pauses when the window is hidden", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    let currentSources: SourceInfo[] = [
      { id: "mic:default", kind: "microphone", label: "Microphone (USB)", active: true },
    ];
    const listSpy = vi
      .spyOn(backend, "listSources")
      .mockImplementation(() => Promise.resolve(currentSources));

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });
    await flushMicrotasks();
    expect(listSpy).toHaveBeenCalledTimes(1);

    // Advance 5s while visible: polls and picks up newly opened app.
    currentSources = [
      ...currentSources,
      { id: "app:4242", kind: "application", label: "Slack", active: true, meetingApp: true },
    ];
    await act(async () => {
      vi.advanceTimersByTime(SOURCES_POLL_INTERVAL_MS);
    });
    await flushMicrotasks();
    expect(listSpy).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain("Slack");

    // Hide the window: polling must pause across multiple intervals.
    await act(async () => {
      setDocumentHidden(true);
      vi.advanceTimersByTime(SOURCES_POLL_INTERVAL_MS * 3);
    });
    await flushMicrotasks();
    expect(listSpy).toHaveBeenCalledTimes(2);

    // Show the window again: immediately refreshes and resumes periodic polling.
    await act(async () => {
      setDocumentHidden(false);
    });
    await flushMicrotasks();
    expect(listSpy).toHaveBeenCalledTimes(3);

    await act(async () => {
      vi.advanceTimersByTime(SOURCES_POLL_INTERVAL_MS);
    });
    await flushMicrotasks();
    expect(listSpy).toHaveBeenCalledTimes(4);
  });

  it("polls while recording so a newly opened app becomes addable live and explains tab extension note", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    let currentSources: SourceInfo[] = [
      { id: "mic:default", kind: "microphone", label: "Microphone (USB)", active: true },
    ];
    const listSpy = vi
      .spyOn(backend, "listSources")
      .mockImplementation(() => Promise.resolve(currentSources));

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecordView />
        </BackendProvider>,
      );
    });
    await flushMicrotasks();

    // Start recording with only the microphone.
    const recordBtn = host.querySelector<HTMLButtonElement>("button.btn-record")!;
    await act(async () => {
      recordBtn.click();
    });
    await flushMicrotasks();

    expect((await backend.recordingState()).status).toBe("recording");
    expect(host.querySelector("#recorder-add-source")).toBeNull();
    expect(host.textContent).toContain("browser extension");

    // Open a new app while recording and advance one poll interval.
    const callsBeforePoll = listSpy.mock.calls.length;
    currentSources = [
      ...currentSources,
      { id: "app:7777", kind: "application", label: "Teams", active: true, meetingApp: true },
    ];
    await act(async () => {
      vi.advanceTimersByTime(SOURCES_POLL_INTERVAL_MS);
    });
    await flushMicrotasks();

    expect(listSpy.mock.calls.length).toBeGreaterThan(callsBeforePoll);
    const addSelect = host.querySelector<HTMLSelectElement>("#recorder-add-source");
    expect(addSelect).not.toBeNull();
    const options = Array.from(addSelect!.options).map((o) => o.textContent);
    expect(options).toContain("Teams");
  });
});
