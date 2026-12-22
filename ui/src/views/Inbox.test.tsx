import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { INBOX_CYCLE_ID, INBOX_CYCLE_NAME } from "../cycles";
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

/** A mock backend that has the default local project (`inbox`), listed last on purpose. */
async function backendWithInbox(): Promise<Backend> {
  const base = createMockBackend({ clockRate: 0 });
  await base.createCycle(INBOX_CYCLE_ID, INBOX_CYCLE_NAME);
  return {
    ...base,
    listCycles: async () => {
      const list = await base.listCycles();
      return [
        ...list.filter((c) => c.id !== INBOX_CYCLE_ID),
        ...list.filter((c) => c.id === INBOX_CYCLE_ID),
      ];
    },
  };
}

describe("the Default (no context) project", () => {
  it("is listed first with a hint and cannot be moved", async () => {
    const backend = await backendWithInbox();
    const setOrderSpy = vi.spyOn(backend, "setProjectOrder");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const titles = Array.from(host.querySelectorAll("ul[aria-label='Projects'] > li h3")).map((h) =>
      (h.textContent ?? "").replace(/\s+/g, " ").trim(),
    );
    expect(titles[0]).toBe("Default (no context)");
    expect(host.querySelector("[data-testid='inbox-hint']")?.textContent).toBe(INBOX_HINT);

    const inboxCard = host.querySelector('article[aria-label="Project Default (no context)"]')!;
    expect(inboxCard).not.toBeNull();
    expect(inboxCard.querySelector("button.project-drag-handle")).toBeNull();
    expect(inboxCard.closest("li")?.getAttribute("data-movable")).toBe("false");

    // The first movable project cannot go above Default (no context) via Alt+ArrowUp.
    const firstMovableHandle = host.querySelector<HTMLButtonElement>(
      'button.project-drag-handle[aria-label="Reorder Nomad rover"]',
    )!;
    expect(firstMovableHandle).not.toBeNull();
    await act(async () => {
      firstMovableHandle.dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowUp", altKey: true, bubbles: true }),
      );
    });
    await flush();
    expect(setOrderSpy).not.toHaveBeenCalled();

    // Dragging a movable project onto the default project is not allowed and never persists.
    const list = host.querySelector<HTMLUListElement>("ul[aria-label='Projects']")!;
    const items = Array.from(list.querySelectorAll<HTMLLIElement>(":scope > li"));
    vi.spyOn(list, "getBoundingClientRect").mockReturnValue({
      x: 0,
      y: 0,
      left: 0,
      top: 0,
      right: items.length * 360,
      bottom: 200,
      width: items.length * 360,
      height: 200,
      toJSON: () => ({}),
    });
    items.forEach((li, idx) => {
      vi.spyOn(li, "getBoundingClientRect").mockReturnValue({
        x: idx * 360,
        y: 0,
        left: idx * 360,
        top: 0,
        right: idx * 360 + 340,
        bottom: 200,
        width: 340,
        height: 200,
        toJSON: () => ({}),
      });
    });
    const pointerEvt = (type: string, clientX: number, clientY: number) => {
      const Ctor = typeof PointerEvent !== "undefined" ? PointerEvent : MouseEvent;
      const evt = new Ctor(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY });
      Object.defineProperty(evt, "pointerId", { value: 1 });
      return evt;
    };
    await act(async () => {
      firstMovableHandle.dispatchEvent(pointerEvt("pointerdown", 400, 20));
      window.dispatchEvent(pointerEvt("pointermove", 100, 100));
    });
    expect(items[0].classList.contains("project-card-dragover-before")).toBe(false);
    expect(items[0].classList.contains("project-card-dragover-after")).toBe(false);
    await act(async () => {
      window.dispatchEvent(pointerEvt("pointerup", 100, 100));
    });
    await flush();
    expect(setOrderSpy).not.toHaveBeenCalled();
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

    const tabs = Array.from(document.body.querySelectorAll('[role="tab"]')).map(
      (t) => t.textContent,
    );
    expect(tabs).not.toContain("Integrations");
    expect(document.body.querySelector("fieldset.danger-zone")).toBeNull();
    expect(document.body.textContent).toContain("The default project is for one-off meetings");
    expect(document.body.textContent).toContain("cannot be deleted");

    const reportTab = Array.from(
      document.body.querySelectorAll<HTMLButtonElement>('[role="tab"]'),
    ).find((t) => t.textContent?.includes("Report"))!;
    await act(async () => {
      reportTab.click();
    });
    await flush();
    expect(document.body.querySelector('[aria-label="Project style"]')).toBeNull();
    expect(document.body.textContent).not.toContain("Project memory");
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
