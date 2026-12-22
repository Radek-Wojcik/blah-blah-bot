// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { TranscriptData } from "../ipc/types";
import { buildTimeline } from "../processing";
import { filterTranscriptTimeline, toggleSpeakerSelection, TranscriptView } from "./Transcript";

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

describe("TranscriptView (W-2 & W-4)", () => {
  it("downloads the transcript as .md via the save dialog", async () => {
    const backend = createMockBackend({
      pick: { save: "C:\\Notes\\sync-transcript.md" },
    });
    const saveFileSpy = vi.spyOn(backend, "saveFileAs");
    const saveTranscriptSpy = vi.spyOn(backend, "saveTranscriptAs");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m5" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const btn = Array.from(host.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("Download transcript (.md)"),
    );
    expect(btn).toBeTruthy();
    expect(btn?.disabled).toBe(false);

    await act(async () => {
      btn!.click();
    });
    await flush();

    expect(saveFileSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        defaultName: "Transcript-Nomad-rover-2026-11-13.md",
        extension: "md",
        title: "Save transcript",
      }),
    );
    expect(saveTranscriptSpy).toHaveBeenCalledWith("m5", "C:\\Notes\\sync-transcript.md");
    expect(host.textContent).toContain("Saved transcript to C:\\Notes\\sync-transcript.md");
  });

  it("does nothing when save dialog is cancelled and shows alert on export error", async () => {
    const backend = createMockBackend({ pick: { save: null } });
    const saveTranscriptSpy = vi.spyOn(backend, "saveTranscriptAs");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m5" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const btn = Array.from(host.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("Download transcript (.md)"),
    );
    await act(async () => {
      btn!.click();
    });
    await flush();
    expect(saveTranscriptSpy).not.toHaveBeenCalled();
    expect(host.querySelector('[role="alert"]')).toBeNull();

    // Now simulate a save error.
    vi.spyOn(backend, "saveFileAs").mockResolvedValueOnce("C:\\Notes\\out.md");
    saveTranscriptSpy.mockRejectedValueOnce(new Error("disk full"));
    await act(async () => {
      btn!.click();
    });
    await flush();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("disk full");
  });

  it("enlarges transcript screenshots in an accessible lightbox modal and closes on Esc, Close, or backdrop", async () => {
    const backend = createMockBackend();
    vi.spyOn(backend, "meetingImage").mockResolvedValue("data:image/png;base64,AAAA");
    vi.spyOn(backend, "getTranscript").mockResolvedValue({
      meetingId: "m5",
      language: "en",
      speakers: [{ id: "mic:SPEAKER_00", label: "Alice", kind: "voice" }],
      segments: [
        {
          id: 1,
          startMs: 0,
          endMs: 3000,
          track: "mic",
          speaker: "mic:SPEAKER_00",
          text: "Look at this architecture slide.",
          originalText: null,
          excluded: false,
        },
      ],
      screenshots: [
        {
          file: "img/slide-1.png",
          offsetMs: 2000,
          description: "Architecture diagram",
        },
      ],
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m5" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const thumbBtn = host.querySelector<HTMLButtonElement>(".shot-thumb-btn");
    expect(thumbBtn).toBeTruthy();
    expect(thumbBtn?.getAttribute("aria-label")).toContain("Enlarge screenshot");

    // Open lightbox on click.
    await act(async () => {
      thumbBtn!.click();
    });
    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"].lightbox-backdrop');
    expect(dialog).toBeTruthy();
    expect(dialog?.getAttribute("aria-modal")).toBe("true");
    expect(dialog?.querySelector(".lightbox-img")).toBeTruthy();

    // Close on Escape (and verify focus returns to trigger button).
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(document.body.querySelector('[role="dialog"].lightbox-backdrop')).toBeNull();
    expect(document.activeElement).toBe(thumbBtn);

    // Re-open and close via the Close button.
    await act(async () => {
      thumbBtn!.click();
    });
    const closeBtn = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Close",
    );
    expect(closeBtn).toBeTruthy();
    await act(async () => {
      closeBtn!.click();
    });
    expect(document.body.querySelector('[role="dialog"].lightbox-backdrop')).toBeNull();
    expect(document.activeElement).toBe(thumbBtn);

    // Re-open and close by clicking backdrop.
    await act(async () => {
      thumbBtn!.click();
    });
    const dialogAgain = document.body.querySelector<HTMLElement>(
      '[role="dialog"].lightbox-backdrop',
    );
    expect(dialogAgain).toBeTruthy();
    await act(async () => {
      dialogAgain!.click();
    });
    expect(document.body.querySelector('[role="dialog"].lightbox-backdrop')).toBeNull();
  });

  it("reloads speaker labels when draft-changed fires after naming speakers", async () => {
    const backend = createMockBackend();
    let draftListener: ((meetingId: string) => void) | undefined;
    vi.spyOn(backend, "onDraftChanged").mockImplementation(async (cb) => {
      draftListener = cb;
      return () => {
        draftListener = undefined;
      };
    });
    const getTranscript = vi
      .spyOn(backend, "getTranscript")
      .mockResolvedValueOnce({
        meetingId: "m5",
        language: "en",
        speakers: [{ id: "system:SPEAKER_03", label: "Speaker 4", kind: "voice" }],
        segments: [
          {
            id: 1,
            startMs: 0,
            endMs: 3000,
            track: "system",
            speaker: "system:SPEAKER_03",
            text: "I will deploy the release.",
            originalText: null,
            excluded: false,
          },
        ],
        screenshots: [],
        continuations: [],
      })
      .mockResolvedValueOnce({
        meetingId: "m5",
        language: "en",
        speakers: [{ id: "system:SPEAKER_03", label: "Bob Example", kind: "voice" }],
        segments: [
          {
            id: 1,
            startMs: 0,
            endMs: 3000,
            track: "system",
            speaker: "system:SPEAKER_03",
            text: "I will deploy the release.",
            originalText: null,
            excluded: false,
          },
        ],
        screenshots: [],
        continuations: [],
      });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m5" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.textContent).toContain("Speaker 4");
    expect(host.textContent).not.toContain("Bob Example");

    await act(async () => {
      draftListener?.("m5");
    });
    await flush();

    expect(getTranscript).toHaveBeenCalledTimes(2);
    expect(host.textContent).toContain("Bob Example");
    expect(host.textContent).not.toContain("Speaker 4");
  });

  it("ignores a stale transcript response that arrives after a newer one", async () => {
    const backend = createMockBackend();
    let draftListener: ((meetingId: string) => void) | undefined;
    vi.spyOn(backend, "onDraftChanged").mockImplementation(async (cb) => {
      draftListener = cb;
      return () => {
        draftListener = undefined;
      };
    });
    const make = (label: string) => ({
      meetingId: "m6",
      language: "en",
      speakers: [{ id: "system:SPEAKER_03", label, kind: "voice" as const }],
      segments: [],
      screenshots: [],
      continuations: [],
    });
    let resolveFirst: ((v: ReturnType<typeof make>) => void) | undefined;
    vi.spyOn(backend, "getTranscript")
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveFirst = resolve;
          }),
      )
      .mockResolvedValueOnce(make("Bob Example"));

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m6" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await act(async () => {
      draftListener?.("m6");
    });
    await flush();
    await act(async () => {
      resolveFirst?.(make("Speaker 4"));
    });
    await flush();

    expect(host.textContent).toContain("Bob Example");
    expect(host.textContent).not.toContain("Speaker 4");
  });
});

