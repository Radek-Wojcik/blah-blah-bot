import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { RecorderPanel } from "../components/RecorderPanel";
import type { Backend } from "../ipc/backend";
import { createMockBackend } from "../ipc/mock";
import type { MeetingSummary } from "../ipc/types";
import { MeetingDetailView } from "./MeetingDetail";
import { ProjectDetailView } from "./ProjectDetail";
import { TranscriptView } from "./Transcript";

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

function makeMeeting(
  patch: Partial<MeetingSummary> & { id: string; title: string },
): MeetingSummary {
  return {
    startedUnixMs: Date.now() - 30 * 60_000,
    durationMs: 10 * 60_000,
    state: "stopped",
    trackCount: 2,
    screenshotCount: 1,
    job: null,
    cycleId: "NOMAD",
    ...patch,
  };
}

describe("Continue recording (N-37)", () => {
  it("shows Continue button only on the newest meeting with a recording and hides it on older or audio-less meetings", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const meetings: MeetingSummary[] = [
      makeMeeting({
        id: "m-newest",
        title: "Newest sync",
        startedUnixMs: Date.now() - 20 * 60_000,
        isLatestInProject: true,
      }),
      makeMeeting({
        id: "m-older",
        title: "Older sync",
        startedUnixMs: Date.now() - 4 * 3600_000,
        isLatestInProject: false,
      }),
    ];
    const backend: Backend = {
      ...base,
      listMeetings: async () => meetings,
    };
    const onContinueMeeting = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView
            cycleId="NOMAD"
            onBack={() => {}}
            onOpenMeeting={() => {}}
            onContinueMeeting={onContinueMeeting}
          />
        </BackendProvider>,
      );
    });
    await flush();

    const continueButtons = host.querySelectorAll<HTMLButtonElement>(
      'button[title="Continue recording into this meeting"]',
    );
    expect(continueButtons).toHaveLength(1);
    expect(continueButtons[0].disabled).toBe(false);

    // Click Continue on recent non-processing meeting -> goes straight to callback.
    await act(async () => {
      continueButtons[0].click();
    });
    expect(onContinueMeeting).toHaveBeenCalledWith({
      meetingId: "m-newest",
      title: "Newest sync",
      cycleId: "NOMAD",
      abortProcessing: false,
    });
  });

  it("hides Continue button when newest meeting has no recording (trackCount === 0)", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      listMeetings: async () => [
        makeMeeting({
          id: "m-empty",
          title: "Notes only",
          trackCount: 0,
          isLatestInProject: true,
        }),
      ],
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView
            cycleId="NOMAD"
            onBack={() => {}}
            onOpenMeeting={() => {}}
            onContinueMeeting={() => {}}
          />
        </BackendProvider>,
      );
    });
    await flush();

    expect(
      host.querySelectorAll('button[title="Continue recording into this meeting"]'),
    ).toHaveLength(0);
  });

  it("disables Continue button while another recording is active", async () => {
    const base = createMockBackend({ clockRate: 0, recording: true });
    const backend: Backend = {
      ...base,
      listMeetings: async () => [
        makeMeeting({
          id: "m-newest",
          title: "Newest sync",
          isLatestInProject: true,
        }),
      ],
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView
            cycleId="NOMAD"
            onBack={() => {}}
            onOpenMeeting={() => {}}
            onContinueMeeting={() => {}}
          />
        </BackendProvider>,
      );
    });
    await flush();

    const btn = host.querySelector<HTMLButtonElement>(
      'button[title="Continue recording into this meeting"]',
    );
    expect(btn).not.toBeNull();
    expect(btn!.disabled).toBe(true);
  });

  it("asks 'Stop processing and continue recording?' when meeting is currently processing", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      listMeetings: async () => [
        makeMeeting({
          id: "m-proc",
          title: "Processing meeting",
          job: "running",
          isLatestInProject: true,
        }),
      ],
    };
    const onContinueMeeting = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView
            cycleId="NOMAD"
            onBack={() => {}}
            onOpenMeeting={() => {}}
            onContinueMeeting={onContinueMeeting}
          />
        </BackendProvider>,
      );
    });
    await flush();

    const btn = document.body.querySelector<HTMLButtonElement>(
      'button[title="Continue recording into this meeting"]',
    )!;
    await act(async () => {
      btn.click();
    });
    expect(onContinueMeeting).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("Stop processing and continue recording?");

    const confirmBtn = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).find(
      (b) => b.textContent?.trim() === "Stop and continue",
    )!;
    await act(async () => {
      confirmBtn.click();
    });
    expect(onContinueMeeting).toHaveBeenCalledWith({
      meetingId: "m-proc",
      title: "Processing meeting",
      cycleId: "NOMAD",
      abortProcessing: true,
    });
  });

  it("warns when more than 24 hours have passed since the meeting ended", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      listMeetings: async () => [
        makeMeeting({
          id: "m-old-latest",
          title: "Yesterday sync",
          startedUnixMs: Date.now() - 30 * 3600_000,
          durationMs: 30 * 60_000,
          isLatestInProject: true,
        }),
      ],
    };
    const onContinueMeeting = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView
            cycleId="NOMAD"
            onBack={() => {}}
            onOpenMeeting={() => {}}
            onContinueMeeting={onContinueMeeting}
          />
        </BackendProvider>,
      );
    });
    await flush();

    const btn = document.body.querySelector<HTMLButtonElement>(
      'button[title="Continue recording into this meeting"]',
    )!;
    await act(async () => {
      btn.click();
    });
    expect(onContinueMeeting).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("More than 24 hours have passed");

    const confirmBtn = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).find(
      (b) => b.textContent?.trim() === "Continue anyway",
    )!;
    await act(async () => {
      confirmBtn.click();
    });
    expect(onContinueMeeting).toHaveBeenCalledWith({
      meetingId: "m-old-latest",
      title: "Yesterday sync",
      cycleId: "NOMAD",
      abortProcessing: false,
    });
  });

  it("RecorderPanel starts continuation recording via backend.continueRecording", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const continueSpy = vi.fn(async () => {});
    const backend: Backend = {
      ...base,
      getMeeting: async (id) => ({
        summary: makeMeeting({ id, title: "ORBIT weekly sync", isLatestInProject: true }),
        tracks: [],
        screenshots: [],
      }),
      continueRecording: continueSpy,
    };
    const onClearContinue = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel
            compact={false}
            cycleId="NOMAD"
            continueTarget={{
              meetingId: "m5",
              title: "ORBIT weekly sync",
              cycleId: "NOMAD",
              abortProcessing: true,
            }}
            onClearContinue={onClearContinue}
          />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.textContent).toContain("Continuing recording into ORBIT weekly sync");
    const recordBtn = Array.from(host.querySelectorAll<HTMLButtonElement>("button")).find(
      (b) => b.textContent?.trim() === "Continue recording",
    )!;
    expect(recordBtn.disabled).toBe(false);

    await act(async () => {
      recordBtn.click();
    });
    await flush();

    expect(continueSpy).toHaveBeenCalledTimes(1);
    expect(continueSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        meetingId: "m5",
        abortProcessing: true,
      }),
    );
    expect(onClearContinue).toHaveBeenCalledTimes(1);
  });

  it("RecorderPanel asks to stop processing when the backend reports processing_active", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const continueSpy = vi
      .fn()
      .mockRejectedValueOnce({ code: "processing_active", message: "Stop processing?" })
      .mockResolvedValueOnce(undefined);
    const backend: Backend = { ...base, continueRecording: continueSpy };
    const onClearContinue = vi.fn();
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel
            compact={false}
            cycleId="NOMAD"
            continueTarget={{
              meetingId: "m6",
              title: "Weekly",
              cycleId: "NOMAD",
              abortProcessing: false,
            }}
            onClearContinue={onClearContinue}
          />
        </BackendProvider>,
      );
    });
    await flush();
    const find = (label: string) =>
      Array.from(host.querySelectorAll<HTMLButtonElement>("button")).find(
        (b) => b.textContent?.trim() === label,
      )!;
    await act(async () => {
      find("Continue recording").click();
    });
    await flush();
    expect(host.textContent).toContain("Stop processing and continue recording?");
    expect(onClearContinue).not.toHaveBeenCalled();
    await act(async () => {
      find("Stop and continue").click();
    });
    await flush();
    expect(continueSpy).toHaveBeenLastCalledWith(
      expect.objectContaining({ meetingId: "m6", abortProcessing: true }),
    );
    expect(onClearContinue).toHaveBeenCalledTimes(1);
  });

  it("TranscriptView renders continuation divider at the continuation offset", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      getTranscript: async () => ({
        meetingId: "m5",
        language: "en",
        speakers: [{ id: "user", label: "You", kind: "user" }],
        segments: [
          {
            id: 0,
            track: "mic",
            speaker: "user",
            startMs: 500,
            endMs: 1500,
            text: "First part",
            originalText: null,
            excluded: false,
          },
          {
            id: 1,
            track: "mic-2",
            speaker: "user",
            startMs: 12_000,
            endMs: 14_000,
            text: "Second part",
            originalText: null,
            excluded: false,
          },
        ],
        screenshots: [],
        continuations: [10_000],
      }),
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m5" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const divider = host.querySelector(".continuation-divider");
    expect(divider).not.toBeNull();
    expect(divider!.textContent).toContain("Recording continued at 0:10");
  });

  it("N-9: hides Continue in ProjectDetail and MeetingDetail once a meeting is published", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const publishedMeeting = makeMeeting({
      id: "m-pub",
      title: "Published sync",
      job: "done",
      isLatestInProject: true,
      publishLocked: true,
      reportUrl: "https://github.com/org/repo/blob/main/report.md",
    });
    const backend: Backend = {
      ...base,
      listMeetings: async () => [publishedMeeting],
      getMeeting: async () => ({
        summary: publishedMeeting,
        tracks: [],
        screenshots: [],
      }),
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView
            cycleId="NOMAD"
            onBack={() => {}}
            onOpenMeeting={() => {}}
            onContinueMeeting={() => {}}
          />
        </BackendProvider>,
      );
    });
    await flush();
    expect(
      host.querySelectorAll('button[title="Continue recording into this meeting"]'),
    ).toHaveLength(0);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MeetingDetailView
            meetingId="m-pub"
            onBack={() => {}}
            onOpenQueue={() => {}}
            onContinueMeeting={() => {}}
          />
        </BackendProvider>,
      );
    });
    await flush();
    expect(
      host.querySelectorAll('button[title="Continue recording into this meeting"]'),
    ).toHaveLength(0);
  });

  it("N-9: RecorderPanel clears continuation mode automatically when the target meeting is published", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const publishedSummary = makeMeeting({
      id: "m-pub",
      title: "Published sync",
      job: "done",
      isLatestInProject: true,
      publishLocked: true,
    });
    const backend: Backend = {
      ...base,
      getMeeting: async () => ({
        summary: publishedSummary,
        tracks: [],
        screenshots: [],
      }),
    };
    const onClearContinue = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel
            compact={false}
            cycleId="NOMAD"
            continueTarget={{
              meetingId: "m-pub",
              title: "Published sync",
              cycleId: "NOMAD",
              abortProcessing: false,
            }}
            onClearContinue={onClearContinue}
          />
        </BackendProvider>,
      );
    });
    await flush();

    expect(onClearContinue).toHaveBeenCalledTimes(1);
    expect(host.textContent).not.toContain("Continuing recording into Published sync");
  });

  it("N-9: the published check does not re-subscribe when the callback identity changes and shows a notice", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const publishedSummary = makeMeeting({
      id: "m-pub2",
      title: "Published sync",
      job: "done",
      isLatestInProject: true,
      publishLocked: true,
    });
    const getMeeting = vi.fn(async () => ({
      summary: publishedSummary,
      tracks: [],
      screenshots: [],
    }));
    const backend: Backend = { ...base, getMeeting };
    const target = {
      meetingId: "m-pub2",
      title: "Published sync",
      cycleId: "NOMAD",
      abortProcessing: false,
    };
    const renderPanel = (cb: () => void) => (
      <BackendProvider value={backend}>
        <RecorderPanel
          compact={false}
          cycleId="NOMAD"
          continueTarget={target}
          onClearContinue={cb}
        />
      </BackendProvider>
    );
    const first = vi.fn();
    await act(async () => {
      root.render(renderPanel(first));
    });
    await flush();
    const calls = getMeeting.mock.calls.length;
    const second = vi.fn();
    await act(async () => {
      root.render(renderPanel(second));
    });
    await flush();
    expect(getMeeting.mock.calls.length).toBe(calls);
    expect(first).toHaveBeenCalledTimes(1);
    expect(host.textContent).toContain(
      "This meeting was published; continuing it is no longer possible.",
    );
  });
});
