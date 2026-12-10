// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { MeetingSummary } from "../ipc/types";
import { MeetingRowCard } from "./ProjectDetail";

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
});

async function flush() {
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0));
  });
}

function makeMeeting(patch: Partial<MeetingSummary> = {}): MeetingSummary {
  return {
    id: "m5",
    title: "Weekly Sync",
    startedUnixMs: Date.UTC(2026, 10, 16, 10, 0, 0),
    durationMs: 120_000,
    state: "stopped",
    trackCount: 2,
    screenshotCount: 1,
    job: "done",
    hasDraft: true,
    skipTasks: false,
    ...patch,
  };
}

describe("MeetingRowCard (W-3 & W-5)", () => {
  it("disables Neutral summary (.md) with a hint when draft is missing, and saves via dialog when ready", async () => {
    const backend = createMockBackend({
      pick: { save: "C:\\Notes\\weekly-sync-summary.md" },
    });
    const saveNeutralSpy = vi.spyOn(backend, "saveNeutralSummaryAs");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ job: null, hasDraft: false })}
              recordingMeetingId={null}
              onOpen={() => {}}
              onProcess={() => {}}
              onRecover={() => {}}
              onDelete={() => {}}
            />
          </ul>
        </BackendProvider>,
      );
    });

    const disabledBtn = Array.from(host.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("Neutral summary (.md)"),
    );
    expect(disabledBtn).toBeTruthy();
    expect(disabledBtn?.disabled).toBe(true);
    expect(disabledBtn?.title).toContain("draft");

    // Re-render with a draft present.
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ job: "done", hasDraft: true })}
              recordingMeetingId={null}
              onOpen={() => {}}
              onProcess={() => {}}
              onRecover={() => {}}
              onDelete={() => {}}
            />
          </ul>
        </BackendProvider>,
      );
    });

    const enabledBtn = Array.from(host.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("Neutral summary (.md)"),
    );
    expect(enabledBtn?.disabled).toBe(false);
    await act(async () => {
      enabledBtn!.click();
    });
    await flush();

    expect(saveNeutralSpy).toHaveBeenCalledWith("m5", "C:\\Notes\\weekly-sync-summary.md");
    expect(host.textContent).toContain(
      "Saved neutral summary to C:\\Notes\\weekly-sync-summary.md",
    );
  });

  it("toggles Don't create tasks per recording, supports undo, and shows errors", async () => {
    const backend = createMockBackend();
    const skipSpy = vi.spyOn(backend, "setMeetingSkipTasks").mockResolvedValue(undefined);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ skipTasks: false })}
              recordingMeetingId={null}
              onOpen={() => {}}
              onProcess={() => {}}
              onRecover={() => {}}
              onDelete={() => {}}
            />
          </ul>
        </BackendProvider>,
      );
    });

    const checkbox = host.querySelector<HTMLInputElement>('input[type="checkbox"]');
    expect(checkbox).toBeTruthy();
    expect(checkbox?.checked).toBe(false);
    expect(checkbox?.disabled).toBe(false);
    expect(host.textContent).toContain("Don't create tasks");

    await act(async () => {
      checkbox!.click();
    });
    await flush();
    expect(skipSpy).toHaveBeenCalledWith("m5", true);
    await expect(skipSpy.mock.results[0].value).resolves.toBeUndefined();
    expect(host.querySelector('[role="alert"]')).toBeNull();

    // Re-render with skipTasks: true and uncheck (undo).
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ skipTasks: true })}
              recordingMeetingId={null}
              onOpen={() => {}}
              onProcess={() => {}}
              onRecover={() => {}}
              onDelete={() => {}}
            />
          </ul>
        </BackendProvider>,
      );
    });
    expect(host.textContent).toContain("No tasks");
    const checkedBox = host.querySelector<HTMLInputElement>('input[type="checkbox"]');
    expect(checkedBox?.checked).toBe(true);
    await act(async () => {
      checkedBox!.click();
    });
    await flush();
    expect(skipSpy).toHaveBeenCalledWith("m5", false);
    await expect(skipSpy.mock.results[1].value).resolves.toBeUndefined();

    // Error handling: failed toggle shows an alert without hiding neutral-summary errors.
    skipSpy.mockRejectedValueOnce(new Error("meeting is busy"));
    await act(async () => {
      checkedBox!.click();
    });
    await flush();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("meeting is busy");
  });

  it("disables Don't create tasks with tooltip for published or processing meetings", async () => {
    const backend = createMockBackend();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ publishLocked: true })}
              recordingMeetingId={null}
              onOpen={() => {}}
              onProcess={() => {}}
              onRecover={() => {}}
              onDelete={() => {}}
            />
          </ul>
        </BackendProvider>,
      );
    });
    const pubBox = host.querySelector<HTMLInputElement>('input[type="checkbox"]');
    expect(pubBox?.disabled).toBe(true);
    expect(pubBox?.title).toContain("published");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ job: "running", hasDraft: false })}
              recordingMeetingId={null}
              onOpen={() => {}}
              onProcess={() => {}}
              onRecover={() => {}}
              onDelete={() => {}}
            />
          </ul>
        </BackendProvider>,
      );
    });
    const runBox = host.querySelector<HTMLInputElement>('input[type="checkbox"]');
    expect(runBox?.disabled).toBe(true);
    expect(runBox?.title).toContain("processing");
  });
});