function makeMultiSpeakerTranscript(): TranscriptData {
  return {
    meetingId: "m-filter",
    language: "en",
    speakers: [
      { id: "mic:YOU", label: "You", kind: "user" },
      { id: "system:SPEAKER_01", label: "Alice", kind: "voice" },
      { id: "system:SPEAKER_02", label: "Bob", kind: "voice" },
    ],
    segments: [
      {
        id: 1,
        startMs: 0,
        endMs: 2000,
        track: "mic",
        speaker: "mic:YOU",
        text: "Welcome everyone.",
        originalText: null,
        excluded: false,
      },
      {
        id: 2,
        startMs: 3000,
        endMs: 6000,
        track: "system",
        speaker: "system:SPEAKER_01",
        text: "Alice reporting backend status.",
        originalText: null,
        excluded: false,
      },
      {
        id: 3,
        startMs: 7000,
        endMs: 9000,
        track: "system",
        speaker: "system:SPEAKER_02",
        text: "Bob sharing QA update.",
        originalText: null,
        excluded: false,
      },
      {
        id: 4,
        startMs: 10000,
        endMs: 12000,
        track: "system",
        speaker: "system:SPEAKER_01",
        text: "Alice off-topic aside.",
        originalText: null,
        excluded: true,
      },
    ],
    screenshots: [
      {
        file: "img/board.png",
        offsetMs: 5000,
        description: "Sprint board",
      },
    ],
    continuations: [8000],
  };
}

