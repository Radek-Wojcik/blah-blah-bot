import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { ImportProgress, MeetingDetails } from "../ipc/types";
import { ImportMeetingModal } from "./ImportMeetingModal";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

async function flush(ticks = 6) {
  for (let i = 0; i < ticks; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function setInputValue(el: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

beforeEach(() => {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  host.remove();
});

describe("ImportMeetingModal", () => {
  it("shows live progress bar, percent, ETA, and allows cancelling an active import", async () => {
    let emitProgress: ((p: ImportProgress) => void) | null = null;
    let rejectImport!: (err: unknown) => void;
    const cancelSpy = vi.fn(async () => {
      rejectImport({ code: "cancelled", message: "Import cancelled." });
      return true;
    });

    const base = createMockBackend();
    const backend = {
      ...base,
      onImportProgress: async (cb: (p: ImportProgress) => void) => {
        emitProgress = cb;
        return () => {
          emitProgress = null;
        };
      },
      importMeeting: () =>
        new Promise<MeetingDetails>((_resolve, reject) => {
          rejectImport = reject;
        }),
      cancelImportMeeting: cancelSpy,
    };

    const onClose = vi.fn();
    const onImported = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ImportMeetingModal cycleId="NOMAD" onClose={onClose} onImported={onImported} />
        </BackendProvider>,
      );
    });
    await flush();

    const pathInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Audio or video file path"]',
    )!;
    await setInputValue(pathInput, "C:\\Recordings\\long-session.mkv");

    const submitBtn = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Import meeting",
    )!;
    await act(async () => {
      submitBtn.click();
    });
    await flush();

    // Emit progress update with percent and ETA.
    await act(async () => {
      emitProgress?.({ fraction: 0.45, message: "decoding audio (12 segments)", etaSeconds: 120 });
    });
    await flush();

    const bar = document.body.querySelector('[role="progressbar"][aria-label="Import progress"]');
    expect(bar).not.toBeNull();
    expect(bar?.getAttribute("aria-valuenow")).toBe("45");
    expect(document.body.textContent).toContain("45%");
    expect(document.body.textContent).toContain("~2m left");
    expect(document.body.textContent).toContain("decoding audio (12 segments)");

    // Cancel button is enabled during import and cancels cleanly.
    const cancelBtn = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Cancel",
    )!;
    expect(cancelBtn.disabled).toBe(false);
    await act(async () => {
      cancelBtn.click();
    });
    await flush();

    expect(cancelSpy).toHaveBeenCalledTimes(1);
    expect(onImported).not.toHaveBeenCalled();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toContain(
      "Import cancelled.",
    );
    expect(document.body.querySelector('[role="progressbar"]')).toBeNull();
  });

  it("leaves the cancelling state when there is no import to stop and keeps one live region", async () => {
    let emitProgress: ((p: ImportProgress) => void) | null = null;
    const cancelSpy = vi.fn(async () => false);
    const base = createMockBackend();
    const backend = {
      ...base,
      onImportProgress: async (cb: (p: ImportProgress) => void) => {
        emitProgress = cb;
        return () => {
          emitProgress = null;
        };
      },
      importMeeting: () => new Promise<MeetingDetails>(() => undefined),
      cancelImportMeeting: cancelSpy,
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ImportMeetingModal cycleId="NOMAD" onClose={vi.fn()} onImported={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    const pathInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Audio or video file path"]',
    )!;
    await setInputValue(pathInput, "C:\\Recordings\\talk.mp3");
    const submitBtn = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Import meeting",
    )!;
    await act(async () => {
      submitBtn.click();
    });
    await flush();

    // Many updates inside one milestone must not change what is announced.
    const live = () => document.body.querySelectorAll('[role="status"], [aria-live]');
    await act(async () => {
      emitProgress?.({ fraction: 0.31, message: "decoding audio (1 segments)", etaSeconds: null });
    });
    expect(live()).toHaveLength(1);
    const first = live()[0]!.textContent;
    await act(async () => {
      emitProgress?.({ fraction: 0.37, message: "decoding audio (2 segments)", etaSeconds: null });
    });
    expect(live()).toHaveLength(1);
    expect(live()[0]!.textContent).toBe(first);

    const cancelBtn = Array.from(document.body.querySelectorAll("button")).find((b) =>
      b.textContent?.trim().startsWith("Cancel"),
    )!;
    await act(async () => {
      cancelBtn.click();
    });
    await flush();
    expect(cancelSpy).toHaveBeenCalledTimes(1);
    const again = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Cancel",
    );
    expect(again).toBeDefined();
    expect(again!.disabled).toBe(false);
  });

  it("displays a graceful error alert instead of crashing when import fails", async () => {
    const base = createMockBackend();
    const backend = {
      ...base,
      importMeeting: async () => {
        throw { code: "io", message: "corrupt.mkv: no audio stream found" };
      },
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ImportMeetingModal cycleId="NOMAD" onClose={vi.fn()} onImported={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const pathInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Audio or video file path"]',
    )!;
    await setInputValue(pathInput, "C:\\Recordings\\corrupt.mkv");

    const submitBtn = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Import meeting",
    )!;
    await act(async () => {
      submitBtn.click();
    });
    await flush();

    expect(document.body.querySelector('[role="alert"]')?.textContent).toContain(
      "corrupt.mkv: no audio stream found",
    );
  });
});
