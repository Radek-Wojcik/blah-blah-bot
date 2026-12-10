// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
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
        defaultName: expect.stringMatching(/-transcript\.md$/),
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