describe("transcript speaker filter helpers (N-12)", () => {
  it("toggles speaker ids immutably and supports multiple selections", () => {
    const initial = new Set<string>();
    const withAlice = toggleSpeakerSelection(initial, "system:SPEAKER_01");
    expect(initial.size).toBe(0);
    expect([...withAlice]).toEqual(["system:SPEAKER_01"]);

    const withBoth = toggleSpeakerSelection(withAlice, "system:SPEAKER_02");
    expect([...withBoth]).toEqual(["system:SPEAKER_01", "system:SPEAKER_02"]);

    const withoutAlice = toggleSpeakerSelection(withBoth, "system:SPEAKER_01");
    expect([...withoutAlice]).toEqual(["system:SPEAKER_02"]);

    const empty = toggleSpeakerSelection(withoutAlice, "system:SPEAKER_02");
    expect(empty.size).toBe(0);
  });

  it("filters timeline by selected speakers and hideExcluded", () => {
    const data = makeMultiSpeakerTranscript();
    const timeline = buildTimeline(data.segments, data.screenshots, data.continuations);

    const all = filterTranscriptTimeline(timeline, {
      selectedSpeakers: new Set(),
      hideExcluded: false,
    });
    expect(all.items).toHaveLength(6); // 4 segments + 1 screenshot + 1 continuation
    expect(all.visibleSegments).toBe(4);
    expect(all.totalSegments).toBe(4);

    const onlyAlice = filterTranscriptTimeline(timeline, {
      selectedSpeakers: new Set(["system:SPEAKER_01"]),
      hideExcluded: false,
    });
    expect(onlyAlice.items.every((i) => i.kind === "segment")).toBe(true);
    expect(onlyAlice.items.map((i) => (i.kind === "segment" ? i.segment.id : -1))).toEqual([2, 4]);
    expect(onlyAlice.visibleSegments).toBe(2);
    expect(onlyAlice.totalSegments).toBe(4);

    const aliceAndBob = filterTranscriptTimeline(timeline, {
      selectedSpeakers: new Set(["system:SPEAKER_01", "system:SPEAKER_02"]),
      hideExcluded: false,
    });
    expect(aliceAndBob.items.map((i) => (i.kind === "segment" ? i.segment.id : -1))).toEqual([
      2, 3, 4,
    ]);
    expect(aliceAndBob.visibleSegments).toBe(3);
    expect(aliceAndBob.totalSegments).toBe(4);

    const aliceNoExcluded = filterTranscriptTimeline(timeline, {
      selectedSpeakers: new Set(["system:SPEAKER_01"]),
      hideExcluded: true,
    });
    expect(aliceNoExcluded.items.map((i) => (i.kind === "segment" ? i.segment.id : -1))).toEqual([
      2,
    ]);
    expect(aliceNoExcluded.visibleSegments).toBe(1);
    expect(aliceNoExcluded.totalSegments).toBe(4);

    const noneMatched = filterTranscriptTimeline(timeline, {
      selectedSpeakers: new Set(["system:UNKNOWN"]),
      hideExcluded: false,
    });
    expect(noneMatched.items).toHaveLength(0);
    expect(noneMatched.visibleSegments).toBe(0);
    expect(noneMatched.totalSegments).toBe(4);
  });
});

