import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import type { Backend } from "../ipc/backend";
import { createMockBackend } from "../ipc/mock";
import { ProjectDetailView } from "./ProjectDetail";
import { INBOX_HINT, ProjectsView } from "./Projects";
import { ProjectSettingsModal } from "./ProjectSettingsModal";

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

/** A mock backend that has an Inbox project, listed last on purpose. */
async function backendWithInbox(): Promise<Backend> {
  const base = createMockBackend({ clockRate: 0 });
  await base.createCycle("inbox", "Inbox");
  return {
    ...base,
    listCycles: async () => {
      const list = await base.listCycles();
      return [...list.filter((c) => c.id !== "inbox"), ...list.filter((c) => c.id === "inbox")];
    },
  };
}

describe("the Inbox project", () => {
  it("is listed first with a hint and cannot be moved", async () => {
    const backend = await backendWithInbox();
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const titles = Array.from(host.querySelectorAll("ul[aria-label='Projects'] > li h3")).map(
      (h) => h.textContent ?? "",
    );
    expect(titles[0]).toContain("Inbox");
    expect(titles[0]).toContain("Default");
    expect(host.querySelector("[data-testid='inbox-hint']")?.textContent).toBe(INBOX_HINT);

    const inboxCard = host.querySelector('article[aria-label="Project Inbox"]')!;
    expect(inboxCard.querySelector('button[aria-label^="Move"]')).toBeNull();
    expect(inboxCard.closest("li")?.getAttribute("draggable")).toBe("false");
    // The first movable project cannot go above the Inbox.
    const up = host.querySelector<HTMLButtonElement>('button[aria-label="Move Nomad rover up"]');
    expect(up?.disabled).toBe(true);
  });

  it("shows only the tasks, with no discussion topics and no GitHub controls", async () => {
    const backend = await backendWithInbox();
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="inbox" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.querySelector('section[aria-label="What to discuss next"]')).toBeNull();
    expect(host.textContent).not.toContain("What to discuss next");
    expect(host.querySelectorAll(".project-top-grid > section")).toHaveLength(1);
    expect(host.querySelector('section[aria-label="Tasks"]')).not.toBeNull();
    expect(host.textContent).toContain("Only the tasks assigned to you");
    expect(host.textContent).not.toContain("Connect GitHub");
    expect(host.textContent).not.toContain("All tasks");
  });

  it("hides integrations, style, memory and deletion in its settings", async () => {
    const backend = await backendWithInbox();
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectSettingsModal cycleId="inbox" onClose={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const tabs = Array.from(host.querySelectorAll('[role="tab"]')).map((t) => t.textContent);
    expect(tabs).not.toContain("Integrations");
    expect(host.querySelector("fieldset.danger-zone")).toBeNull();
    expect(host.textContent).toContain("cannot be deleted");

    const reportTab = Array.from(host.querySelectorAll<HTMLButtonElement>('[role="tab"]')).find(
      (t) => t.textContent?.includes("Report"),
    )!;
    await act(async () => {
      reportTab.click();
    });
    await flush();
    expect(host.querySelector('[aria-label="Project style"]')).toBeNull();
    expect(host.textContent).not.toContain("Project memory");
  });

  it("is kept by the mock like the backend: not deletable, no targets or style", async () => {
    const backend = await backendWithInbox();
    await expect(backend.deleteProject("inbox", true, true)).rejects.toMatchObject({
      code: "inbox",
    });
    const { cycle } = await backend.getCycle("inbox");
    const saved = await backend.saveCycle({
      ...cycle,
      name: "One-offs",
      targets: { github: { path: "meetings", issues: true } },
      report: { ...cycle.report, followStyle: true },
    });
    expect(saved.saved).toBe(true);
    expect(saved.details?.cycle.name).toBe("One-offs");
    expect(saved.details?.cycle.targets.github).toBeUndefined();
    expect(saved.details?.cycle.report.followStyle).toBe(false);
  });
});
