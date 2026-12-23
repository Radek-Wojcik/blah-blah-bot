// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { MockHooks } from "../ipc/mock-publish";
import type { PublishPlan } from "../ipc/types";
import { DraftEditor } from "./DraftEditor";
import { PLAN_DEBOUNCE_MS, PublishPanel } from "./PublishPanel";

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

/** The plan is asked for again once changes have calmed down for PLAN_DEBOUNCE_MS. */
async function flushPlanDebounce() {
  await act(async () => {
    await new Promise((r) => setTimeout(r, PLAN_DEBOUNCE_MS + 50));
  });
  await flush();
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

    // Report mode, items, and add buttons stay enabled; status proposals stay changeable too.
    const reportMode = host.querySelector<HTMLSelectElement>('select[aria-label="Report mode"]')!;
    expect(reportMode.disabled).toBe(false);
    expect(host.querySelectorAll('button[aria-label^="Delete:"]').length).toBeGreaterThan(0);
    const approveBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Approve #12"]')!;
    expect(approveBtn.disabled).toBe(false);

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
    await flushPlanDebounce();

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

  it("says next to the update result that a hand-edited meeting.json was not updated", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 20 });
    await backend.confirmPublicRepo("NOMAD");
    await backend.publishMeeting("m5", ["github"]);
    await waitForOutboxSettled(backend);
    const state = await backend.outboxState();
    vi.spyOn(backend, "outboxState").mockResolvedValue({
      ...state,
      ops: [
        ...state.ops,
        {
          ...state.ops[0]!,
          id: 999,
          meetingId: "m5",
          target: "github",
          kind: "commit_correction",
          opKey: "report-update:1",
          state: "done",
          result: { meeting_json: "kept_foreign" },
        },
      ],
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

    const warning = /meeting\.json was NOT updated: it was edited by hand/;
    const section = host.querySelector('[aria-label="Update published"]')!;
    expect(section.querySelector('[role="alert"]')?.textContent).toMatch(warning);
    // The report pane has its own "Update published..." button and result line.
    await act(async () => {
      [...host.querySelectorAll("button")]
        .find((b) => b.textContent?.trim() === "Rendered report")!
        .click();
    });
    await flush();
    const toolbarStatus = host.querySelector(".report-status")!;
    expect(toolbarStatus.querySelector('[role="alert"]')?.textContent).toMatch(warning);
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

describe("W8/W9 UI: N-15 not-connected block and N-19 concise per-target publish plan", () => {
  it("shows ONE combined Not connected block, drops duplicate connect hints, and renders concise Discord block without message text preview", async () => {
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

    // N-19: concise single Discord block, no exact message preview or <pre>.
    const blocks = host.querySelectorAll<HTMLLIElement>("li[data-plan-target]");
    expect(blocks).toHaveLength(1);
    expect(blocks[0].dataset.planTarget).toBe("discord");
    expect(blocks[0].textContent).toContain("Discord:");
    expect(blocks[0].textContent).toContain("summary + thread");
    expect(host.querySelector('[aria-label="Discord message preview"]')).toBeNull();
    expect(host.querySelector("pre")).toBeNull();
    expect(host.textContent).not.toContain("Summary message body");
  });

  it("N-19: renders one concise block per target with counts and omits verbose per-item lists and before/after boxes", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const mockedPlan: PublishPlan = {
      meetingId: "m5",
      cycleId: "NOMAD",
      targets: [
        {
          target: "github",
          mode: "on-approval",
          source: "project",
          global: "on-approval",
          available: true,
          configured: true,
        },
        {
          target: "notion",
          mode: "on-approval",
          source: "project",
          global: "on-approval",
          available: true,
          configured: true,
        },
        {
          target: "discord",
          mode: "on-approval",
          source: "project",
          global: "on-approval",
          available: true,
          configured: true,
        },
      ],
      notConnected: [],
      discordPreview: {
        mode: "webhook",
        destination: "discord.com webhook 1234...5678",
        text: "Exact Discord body text that should not appear",
        messages: ["Exact Discord body text that should not appear"],
        thread: false,
        reportLinkPending: false,
      },
      summary: {
        commit: true,
        pushes: true,
        files: ["meeting.json", "report.md", "transcript.md", "img/0001.png", "img/0002.png"],
        issues: [
          {
            itemId: "i1",
            title: "Order spare thruster valves",
            assignee: "kasia",
            due: null,
            hasDetails: false,
          },
          {
            itemId: "i2",
            title: "Verify antenna mount",
            assignee: null,
            due: "2026-12-01",
            hasDetails: false,
          },
          {
            itemId: "i3",
            title: "Update ground schedule",
            assignee: "jan",
            due: null,
            hasDetails: false,
          },
        ],
        statuses: [
          { proposalId: "s1", target: "#12", open: false },
          { proposalId: "s2", target: "#14", open: true },
        ],
        topicsAdded: ["Battery supplier"],
        topicsSet: [{ id: "t-1", open: false }],
        topics: {
          againstRemote: true,
          unchanged: 2,
          changes: [
            {
              id: "m5-i07",
              change: "added",
              before: null,
              after: {
                text: "Battery supplier",
                status: "open",
                openedIn: "2026-11-13",
                closedIn: null,
              },
              overridesRemote: false,
            },
            {
              id: "t-1",
              change: "changed",
              before: {
                text: "Wheel size",
                status: "open",
                openedIn: "2026-11-06",
                closedIn: null,
              },
              after: {
                text: "Wheel size",
                status: "closed",
                openedIn: "2026-11-06",
                closedIn: "2026-11-13",
              },
              overridesRemote: true,
            },
          ],
        },
        discord: true,
        discordMode: "webhook",
        discordThread: false,
        notion: [
          { itemId: "i1", title: "Order spare thruster valves", existingUrl: null },
          {
            itemId: "i2",
            title: "Verify antenna mount",
            existingUrl: "https://www.notion.so/00000000000000000000000000000001",
          },
        ],
        proposalsPending: 1,
      },
      blocks: [
        {
          code: "public_repo_unconfirmed",
          message: "Public repo unconfirmed",
          visibility: "public",
        },
      ],
      notes: [],
      repo: {
        key: "r1",
        github: "demo-org/nomad-cycles",
        hasRemote: true,
        visibility: "public",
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

    const blocks = [...host.querySelectorAll<HTMLLIElement>("li[data-plan-target]")];
    expect(blocks.map((b) => b.dataset.planTarget)).toEqual(["github", "notion", "discord"]);

    expect(blocks[0].textContent).toContain("GitHub:");
    expect(blocks[0].textContent).toContain("3 issues, report, transcript, 2 screenshots");
    expect(blocks[0].textContent).toContain(
      "2 status changes · topics: 1 added, 1 changed (1 overriding remote)",
    );

    expect(blocks[1].textContent).toContain("Notion:");
    expect(blocks[1].textContent).toContain("2 tasks (1 new, 1 updated)");
    expect(blocks[1].textContent).toContain("Existing pages keep their current status.");

    expect(blocks[2].textContent).toContain("Discord:");
    expect(blocks[2].textContent).toContain("summary");

    // Verbose elements are removed.
    expect(host.querySelector(".plan-lines")).toBeNull();
    expect(host.querySelector(".notion-plan")).toBeNull();
    expect(host.querySelector(".topics-plan")).toBeNull();
    expect(host.querySelector('[aria-label="Discord message preview"]')).toBeNull();
    expect(host.textContent).not.toContain("Exact Discord body text");
    expect(host.textContent).not.toContain("topics.yaml: before and after");
    expect(host.textContent).not.toContain("Planned Notion tasks");
    expect(host.textContent).not.toContain("Order spare thruster valves");

    // Warnings, public-repo confirmation notice, and Publish button remain intact.
    expect(host.textContent).toContain(
      "1 status change is not approved and will not be written back.",
    );
    expect(host.textContent).toContain("demo-org/nomad-cycles is public");
    const publishBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.trim() === "Publish",
    );
    expect(publishBtn).toBeDefined();
    expect(publishBtn!.disabled).toBe(false);

    // The remote-override warning is visible as a status notice.
    const warn = host.querySelector('li[data-plan-target="github"] .notice-warn');
    expect(warn?.getAttribute("role")).toBe("status");
    expect(warn?.textContent).toContain("colleague");

    // A blocker that a confirmation does not solve keeps Publish disabled.
    vi.spyOn(backend, "publishPlan").mockResolvedValue({
      ...mockedPlan,
      blocks: [{ code: "notion_token_missing", message: "Notion token missing", visibility: null }],
    });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <PublishPanel meetingId="m5" cycleId="NOMAD" draftVersion={2} hasNewDraft={false} />
        </BackendProvider>,
      );
    });
    await flush();
    await flushPlanDebounce();
    expect(host.textContent).toContain("Notion token missing");
    const blockedBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find(
      (x) => x.textContent?.trim() === "Publish",
    );
    expect(blockedBtn!.disabled).toBe(true);
  });
});