describe("TranscriptView speaker filtering (N-12)", () => {
  it("toggles single and multiple speakers via legend chips, shows count and Clear filter, and restores full transcript", async () => {
    const backend = createMockBackend();
    vi.spyOn(backend, "meetingImage").mockResolvedValue("data:image/png;base64,AAAA");
    vi.spyOn(backend, "getTranscript").mockResolvedValue(makeMultiSpeakerTranscript());

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m-filter" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const legendChip = (name: string) =>
      Array.from(host.querySelectorAll<HTMLButtonElement>(".legend .speaker-chip")).find(
        (b) => b.textContent?.trim() === name,
      );

    // Initially nobody is selected: full transcript (including screenshot) is shown, no filter bar.
    expect(host.querySelectorAll(".seg")).toHaveLength(4);
    expect(host.querySelectorAll(".shot-row")).toHaveLength(2); // screenshot + continuation
    expect(host.querySelector(".speaker-filter-bar")).toBeNull();
    expect(legendChip("Alice")?.getAttribute("aria-pressed")).toBe("false");
    expect(legendChip("Bob")?.getAttribute("aria-pressed")).toBe("false");

    // Click Alice -> only Alice's utterances are shown.
    await act(async () => {
      legendChip("Alice")!.click();
    });
    expect(legendChip("Alice")?.getAttribute("aria-pressed")).toBe("true");
    expect(legendChip("Bob")?.getAttribute("aria-pressed")).toBe("false");
    expect(host.querySelectorAll(".seg")).toHaveLength(2);
    expect(host.querySelectorAll(".shot-row")).toHaveLength(0);
    expect(host.textContent).toContain("Alice reporting backend status.");
    expect(host.textContent).not.toContain("Bob sharing QA update.");
    expect(host.querySelector(".speaker-filter-count")?.textContent).toBe("Showing 2 of 4");

    // Click Bob -> both Alice and Bob are shown.
    await act(async () => {
      legendChip("Bob")!.click();
    });
    expect(legendChip("Alice")?.getAttribute("aria-pressed")).toBe("true");
    expect(legendChip("Bob")?.getAttribute("aria-pressed")).toBe("true");
    expect(host.querySelectorAll(".seg")).toHaveLength(3);
    expect(host.textContent).toContain("Alice reporting backend status.");
    expect(host.textContent).toContain("Bob sharing QA update.");
    expect(host.textContent).not.toContain("Welcome everyone.");
    expect(host.querySelector(".speaker-filter-count")?.textContent).toBe("Showing 3 of 4");

    // Click Alice again -> toggles Alice off, only Bob remains.
    await act(async () => {
      legendChip("Alice")!.click();
    });
    expect(legendChip("Alice")?.getAttribute("aria-pressed")).toBe("false");
    expect(legendChip("Bob")?.getAttribute("aria-pressed")).toBe("true");
    expect(host.querySelectorAll(".seg")).toHaveLength(1);
    expect(host.textContent).toContain("Bob sharing QA update.");
    expect(host.querySelector(".speaker-filter-count")?.textContent).toBe("Showing 1 of 4");

    // Click Clear filter -> restores full transcript and hides filter bar.
    const clearBtn = host.querySelector<HTMLButtonElement>(".speaker-filter-clear");
    expect(clearBtn?.textContent?.trim()).toBe("Clear filter");
    await act(async () => {
      clearBtn!.click();
    });
    expect(host.querySelector(".speaker-filter-bar")).toBeNull();
    expect(legendChip("Bob")?.getAttribute("aria-pressed")).toBe("false");
    expect(host.querySelectorAll(".seg")).toHaveLength(4);
    expect(host.querySelectorAll(".shot-row")).toHaveLength(2);
  });

  it("toggles filter by clicking a speaker name inside a segment row", async () => {
    const backend = createMockBackend();
    vi.spyOn(backend, "meetingImage").mockResolvedValue("data:image/png;base64,AAAA");
    vi.spyOn(backend, "getTranscript").mockResolvedValue(makeMultiSpeakerTranscript());

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m-filter" onOpenSpeakers={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const rowBobBtn = Array.from(host.querySelectorAll<HTMLButtonElement>(".seg-speaker-btn")).find(
      (b) => b.textContent?.trim() === "Bob",
    );
    expect(rowBobBtn).toBeTruthy();

    await act(async () => {
      rowBobBtn!.click();
    });
    expect(host.querySelectorAll(".seg")).toHaveLength(1);
    expect(host.textContent).toContain("Bob sharing QA update.");
    expect(host.querySelector(".speaker-filter-count")?.textContent).toBe("Showing 1 of 4");

    // Clicking the speaker name in the segment row again toggles it back off.
    const activeRowBobBtn = host.querySelector<HTMLButtonElement>(".seg-speaker-btn");
    expect(activeRowBobBtn?.getAttribute("aria-pressed")).toBe("true");
    await act(async () => {
      activeRowBobBtn!.click();
    });
    expect(host.querySelectorAll(".seg")).toHaveLength(4);
    expect(host.querySelector(".speaker-filter-bar")).toBeNull();
  });

  it("does not interfere with Name speakers or full-transcript export while filtered", async () => {
    const backend = createMockBackend({
      pick: { save: "C:\\Notes\\full-transcript.md" },
    });
    vi.spyOn(backend, "meetingImage").mockResolvedValue("data:image/png;base64,AAAA");
    vi.spyOn(backend, "getTranscript").mockResolvedValue(makeMultiSpeakerTranscript());
    const saveTranscriptSpy = vi.spyOn(backend, "saveTranscriptAs");
    const onOpenSpeakers = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TranscriptView meetingId="m-filter" onOpenSpeakers={onOpenSpeakers} />
        </BackendProvider>,
      );
    });
    await flush();

    // Activate filter for You only (1 of 4 segments).
    const youChip = Array.from(
      host.querySelectorAll<HTMLButtonElement>(".legend .speaker-chip"),
    ).find((b) => b.textContent?.trim() === "You");
    await act(async () => {
      youChip!.click();
    });
    expect(host.querySelectorAll(".seg")).toHaveLength(1);

    // Name speakers button still works independently.
    const renameBtn = Array.from(host.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Name speakers",
    );
    await act(async () => {
      renameBtn!.click();
    });
    expect(onOpenSpeakers).toHaveBeenCalledTimes(1);

    // Export still downloads the full transcript via backend.saveTranscriptAs.
    const exportBtn = Array.from(host.querySelectorAll("button")).find((b) =>
      b.textContent?.includes("Download transcript (.md)"),
    );
    await act(async () => {
      exportBtn!.click();
    });
    await flush();
    expect(saveTranscriptSpy).toHaveBeenCalledWith("m-filter", "C:\\Notes\\full-transcript.md");
  });
});
