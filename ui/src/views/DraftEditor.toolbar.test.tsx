import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { DraftEditor } from "./DraftEditor";
import { PLAN_DEBOUNCE_MS } from "./PublishPanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement | null = null;
let root: Root | null = null;
let originalClipboard: PropertyDescriptor | undefined;

afterEach(async () => {
  if (root) {
    await act(async () => {
      root?.unmount();
    });
    root = null;
  }
  container?.remove();
  container = null;
  vi.restoreAllMocks();
  if (originalClipboard) {
    Object.defineProperty(navigator, "clipboard", originalClipboard);
  } else {
    delete (navigator as unknown as { clipboard?: unknown }).clipboard;
  }
  originalClipboard = undefined;
});

async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

// The mock outbox works on a real interval, so one macrotask says nothing about where it is:
// wait until every operation of the meeting has been sent.
async function outboxDone(backend: ReturnType<typeof createMockBackend>) {
  await vi.waitFor(
    async () => {
      await flush();
      const ops = (await backend.outboxState()).ops.filter((o) => o.meetingId === "m5");
      expect(ops.length).toBeGreaterThan(0);
      expect(ops.filter((o) => o.state !== "done")).toEqual([]);
    },
    { timeout: 4000 },
  );
}

/** The demo draft has undecided status changes: confirm publishing it anyway. */
async function publishAnyway() {
  await act(async () => {
    [...document.body.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
      .find((b) => b.textContent?.trim() === "Publish anyway")!
      .click();
  });
}

describe("DraftEditor report toolbar", () => {
  it("places all report controls in one toolbar container and status below it", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    originalClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText },
    });

    const backend = createMockBackend({ clockRate: 0 });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root?.render(
        <BackendProvider value={backend}>
          <DraftEditor
            meetingId="m5"
            onOpenTranscript={() => undefined}
            onOpenQueue={() => undefined}
          />
        </BackendProvider>,
      );
    });
    await flush();

    const reportTabBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Rendered report",
    );
    expect(reportTabBtn).toBeDefined();

    await act(async () => {
      reportTabBtn?.click();
    });
    await flush();

    const toolbar = container.querySelector(".report-tools");
    expect(toolbar).not.toBeNull();
    expect(toolbar?.getAttribute("role")).toBe("toolbar");

    const leftGroup = toolbar?.querySelector('[role="group"][aria-label="Report view"]');
    const rightGroup = toolbar?.querySelector(".report-tools-right");
    expect(leftGroup).not.toBeNull();
    expect(rightGroup).not.toBeNull();

    const leftButtons = [...(leftGroup?.querySelectorAll("button") ?? [])].map((b) =>
      b.textContent?.trim(),
    );
    expect(leftButtons).toEqual(["Text", "Preview"]);

    const formatSelect = rightGroup?.querySelector('select[aria-label="Report format"]');
    const modeChip = rightGroup?.querySelector(".chip");
    const rightButtons = [...(rightGroup?.querySelectorAll("button") ?? [])].map((b) =>
      b.textContent?.trim(),
    );
    expect(formatSelect).not.toBeNull();
    expect(modeChip?.textContent?.trim()).toBe("Auto");
    expect(rightButtons).toEqual(["Copy", "Download note (.md)"]);

    const copyBtn = [...(rightGroup?.querySelectorAll("button") ?? [])].find(
      (b) => b.textContent?.trim() === "Copy",
    );
    await act(async () => {
      copyBtn?.click();
    });
    await flush();

    expect(writeText).toHaveBeenCalledTimes(1);
    expect(toolbar?.querySelector('[role="status"]')).toBeNull();

    const statusBar = container.querySelector(".report-status");
    expect(statusBar).not.toBeNull();
    expect(statusBar?.querySelector('[role="status"]')?.textContent?.trim()).toBe("Copied");
  });

  it("BUG-40: shows styled Report type segmented switch only on Rendered report and saves Neutral summary", async () => {
    const backend = createMockBackend({
      clockRate: 0,
      pick: { save: "C:\\Notes\\Summary-Nomad-rover-2026-11-13.md" },
    });
    const saveFileAsSpy = vi.spyOn(backend, "saveFileAs");
    const saveNeutralSpy = vi.spyOn(backend, "saveNeutralSummaryAs");

    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root?.render(
        <BackendProvider value={backend}>
          <DraftEditor
            meetingId="m5"
            onOpenTranscript={() => undefined}
            onOpenQueue={() => undefined}
          />
        </BackendProvider>,
      );
    });
    await flush();

    // Hidden on the Items tab (and no native select).
    expect(container.querySelector('[aria-label="Report type"]')).toBeNull();
    expect(container.querySelector('select[aria-label="Report type"]')).toBeNull();

    const reportTabBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Rendered report",
    );
    expect(reportTabBtn).toBeDefined();
    await act(async () => {
      reportTabBtn!.click();
    });
    await flush();

    const kindGroup = container.querySelector('[role="group"][aria-label="Report type"]');
    expect(kindGroup).not.toBeNull();
    expect(kindGroup?.querySelector("select")).toBeNull();

    const neutralBtn = [...(kindGroup?.querySelectorAll("button") ?? [])].find(
      (b) => b.textContent?.trim() === "Neutral summary",
    );
    expect(neutralBtn).toBeDefined();

    await act(async () => {
      neutralBtn!.click();
    });
    await flush();

    const neutralPre = container.querySelector('[aria-label="Neutral summary"]');
    expect(neutralPre).not.toBeNull();
    expect(neutralPre?.textContent).toContain("## Summary");

    const downloadBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Download summary (.md)",
    );
    expect(downloadBtn).toBeDefined();
    await act(async () => {
      downloadBtn!.click();
    });
    await flush();

    expect(saveFileAsSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        defaultName: "Summary-Nomad-rover-2026-11-13.md",
        extension: "md",
      }),
    );
    expect(saveNeutralSpy).toHaveBeenCalledWith(
      "m5",
      "C:\\Notes\\Summary-Nomad-rover-2026-11-13.md",
    );

    // Switch back to classic report: BUG-35 "Download note (.md)" uses Summary-<Project>-<Date>.md,
    // and BUG-42 Draft header has no duplicate Transcript button.
    const saveNoteSpy = vi.spyOn(backend, "saveMeetingNoteAs");
    const classicBtn = [...(kindGroup?.querySelectorAll("button") ?? [])].find(
      (b) => b.textContent?.trim() === "Classic report",
    );
    expect(classicBtn).toBeDefined();
    await act(async () => {
      classicBtn!.click();
    });
    await flush();

    const transcriptHeaderButtons = [...container.querySelectorAll("button")].filter(
      (b) => b.textContent?.trim() === "Transcript",
    );
    expect(transcriptHeaderButtons).toHaveLength(0);

    const downloadNoteBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Download note (.md)",
    );
    expect(downloadNoteBtn).toBeDefined();
    await act(async () => {
      downloadNoteBtn!.click();
    });
    await flush();

    expect(saveFileAsSpy).toHaveBeenLastCalledWith(
      expect.objectContaining({
        defaultName: "Summary-Nomad-rover-2026-11-13.md",
        extension: "md",
      }),
    );
    expect(saveNoteSpy).toHaveBeenCalledWith("m5", "C:\\Notes\\Summary-Nomad-rover-2026-11-13.md");
  });

  it("N-16: shows plain edited-by-hand notice and keeps Reset to generated report", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await backend.saveReportMarkdown("m5", "# Hand-edited report\n\nBody.");
    const resetSpy = vi.spyOn(backend, "resetReportMarkdown");

    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root?.render(
        <BackendProvider value={backend}>
          <DraftEditor
            meetingId="m5"
            onOpenTranscript={() => undefined}
            onOpenQueue={() => undefined}
          />
        </BackendProvider>,
      );
    });
    await flush();

    const reportTabBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Rendered report",
    );
    await act(async () => {
      reportTabBtn!.click();
    });
    await flush();

    const note = container.querySelector(".report-edited-note");
    expect(note).not.toBeNull();
    expect(note?.textContent).toContain(
      "You edited this report by hand, so it no longer updates automatically when you change items or sections.",
    );
    expect(note?.textContent).not.toContain("Don't create tasks");

    const resetBtn = [...(note?.querySelectorAll("button") ?? [])].find(
      (b) => b.textContent?.trim() === "Reset to generated report",
    );
    expect(resetBtn).toBeDefined();
    await act(async () => {
      resetBtn!.click();
    });
    await flush();

    const discardBtn = [...(note?.querySelectorAll("button") ?? [])].find(
      (b) => b.textContent?.trim() === "Discard edits",
    );
    expect(discardBtn).toBeDefined();
    await act(async () => {
      discardBtn!.click();
    });
    await flush();

    expect(resetSpy).toHaveBeenCalledWith("m5");
  });

  it("live-edits report markdown in Text mode, auto-saves, reflects in Preview, and updates published report", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 1 });
    await backend.confirmPublicRepo("NOMAD");
    const saveSpy = vi.spyOn(backend, "saveReportMarkdown");

    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root?.render(
        <BackendProvider value={backend}>
          <DraftEditor
            meetingId="m5"
            onOpenTranscript={() => undefined}
            onOpenQueue={() => undefined}
          />
        </BackendProvider>,
      );
    });
    await flush();

    // N-6: Publishing section is removed; "What will be published" is shown before Publish.
    const headings = [...container.querySelectorAll("h3, h4")].map((h) => h.textContent?.trim());
    expect(headings).not.toContain("Publishing");
    expect(headings).toContain("What will be published");

    const reportTabBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Rendered report",
    );
    await act(async () => {
      reportTabBtn?.click();
    });
    await flush();

    const editor = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Rendered report"]',
    );
    expect(editor).not.toBeNull();

    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    await act(async () => {
      setter.call(editor!, "# Custom Edited Report\n\nLive edit body.");
      editor!.dispatchEvent(new Event("input", { bubbles: true }));
    });

    // Switch to Preview immediately -> shows edits and flushes auto-save.
    const previewBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Preview",
    );
    await act(async () => {
      previewBtn?.click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledWith("m5", "# Custom Edited Report\n\nLive edit body.");
    const preview = container.querySelector('[aria-label="Report preview"]');
    expect(preview?.textContent).toContain("Custom Edited Report");
    expect(preview?.textContent).toContain("Live edit body.");

    // Publish is disabled until the plan has caught up with the edit.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, PLAN_DEBOUNCE_MS + 50));
    });
    await flush();

    // Publish the meeting -> heading becomes "What was published" and "Update published report" appears.
    const publishBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Publish",
    );
    expect(publishBtn).toBeDefined();
    await act(async () => {
      publishBtn!.click();
    });
    await publishAnyway();
    await outboxDone(backend);
    // The outbox changed while publishing: the plan is asked for again after the debounce.
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, PLAN_DEBOUNCE_MS + 50));
    });
    await flush();

    const afterHeadings = [...container.querySelectorAll("h3, h4")].map((h) =>
      h.textContent?.trim(),
    );
    expect(afterHeadings).toContain("What was published");

    const reportSection = container.querySelector('section[aria-label="Report"]')!;
    const updateBtn = [...reportSection.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Update published...",
    );
    expect(updateBtn).toBeDefined();

    // The published meeting already has the first text: pressing the button says so and queues nothing.
    const early = vi.spyOn(backend, "publishMeetingUpdate");
    await act(async () => {
      updateBtn!.click();
    });
    await flush();
    expect(container.textContent).toContain("Already up to date.");
    expect(early).not.toHaveBeenCalled();
    early.mockRestore();

    // Edit the report again, now that it is published.
    const textBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Text",
    );
    await act(async () => {
      textBtn?.click();
    });
    const editor2 = container.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Rendered report"]',
    )!;
    await act(async () => {
      setter.call(editor2, `# Custom Edited Report\n\n${"Long body line.\n".repeat(400)}`);
      editor2.dispatchEvent(new Event("input", { bubbles: true }));
    });

    const addCorrectionSpy = vi.spyOn(backend, "addCorrection");
    const updateSpy = vi.spyOn(backend, "publishMeetingUpdate");
    await act(async () => {
      updateBtn!.click();
    });
    await flush();
    // Clicking opens the confirmation dialog first; nothing is sent yet.
    expect(updateSpy).not.toHaveBeenCalled();
    const confirmDialog = document.body.querySelector('[role="dialog"]')!;
    expect(confirmDialog.textContent).toContain("Update to the meeting from 2026-11-13");
    await act(async () => {
      [...confirmDialog.querySelectorAll("button")]
        .find((b) => b.textContent?.trim() === "Send update")!
        .click();
    });
    await flush();
    // The update goes out through publishMeetingUpdate, not as a correction note.
    expect(updateSpy).toHaveBeenCalledWith("m5");
    expect(addCorrectionSpy).not.toHaveBeenCalled();
    expect(container.textContent).toContain("Update queued");
    expect(container.textContent).not.toContain("goes to the repository as a new file");

    // The same text again queues nothing and writes no duplicate. While the update is being sent
    // the button is disabled, so wait for the send to finish first.
    await outboxDone(backend);
    await vi.waitFor(async () => {
      await flush();
      expect((updateBtn as HTMLButtonElement).disabled).toBe(false);
    });
    await act(async () => {
      updateBtn!.click();
    });
    await flush();
    expect(container.textContent).toContain("Already up to date.");
    expect(updateSpy).toHaveBeenCalledTimes(1);
  });
});

