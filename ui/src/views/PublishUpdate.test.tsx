// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { MockHooks } from "../ipc/mock-publish";
import type { PublishPlan } from "../ipc/types";
import { DraftEditor } from "./DraftEditor";
import { PublishPanel } from "./PublishPanel";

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
  document.querySelectorAll(".modal-backdrop").forEach((el) => el.remove());
  delete (globalThis as { __bbbMock?: MockHooks }).__bbbMock;
  vi.restoreAllMocks();
});

async function flush(rounds = 8) {
  for (let i = 0; i < rounds; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function waitForOutboxSettled(backend: ReturnType<typeof createMockBackend>, ms = 2000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const s = await backend.outboxState();
    const mine = s.ops.filter((o) => o.meetingId === "m5");
    if (mine.length > 0 && mine.every((o) => o.state === "done" || o.state === "failed")) break;
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
  }
  await flush();
}

describe("W8 UI: N-10 unlocked published meetings and N-14 update everywhere", () => {
  it("keeps items editable after publication, shows Unsent changes, confirms before sending, and updates all targets", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 20 });
    await backend.confirmPublicRepo("NOMAD");
    await backend.publishMeeting("m5", ["github", "discord"]);
    await waitForOutboxSettled(backend);

    await act(async () => {
      root.render(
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

    // N-10: no "This draft is locked." banner and no "Draft locked" chip.
    expect(host.textContent).not.toContain("This draft is locked.");
    expect(host.textContent).not.toContain("Draft locked");
    expect(host.textContent).toContain(
      "Saved in the app. Click Update published... to send it where the report was published.",
    );

    // Report mode, items, and add buttons stay enabled; status proposals stay disabled.
    const reportMode = host.querySelector<HTMLSelectElement>('select[aria-label="Report mode"]')!;
    expect(reportMode.disabled).toBe(false);
    expect(host.querySelectorAll('button[aria-label^="Delete:"]').length).toBeGreaterThan(0);
    const approveBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Approve #12"]')!;
    expect(approveBtn.disabled).toBe(true);

    // Before edits, "Update published..." is disabled and no "Unsent changes" indicator is shown.
    const panel = host.querySelector('section[aria-label="What was published"]')!;
    const updateBtn = [...panel.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.trim() === "Update published...",
    )!;
    expect(updateBtn).toBeDefined();
    expect(updateBtn.disabled).toBe(true);
    expect(host.textContent).not.toContain("Unsent changes");

    // Edit an item in the published draft -> saved locally only, nothing queued yet.
    const updateSpy = vi.spyOn(backend, "publishMeetingUpdate");
    await act(async () => {
      await backend.updateDraftItem("m5", "i03", {
        text: "Update the ground station schedule for Friday.",
        assignee: "kasia",
      });
    });
    await flush();

    expect(updateSpy).not.toHaveBeenCalled();
    expect(host.textContent).toContain("Unsent changes");
    expect(updateBtn.disabled).toBe(false);

    // Click "Update published..." -> opens confirmation dialog with title and per-target preview.
    await act(async () => {
      updateBtn.click();
    });
    await flush();

    const dialog = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(dialog).not.toBeNull();
    expect(dialog.textContent).toContain("Update to the meeting from 2026-11-13");
    expect(dialog.textContent).toContain("GitHub");
    expect(dialog.textContent).toContain("GitHub issues");
    expect(dialog.textContent).toContain("Discord");
    expect(dialog.textContent).toContain("Update 1 GitHub issue");
    expect(dialog.textContent).toContain("Post update message to Discord");

    // Cancelling the dialog sends nothing.
    const cancelBtn = [...dialog.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.trim() === "Cancel",
    )!;
    await act(async () => {
      cancelBtn.click();
    });
    await flush();
    expect(updateSpy).not.toHaveBeenCalled();

    // Open again and confirm -> calls publishMeetingUpdate and displays per-target result.
    await act(async () => {
      updateBtn.click();
    });
    await flush();
    const dialog2 = document.body.querySelector<HTMLElement>('[role="dialog"]')!;
    const sendBtn = [...dialog2.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.trim() === "Send update",
    )!;
    await act(async () => {
      sendBtn.click();
    });
    await flush();

    expect(updateSpy).toHaveBeenCalledWith("m5");
    expect(panel.textContent).toContain("Update queued for GitHub, Discord");
    expect(host.textContent).not.toContain("goes to the repository as a new file");

    await waitForOutboxSettled(backend);
    expect(panel.textContent).toContain("Add the updated report to the repository");
    expect(panel.textContent).toContain(
      "Update the issue: Update the ground station schedule for Friday.",
    );
    expect(panel.textContent).toContain("Post the meeting update to Discord");
  });

  it("locks draft editing only while an outbox operation is running", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 20 });
    const baseDraft = await backend.getDraft("m5");
    vi.spyOn(backend, "getDraft").mockResolvedValue({
      ...baseDraft,
      locked: true,
      published: true,
    });
    vi.spyOn(backend, "outboxState").mockResolvedValue({
      ops: [
        {
          id: 1,
          meetingId: "m5",
          target: "github",
          kind: "commit_meeting",
          opKey: "commit",
          label: "Add the report and transcript to the repository",
          state: "running",
          attempts: 0,
          nextAttemptUnixMs: null,
          lastError: null,
          result: null,
          afterId: null,
          createdUnixMs: 0,
          updatedUnixMs: 0,
        },
      ],
      offline: [],
      nowUnixMs: 0,
    });

    await act(async () => {
      root.render(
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

    expect(host.textContent).toContain("Sending in progress.");
    expect(
      host.querySelector<HTMLSelectElement>('select[aria-label="Report mode"]')!.disabled,
    ).toBe(true);
    expect(host.querySelectorAll('button[aria-label^="Delete:"]').length).toBe(0);
  });
});

describe("W8 UI: N-15 unified not-connected block and Discord message preview", () => {
  it("shows ONE combined Not connected block, drops duplicate connect hints, and renders Discord messages[] preview", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const mockedPlan: PublishPlan = {
      meetingId: "m5",
      cycleId: "NOMAD",
      targets: [
        {
          target: "github",
          mode: "on-approval",
          source: "global",
          global: "on-approval",
          available: false,
          configured: false,
        },
        {
          target: "discord",
          mode: "on-approval",
          source: "project",
          global: "on-approval",
          available: true,
          configured: true,
        },
        {
          target: "notion",
          mode: "on-approval",
          source: "global",
          global: "on-approval",
          available: false,
          configured: false,
        },
      ],
      notConnected: ["github", "notion"],
      discordPreview: {
        mode: "bot",
        destination: "#222222222222222222",
        text: "Summary message body\n\nIssues: #13",
        messages: ["Summary message body", "Issues: #13"],
        thread: true,
        reportLinkPending: true,
      },
      summary: {
        commit: false,
        pushes: false,
        files: [],
        issues: [],
        statuses: [],
        topicsAdded: [],
        topicsSet: [],
        discord: true,
        discordMode: "bot",
        discordThread: true,
        notion: [],
        proposalsPending: 0,
      },
      blocks: [],
      notes: [
        "connect a GitHub repository first",
        "configure a Notion database first",
        "Custom non-duplicate note",
      ],
      repo: {
        key: null,
        github: null,
        hasRemote: false,
        visibility: "private",
        confirmed: false,
      },
      locked: false,
      newDraftPending: false,
      ops: [],
      update: null,
    };
    vi.spyOn(backend, "publishPlan").mockResolvedValue(mockedPlan);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <PublishPanel meetingId="m5" cycleId="NOMAD" draftVersion={1} hasNewDraft={false} />
        </BackendProvider>,
      );
    });
    await flush();

    // ONE combined Not connected block, no duplicate per-target "connect ... first" hints.
    const notConn = host.querySelector('[aria-label="Not connected integrations"]');
    expect(notConn?.textContent).toContain("Not connected: GitHub, Notion");
    expect(host.textContent).not.toMatch(/connect a GitHub repository first/i);
    expect(host.textContent).not.toMatch(/configure a Notion database first/i);
    expect(host.textContent).toContain("Custom non-duplicate note");

    // Discord message preview renders destination, pending link note, and messages[].
    const preview = host.querySelector('[aria-label="Discord message preview"]')!;
    expect(preview).not.toBeNull();
    expect(preview.textContent).toContain("#222222222222222222");
    expect(preview.textContent).toContain("Report link added after publishing.");
    const pres = [...preview.querySelectorAll("pre")].map((p) => p.textContent);
    expect(pres).toEqual(["Summary message body", "Issues: #13"]);
  });
});
