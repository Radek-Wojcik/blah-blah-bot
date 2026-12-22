// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { MeetingSummary } from "../ipc/types";
import { MeetingRowCard, ProjectDetailView } from "./ProjectDetail";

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
  it("does not render a separate Neutral summary button and hides Reprocess when published or locked", async () => {
    const backend = createMockBackend();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ job: "done", hasDraft: true, publishLocked: true })}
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

    const buttons = Array.from(host.querySelectorAll("button")).map((b) => b.textContent?.trim());
    expect(buttons.some((t) => t?.includes("Neutral summary"))).toBe(false);
    expect(buttons.includes("Reprocess")).toBe(false);

    // Unlocked done meeting still shows Reprocess.
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ job: "done", hasDraft: true, publishLocked: false })}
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
    const unlockedButtons = Array.from(host.querySelectorAll("button")).map((b) =>
      b.textContent?.trim(),
    );
    expect(unlockedButtons.includes("Reprocess")).toBe(true);
  });

  it("BUG-41: does not render Don't create tasks checkbox in meeting rows, but keeps the No tasks tag", async () => {
    const backend = createMockBackend();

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

    expect(host.querySelector('input[type="checkbox"]')).toBeNull();
    expect(host.textContent).not.toContain("Don't create tasks");
    expect(host.textContent).not.toContain("No tasks");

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

    expect(host.querySelector('input[type="checkbox"]')).toBeNull();
    expect(host.textContent).not.toContain("Don't create tasks");
    expect(host.textContent).toContain("No tasks");
  });

  it("N-11: renders Published badge next to Processed badge for published meetings", async () => {
    const backend = createMockBackend();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({ job: "done", publishLocked: false, reportUrl: null })}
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
    const unpublishedBadges = Array.from(host.querySelectorAll(".badge")).map((b) =>
      b.textContent?.trim(),
    );
    expect(unpublishedBadges).toContain("Processed");
    expect(unpublishedBadges).not.toContain("Published");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ul>
            <MeetingRowCard
              meeting={makeMeeting({
                job: "done",
                publishLocked: true,
                reportUrl: "https://github.com/org/repo/blob/main/report.md",
              })}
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
    const publishedBadges = Array.from(host.querySelectorAll(".badge")).map((b) =>
      b.textContent?.trim(),
    );
    const processedIdx = publishedBadges.indexOf("Processed");
    const publishedIdx = publishedBadges.indexOf("Published");
    expect(processedIdx).toBeGreaterThanOrEqual(0);
    expect(publishedIdx).toBe(processedIdx + 1);
  });

  it("BUG-34: clicking Reprocess on a processed meeting opens confirmation and invokes backend.processMeeting", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const processSpy = vi.spyOn(base, "processMeeting").mockResolvedValue(undefined);
    const backend = {
      ...base,
      listMeetings: async () => [
        makeMeeting({ id: "m-done", title: "Done sync", cycleId: "NOMAD", job: "done" }),
      ],
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={() => {}} onOpenMeeting={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const reprocessBtn = Array.from(
      document.body.querySelectorAll<HTMLButtonElement>("button"),
    ).find((b) => b.textContent?.trim() === "Reprocess");
    expect(reprocessBtn).toBeTruthy();
    expect(reprocessBtn!.disabled).toBe(false);
    expect(reprocessBtn!.getAttribute("title")).toContain("Analyze this meeting again");

    await act(async () => {
      reprocessBtn!.click();
    });
    await flush();

    expect(document.body.textContent).toContain("Reprocess meeting?");
    expect(document.body.textContent).toContain("What it does:");
    expect(document.body.textContent).toContain("When to use it:");
    expect(document.body.textContent).toContain("What is kept:");
    const modalConfirmBtn = Array.from(
      document.body.querySelectorAll<HTMLButtonElement>('[role="dialog"] button'),
    ).find((b) => b.textContent?.trim() === "Reprocess");
    expect(modalConfirmBtn).toBeTruthy();

    await act(async () => {
      modalConfirmBtn!.click();
    });
    await flush();

    expect(processSpy).toHaveBeenCalledTimes(1);
    expect(processSpy).toHaveBeenCalledWith("m-done");
  });
});
