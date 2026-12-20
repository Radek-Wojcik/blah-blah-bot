import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import type { Backend } from "../ipc/backend";
import { createMockBackend } from "../ipc/mock";
import type { Briefing } from "../ipc/types";
import { ProjectDetailView } from "./ProjectDetail";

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

function findButton(text: string): HTMLButtonElement | undefined {
  return Array.from(host.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent?.trim() === text,
  );
}

/** A local project (no GitHub) whose briefing holds the tasks and topics of unpublished drafts. */
async function localProject(
  doneExtra: { archived?: boolean } = {},
): Promise<{ backend: Backend; setDone: ReturnType<typeof vi.fn> }> {
  const base = createMockBackend({ clockRate: 0 });
  const empty = await base.getBriefing("SANDBOX", false);
  const briefing: Briefing = {
    ...empty,
    groups: [
      {
        kind: "participant",
        participantId: "mira",
        name: "Mira Demo",
        github: null,
        overdueCount: 0,
        tasks: [
          {
            id: "draft:m-1/i1",
            text: "Draw the wiring diagram",
            due: null,
            overdue: false,
            source: "draft",
            issue: null,
            url: null,
            meeting: "2026-11-06",
          },
        ],
      },
    ],
    openCount: 1,
    done: [
      {
        id: "draft:m-1/i2",
        text: "Buy the cable",
        due: null,
        overdue: false,
        source: "draft",
        issue: null,
        url: null,
        meeting: "2026-11-06",
        ...doneExtra,
      },
    ],
    topics: [
      { id: "m-1-i3", text: "Pick the battery supplier", status: "open", openedIn: "2026-11-06" },
    ],
  };
  const setDone = vi.fn(async () => undefined);
  const backend: Backend = {
    ...base,
    getBriefing: async () => briefing,
    setTaskDone: setDone,
  };
  return { backend, setDone };
}

async function render(backend: Backend) {
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <ProjectDetailView cycleId="SANDBOX" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
      </BackendProvider>,
    );
  });
  await flush();
}

