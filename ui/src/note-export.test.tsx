// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "./backend-context";
import { createMockBackend } from "./ipc/mock";
import {
  neutralSummaryFileName,
  noteFileName,
  transcriptFileName,
  useSaveNeutralSummary,
  useSaveTranscript,
} from "./note-export";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("note-export filename generators", () => {
  it("avoids duplicated suffixes on empty or punctuation-only titles and empty dates", () => {
    expect(noteFileName("Weekly Sync", "2026-11-16")).toBe("weekly-sync-2026-11-16.md");
    expect(transcriptFileName("Weekly Sync", "2026-11-16")).toBe(
      "weekly-sync-2026-11-16-transcript.md",
    );
    expect(transcriptFileName("", "2026-11-16")).toBe("meeting-2026-11-16-transcript.md");
    expect(transcriptFileName("!!!", "")).toBe("meeting-transcript.md");
    expect(neutralSummaryFileName("Weekly Sync", "2026-11-16")).toBe(
      "weekly-sync-2026-11-16-summary.md",
    );
    expect(neutralSummaryFileName("", "2026-11-16")).toBe("meeting-2026-11-16-summary.md");
    expect(neutralSummaryFileName("...", "")).toBe("meeting-summary.md");
  });
});

describe("useSaveTranscript and useSaveNeutralSummary", () => {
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

  function Harness(props: { meetingId: string; mode: "transcript" | "neutral" }) {
    const transcript = useSaveTranscript(props.meetingId);
    const neutral = useSaveNeutralSummary(props.meetingId);
    const state = props.mode === "transcript" ? transcript : neutral;
    return (
      <div>
        <button type="button" onClick={() => void state.save("meeting.md")}>
          Save
        </button>
        {state.savedPath && <span data-saved="">{state.savedPath}</span>}
        {state.error && <span data-error="">{state.error}</span>}
      </div>
    );
  }

  it("resets savedPath and error when meetingId changes, and handles cancel and errors", async () => {
    const backend = createMockBackend({
      pick: { save: "C:\\Notes\\meeting-transcript.md" },
    });
    const saveTranscriptSpy = vi.spyOn(backend, "saveTranscriptAs");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Harness meetingId="m1" mode="transcript" />
        </BackendProvider>,
      );
    });

    await act(async () => {
      host.querySelector("button")!.click();
    });
    expect(saveTranscriptSpy).toHaveBeenCalledWith("m1", "C:\\Notes\\meeting-transcript.md");
    expect(host.querySelector("[data-saved]")?.textContent).toBe(
      "C:\\Notes\\meeting-transcript.md",
    );

    // Switching meetingId clears previous savedPath.
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Harness meetingId="m2" mode="transcript" />
        </BackendProvider>,
      );
    });
    expect(host.querySelector("[data-saved]")).toBeNull();

    // Cancelling dialog leaves savedPath and error empty.
    vi.spyOn(backend, "saveFileAs").mockResolvedValueOnce(null);
    await act(async () => {
      host.querySelector("button")!.click();
    });
    expect(host.querySelector("[data-saved]")).toBeNull();
    expect(host.querySelector("[data-error]")).toBeNull();

    // Error on neutral summary sets error and clears on meeting switch.
    vi.spyOn(backend, "saveFileAs").mockResolvedValueOnce("C:\\Notes\\sum.md");
    vi.spyOn(backend, "saveNeutralSummaryAs").mockRejectedValueOnce(new Error("write failed"));
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Harness meetingId="m2" mode="neutral" />
        </BackendProvider>,
      );
    });
    await act(async () => {
      host.querySelector("button")!.click();
    });
    expect(host.querySelector("[data-error]")?.textContent).toContain("write failed");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Harness meetingId="m3" mode="neutral" />
        </BackendProvider>,
      );
    });
    expect(host.querySelector("[data-error]")).toBeNull();
  });

  it("rejects invalid mock paths such as bare .md or relative paths", async () => {
    const backend = createMockBackend();
    await expect(backend.saveTranscriptAs("m1", ".md")).rejects.toThrow();
    await expect(backend.saveTranscriptAs("m1", "relative.md")).rejects.toThrow();
    await expect(backend.saveTranscriptAs("m1", "C:\\Notes\\.md")).rejects.toThrow();
  });
});