describe("N-27 UI: status decisions after publication", () => {
  it("marks a changed decision, names the issue in the dialog and clears the mark once sent", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 20 });
    await backend.confirmPublicRepo("NOMAD");
    await backend.setGithubToken("ghp_demoSecretToken0123456789");
    await backend.publishMeeting("m5", ["github"]);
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
    await flushPlanDebounce();
    const card = () => host.querySelector('li[aria-label="Status change #12"]')!;
    const press = async (from: ParentNode, text: string) => {
      const found = [...from.querySelectorAll<HTMLButtonElement>("button")].find(
        (b) => b.textContent?.trim() === text,
      )!;
      await act(async () => found.click());
      await flush();
    };

    await press(card(), "Approve");
    await flushPlanDebounce();
    expect(card().textContent).toContain("Changed, not sent yet. Press Update published...");

    await press(
      host.querySelector('section[aria-label="What was published"]')!,
      "Update published...",
    );
    const dialog = document.body.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Close issue #12");
    await press(dialog, "Send update");
    await waitForOutboxSettled(backend);
    await flushPlanDebounce();
    expect(card().textContent).not.toContain("not sent yet");
    expect(card().textContent).toContain("Sent");
    expect(card().querySelector("textarea")!.disabled).toBe(true);
  });
});