describe("a project without a repository", () => {
  it("lists the tasks and topics of unpublished drafts and ticks them under their draft key", async () => {
    const { backend, setDone } = await localProject();
    await render(backend);

    const open = host.querySelector('ol[aria-label="Open tasks"]')!;
    expect(open.textContent).toContain("Draw the wiring diagram");
    expect(open.textContent).toContain("Not published yet");
    expect(host.textContent).toContain("Pick the battery supplier");

    const box = open.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    await act(async () => {
      box.click();
    });
    await flush();
    expect(setDone).toHaveBeenCalledWith("SANDBOX", "draft:m-1/i1", true);
  });

  it("shows the same tasks under All tasks and offers to connect GitHub instead of syncing", async () => {
    const { backend } = await localProject();
    await render(backend);

    expect(findButton("Sync GitHub issues")).toBeUndefined();
    expect(findButton("Connect GitHub…")).toBeDefined();

    await act(async () => {
      findButton("All tasks")!.click();
    });
    await flush();

    expect(host.textContent).toContain("Not linked to GitHub");
    expect(host.textContent).toContain("Draw the wiring diagram");
    expect(host.textContent).toContain("Buy the cable");
    expect(host.textContent).not.toContain("Loading GitHub issues");

    await act(async () => {
      findButton("Connect GitHub…")!.click();
    });
    await flush();
    expect(document.body.querySelector('[role="dialog"]')).not.toBeNull();
  });

  it("the Tasks panel does not list tasks done before the latest meeting", async () => {
    const { backend } = await localProject({ archived: true });
    await render(backend);
    expect(host.querySelector('[aria-label="Done tasks"]')).toBeNull();
    expect(host.textContent).not.toContain("Buy the cable");
  });

  it("does not flash Sync GitHub issues while tasks are still loading", async () => {
    const { backend } = await localProject();
    let resolveTasks!: (value: Awaited<ReturnType<Backend["cycleTasks"]>>) => void;
    const pendingTasks = new Promise<Awaited<ReturnType<Backend["cycleTasks"]>>>((resolve) => {
      resolveTasks = resolve;
    });
    const slowBackend: Backend = {
      ...backend,
      cycleTasks: () => pendingTasks,
    };

    await render(slowBackend);
    expect(findButton("Sync GitHub issues")).toBeUndefined();
    expect(findButton("Connect GitHub…")).toBeUndefined();

    resolveTasks(await backend.cycleTasks("SANDBOX"));
    await flush();
    expect(findButton("Sync GitHub issues")).toBeUndefined();
    expect(findButton("Connect GitHub…")).toBeDefined();
  });

  it("reloads the briefing when cycles-changed fires", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const empty = await base.getBriefing("SANDBOX", false);
    let currentBriefing: Briefing = {
      ...empty,
      openCount: 1,
      groups: [
        {
          kind: "participant",
          participantId: "mira",
          name: "Mira Demo",
          github: null,
          overdueCount: 0,
          tasks: [
            {
              id: "draft:m-1/i1",
              text: "Open task",
              due: null,
              overdue: false,
              source: "draft",
              issue: null,
              url: null,
              meeting: "2026-11-06",
            },
          ],
        },
      ],
      done: [
        {
          id: "draft:m-1/i2",
          text: "Recently done task",
          due: null,
          overdue: false,
          source: "draft",
          issue: null,
          url: null,
          meeting: "2026-11-06",
          archived: false,
        },
      ],
    };
    // The view registers several listeners (cycle facts, briefing): keep and call them all.
    const listeners = new Set<() => void>();
    const backend: Backend = {
      ...base,
      getBriefing: async () => currentBriefing,
      onCyclesChanged: async (cb) => {
        listeners.add(cb);
        return () => {
          listeners.delete(cb);
        };
      },
    };

    await render(backend);
    expect(host.textContent).toContain("Recently done task");

    // Backend archives the done task after a new recording is processed and emits cycles-changed.
    currentBriefing = {
      ...currentBriefing,
      done: currentBriefing.done.map((t) => ({ ...t, archived: true })),
    };
    await act(async () => {
      for (const cb of [...listeners]) cb();
    });
    await flush();

    expect(host.textContent).not.toContain("Recently done task");
  });

  it("keeps the newer briefing when an older slow response arrives after cycles-changed", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const empty = await base.getBriefing("SANDBOX", false);
    const withTask = (text: string): Briefing => ({
      ...empty,
      openCount: 1,
      groups: [
        {
          kind: "participant",
          participantId: "mira",
          name: "Mira Demo",
          github: null,
          overdueCount: 0,
          tasks: [
            {
              id: `draft:m-1/${text}`,
              text,
              due: null,
              overdue: false,
              source: "draft",
              issue: null,
              url: null,
              meeting: "2026-11-06",
            },
          ],
        },
      ],
    });
    let resolveSlow: (b: Briefing) => void = () => undefined;
    const slow = new Promise<Briefing>((r) => {
      resolveSlow = r;
    });
    const listeners = new Set<() => void>();
    let calls = 0;
    const backend: Backend = {
      ...base,
      getBriefing: async () => {
        calls += 1;
        if (calls === 1) return withTask("Cached task");
        if (calls === 2) return slow; // the pull started on mount
        return withTask("Fresh task"); // the reload after cycles-changed
      },
      onCyclesChanged: async (cb) => {
        listeners.add(cb);
        return () => {
          listeners.delete(cb);
        };
      },
    };

    await render(backend);
    expect(host.textContent).toContain("Cached task");
    await act(async () => {
      for (const cb of [...listeners]) cb();
    });
    await flush();
    expect(host.textContent).toContain("Fresh task");

    resolveSlow(withTask("Stale task"));
    await flush();
    expect(host.textContent).toContain("Fresh task");
    expect(host.textContent).not.toContain("Stale task");
  });
});