describe("DraftEditor report auto-save and update", () => {
  async function mountPane(backend: ReturnType<typeof createMockBackend>) {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root?.render(
        <BackendProvider value={backend}>
          <DraftEditor
            meetingId="m5"
            onOpenTranscript={() => undefined}
            onOpenQueue={() => undefined}
          />
        </BackendProvider>,
      );
    });
    await flush();
    const tab = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Rendered report",
    );
    await act(async () => {
      tab?.click();
    });
    await flush();
    return container.querySelector<HTMLTextAreaElement>('textarea[aria-label="Rendered report"]')!;
  }

  async function type(editor: HTMLTextAreaElement, value: string) {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    await act(async () => {
      setter.call(editor, value);
      editor.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  it("saves after the debounce, keeps typing made while the save is in flight, and saves on leaving", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const editor = await mountPane(backend);
    let release: (() => void) | undefined;
    const real = backend.saveReportMarkdown.bind(backend);
    const saveSpy = vi.spyOn(backend, "saveReportMarkdown").mockImplementation(async (id, md) => {
      if (md === "A") await new Promise<void>((resolve) => (release = resolve));
      return real(id, md);
    });
    vi.useFakeTimers();
    try {
      await type(editor, "A");
      expect(saveSpy).not.toHaveBeenCalled();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(450);
      });
      expect(saveSpy).toHaveBeenCalledWith("m5", "A");
      // Typing continues while "A" is being saved; the echo of "A" must not erase the "B".
      await type(editor, "AB");
      await act(async () => {
        release?.();
        await vi.advanceTimersByTimeAsync(450);
      });
    } finally {
      vi.useRealTimers();
    }
    await flush();
    expect(saveSpy).toHaveBeenLastCalledWith("m5", "AB");
    expect(container!.querySelector<HTMLTextAreaElement>("textarea")!.value).toBe("AB");

    // Leaving the pane at once keeps what was typed.
    await type(editor, "ABC");
    const items = [...container!.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Items",
    );
    await act(async () => {
      items?.click();
    });
    await flush();
    expect(saveSpy).toHaveBeenLastCalledWith("m5", "ABC");
    expect((await backend.getDraft("m5")).reportMarkdown).toBe("ABC");
  });

  it("shows a save that failed after leaving the pane", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const editor = await mountPane(backend);
    vi.spyOn(backend, "saveReportMarkdown").mockRejectedValue({
      code: "io",
      message: "disk full",
    });
    await type(editor, "lost?");
    const items = [...container!.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Items",
    );
    await act(async () => {
      items?.click();
    });
    await flush();
    expect(container!.textContent).toContain("disk full");
  });

  it("keeps an edit whose save failed after the whole editor was closed and restores it on return", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const editor = await mountPane(backend);
    vi.spyOn(console, "error").mockImplementation(() => undefined);
    const failing = vi
      .spyOn(backend, "saveReportMarkdown")
      .mockRejectedValueOnce({ code: "io", message: "disk full" });
    await type(editor, "unsaved text");
    // Another meeting is opened: the whole editor goes away before the debounce ran.
    await act(async () => {
      root?.unmount();
    });
    root = null;
    container?.remove();
    container = null;
    expect(failing).toHaveBeenCalledWith("m5", "unsaved text");
    const again = await mountPane(backend);
    expect(again.value).toBe("unsaved text");
    expect(container!.textContent).toContain("disk full");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 600));
    });
    await flush();
    expect((await backend.getDraft("m5")).reportMarkdown).toBe("unsaved text");
  });

  it("asks to confirm a public repository before updating the published meeting", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 1 });
    await backend.confirmPublicRepo("NOMAD");
    const editor = await mountPane(backend);
    const publishBtn = [...container!.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Publish",
    );
    await act(async () => {
      publishBtn!.click();
    });
    await publishAnyway();
    for (let i = 0; i < 40; i += 1) {
      const s = await backend.outboxState();
      const mine = s.ops.filter((o) => o.meetingId === "m5");
      if (mine.length > 0 && mine.every((o) => o.state === "done")) break;
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 25));
      });
    }
    await flush();
    await type(editor, "# Edited report for public repo check\n");
    const real = backend.publishMeetingUpdate.bind(backend);
    const updateSpy = vi
      .spyOn(backend, "publishMeetingUpdate")
      .mockRejectedValueOnce({ code: "public_repo_unconfirmed", message: "public" })
      .mockImplementation(real);
    const confirmSpy = vi.spyOn(backend, "confirmPublicRepo");
    const reportSection = container!.querySelector('section[aria-label="Report"]')!;
    const updateBtn = [...reportSection.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Update published...",
    );
    await act(async () => {
      updateBtn!.click();
    });
    await flush();
    const confirmUpdateDialog = document.body.querySelector('[role="dialog"]')!;
    await act(async () => {
      [...confirmUpdateDialog.querySelectorAll("button")]
        .find((b) => b.textContent?.trim() === "Send update")!
        .click();
    });
    await flush();
    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog?.textContent).toContain("Publish to a public repository?");
    await act(async () => {
      (dialog!.querySelector('input[type="checkbox"]') as HTMLInputElement).click();
    });
    await act(async () => {
      [...dialog!.querySelectorAll("button")]
        .find((b) => b.textContent?.trim() === "Publish to a public repository")!
        .click();
    });
    await flush();
    expect(confirmSpy).toHaveBeenCalledWith("NOMAD");
    expect(updateSpy).toHaveBeenCalledTimes(2);
  });

  it("offers the rest of the targets after a partial publication", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 1 });
    await backend.confirmPublicRepo("NOMAD");
    await backend.publishMeeting("m5", ["github"]);
    await new Promise((resolve) => setTimeout(resolve, 80));
    await mountPane(backend);
    const section = () => container!.querySelector('section[aria-label*="published"]')!;
    expect(section().getAttribute("aria-label")).toBe("What was published");
    const buttons = [...section().querySelectorAll("button")].map((b) => b.textContent?.trim());
    // GitHub went out; Discord was enabled too and can still be published.
    expect(buttons).toContain("Publish");
  });
});
