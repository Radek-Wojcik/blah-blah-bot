import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import type { Backend } from "../ipc/backend";
import { createMockBackend } from "../ipc/mock";
import { MeetingDetailView } from "./MeetingDetail";
import { ProjectDetailView } from "./ProjectDetail";
import { moveProjectId, ProjectsView, reorderProjectIds } from "./Projects";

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

async function setInputValue(el: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

async function setSelectValue(el: HTMLSelectElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

function browseButton(label: string): HTMLButtonElement {
  const btn = document.body.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
  if (!btn) throw new Error(`Browse button not found: ${label}`);
  return btn;
}

function findButton(text: string, container: ParentNode = document.body): HTMLButtonElement {
  const btn = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent?.trim() === text || b.textContent?.includes(text),
  );
  if (!btn) throw new Error(`Button not found: ${text}`);
  return btn;
}

describe("ProjectsView and ProjectWizard", () => {
  it("renders project cards with briefing summaries and hides standalone section when all meetings belong to projects", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      listMeetings: async () => {
        const list = await base.listMeetings();
        return list.map((m) => ({ ...m, cycleId: "NOMAD" }));
      },
    };
    const onOpenProject = vi.fn();
    const onOpenMeeting = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={onOpenProject} onOpenMeeting={onOpenMeeting} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.textContent).toContain("Nomad rover");
    expect(host.textContent).not.toContain("NOMAD");
    expect(host.textContent).toContain("4 participants");
    expect(host.textContent).toContain("7 open tasks, 2 overdue");
    expect(host.textContent).toContain("Updated 2026-11-12");
    expect(host.querySelector('section[aria-label="Unassigned / standalone meetings"]')).toBeNull();

    const nomadCard = host.querySelector('article[aria-label="Project Nomad rover"]')!;
    await act(async () => {
      findButton("Open project", nomadCard).click();
    });
    expect(onOpenProject).toHaveBeenCalledWith("NOMAD");
  });

  it("shows unassigned / standalone meetings section only when any meeting has cycleId === null", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const onOpenMeeting = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={onOpenMeeting} />
        </BackendProvider>,
      );
    });
    await flush();

    const standalone = host.querySelector(
      'section[aria-label="Unassigned / standalone meetings"]',
    ) as HTMLElement;
    expect(standalone).not.toBeNull();
    expect(standalone.textContent).toContain("Chamber valve ripple filter");

    await act(async () => {
      findButton("Open", standalone).click();
    });
    expect(onOpenMeeting).toHaveBeenCalled();
  });

  it("creates a new project via ProjectWizard and opens it", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const wizardSpy = vi.spyOn(backend, "wizardCreateProject");
    const onOpenProject = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={onOpenProject} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      findButton("New Project").click();
    });
    await flush();

    expect(document.body.querySelectorAll(".wizard-step").length).toBe(2);
    const nameInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Project name"]',
    )!;
    const idInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Project ID"]',
    )!;
    await setInputValue(nameInput, "Lunar Scout");
    expect(idInput.value).toBe("LUNAR-SCOUT");

    await act(async () => {
      findButton("Only on this computer (no GitHub)").click();
    });
    await flush();

    await act(async () => {
      findButton("Next").click();
    });
    await flush();

    await setSelectValue(
      document.body.querySelector<HTMLSelectElement>('select[aria-label="Report language"]')!,
      "en",
    );
    await setSelectValue(
      document.body.querySelector<HTMLSelectElement>('select[aria-label="Default report mode"]')!,
      "template",
    );
    expect(document.body.querySelector('input[aria-label="Discord webhook reference"]')).toBeNull();

    const localSaveCheckbox = document.body.querySelector<HTMLInputElement>(
      '[role="dialog"] input[type="checkbox"]',
    )!;
    await act(async () => {
      localSaveCheckbox.click();
    });
    await flush();

    await act(async () => {
      findButton("Create project").click();
    });
    await flush();

    expect(wizardSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        mode: "auto",
        id: "LUNAR-SCOUT",
        name: "Lunar Scout",
        outputLanguage: "en",
        defaultReportMode: "template",
        githubRepo: null,
        discordWebhookRef: null,
        localSaveEnabled: true,
      }),
    );
    expect(onOpenProject).toHaveBeenCalledWith("LUNAR-SCOUT");
  });

  it("refreshes online project cards on outbox events without hammering offline projects", async () => {
    let outboxListener: (() => void) | null = null;
    let cyclesListener: (() => void) | null = null;
    let openCount = 3;

    const base = createMockBackend({ clockRate: 0 });
    const cycles = [
      {
        id: "ONLINE",
        name: "Online project",
        participants: [],
        participantsCount: 0,
        defaultMode: "fixed" as const,
        repoId: "r1",
        repoPath: "/tmp/online",
        valid: true,
        issues: [],
        stateAsOf: "2026-11-12",
        offline: false,
      },
      {
        id: "OFFLINE",
        name: "Offline project",
        participants: [],
        participantsCount: 0,
        defaultMode: "fixed" as const,
        repoId: "r2",
        repoPath: "/tmp/offline",
        valid: true,
        issues: [],
        stateAsOf: "2026-11-12",
        offline: true,
      },
    ];
    const makeBriefing = (cycleId: string, offline: boolean, count: number) => ({
      cycleId,
      cycleName: cycleId === "ONLINE" ? "Online project" : "Offline project",
      today: "2026-11-12",
      openCount: count,
      overdueCount: 0,
      groups: [],
      done: [],
      topics: [],
      hasRemote: true,
      stateAsOf: "2026-11-12",
      offline,
      fromCache: offline,
      pull: null,
      error: offline ? "network down" : null,
      warnings: [],
    });

    const getBriefing = vi.fn(async (cycleId: string, refresh: boolean) => {
      if (cycleId === "ONLINE") {
        if (refresh) openCount = 5;
        return makeBriefing("ONLINE", false, openCount);
      }
      return makeBriefing("OFFLINE", true, 1);
    });

    const backend: Backend = {
      ...base,
      listCycles: async () => cycles,
      listMeetings: async () => [],
      getBriefing,
      onOutboxChanged: async (cb) => {
        outboxListener = () => cb({ ops: [], offline: [], nowUnixMs: 0 });
        return () => {
          outboxListener = null;
        };
      },
      onCyclesChanged: async (cb) => {
        cyclesListener = cb;
        return () => {
          cyclesListener = null;
        };
      },
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    // Initial mount: ONLINE already has stateAsOf and is not offline -> no refresh=true yet.
    // OFFLINE gets one initial refresh=true attempt.
    expect(getBriefing.mock.calls.filter(([id, r]) => id === "ONLINE" && r === true).length).toBe(
      0,
    );
    expect(getBriefing.mock.calls.filter(([id, r]) => id === "OFFLINE" && r === true).length).toBe(
      1,
    );
    expect(host.textContent).toContain("3 open tasks");

    // Outbox finishes publishing new issues: ONLINE refreshes (refresh=true) and updates card;
    // OFFLINE is NOT hammered again with refresh=true.
    await act(async () => {
      outboxListener?.();
    });
    await flush();

    expect(getBriefing.mock.calls.filter(([id, r]) => id === "ONLINE" && r === true).length).toBe(
      1,
    );
    expect(getBriefing.mock.calls.filter(([id, r]) => id === "OFFLINE" && r === true).length).toBe(
      1,
    );
    expect(host.textContent).toContain("5 open tasks");

    // Subsequent cycles event does not trigger another refresh=true on OFFLINE either.
    await act(async () => {
      cyclesListener?.();
    });
    await flush();

    expect(getBriefing.mock.calls.filter(([id, r]) => id === "OFFLINE" && r === true).length).toBe(
      1,
    );
  });

  it("does not lose outbox refresh=true when a concurrent cycles event cancels the in-flight effect", async () => {
    const base = createMockBackend({ clockRate: 0 });
    let outboxListener: (() => void) | null = null;
    let cyclesListener: (() => void) | null = null;
    let openCount = 3;
    let holdNextCached = false;
    let releaseHeldCached: () => void = () => {};

    const makeCycles = () => [
      {
        id: "ONLINE",
        name: "Online project",
        participants: [],
        participantsCount: 0,
        defaultMode: "fixed" as const,
        repoId: "r-online",
        repoPath: "/tmp/online",
        valid: true,
        issues: [],
        stateAsOf: "2026-11-12",
        offline: false,
      },
    ];
    const makeBriefing = (count: number) => ({
      cycleId: "ONLINE",
      cycleName: "Online project",
      today: "2026-11-12",
      openCount: count,
      overdueCount: 0,
      groups: [],
      done: [],
      topics: [],
      hasRemote: true,
      stateAsOf: "2026-11-12",
      offline: false,
      fromCache: false,
      pull: null,
      error: null,
      warnings: [],
    });

    const getBriefing = vi.fn(async (_cycleId: string, refresh: boolean) => {
      if (!refresh && holdNextCached) {
        holdNextCached = false;
        await new Promise<void>((resolve) => {
          releaseHeldCached = resolve;
        });
      }
      if (refresh) openCount = 7;
      return makeBriefing(openCount);
    });

    const backend: Backend = {
      ...base,
      listCycles: async () => makeCycles(),
      listMeetings: async () => [],
      getBriefing,
      onOutboxChanged: async (cb) => {
        outboxListener = () => cb({ ops: [], offline: [], nowUnixMs: 0 });
        return () => {
          outboxListener = null;
        };
      },
      onCyclesChanged: async (cb) => {
        cyclesListener = cb;
        return () => {
          cyclesListener = null;
        };
      },
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(host.textContent).toContain("3 open tasks");

    // Trigger outbox change while holding its cached getBriefing(false) in flight,
    // then fire a concurrent cycles event that cancels the first effect before it finishes.
    holdNextCached = true;
    await act(async () => {
      outboxListener?.();
    });
    await act(async () => {
      cyclesListener?.();
    });
    releaseHeldCached();
    await flush();

    expect(getBriefing.mock.calls.filter(([id, r]) => id === "ONLINE" && r === true).length).toBe(
      1,
    );
    expect(host.textContent).toContain("7 open tasks");
  });

  it("keeps the newest project list when an older reload answers last", async () => {
    const base = createMockBackend({ clockRate: 0 });
    let cyclesListener: (() => void) | null = null;
    const makeCycle = (id: string, name: string) => ({
      id,
      name,
      participants: [],
      participantsCount: 0,
      defaultMode: "fixed" as const,
      repoId: "r-" + id,
      repoPath: "/tmp/" + id,
      valid: true,
      issues: [],
      stateAsOf: null,
      offline: false,
    });
    const resolvers: ((v: ReturnType<typeof makeCycle>[]) => void)[] = [];
    let calls = 0;
    const backend: Backend = {
      ...base,
      listCycles: () => {
        calls += 1;
        if (calls === 1) return new Promise((resolve) => resolvers.push(resolve));
        return Promise.resolve([makeCycle("A", "Alpha"), makeCycle("B", "Created later")]);
      },
      listMeetings: async () => [],
      onCyclesChanged: async (cb) => {
        cyclesListener = cb;
        return () => {
          cyclesListener = null;
        };
      },
    } as Backend;

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    // The "created" event arrives while the first load is still in flight.
    await act(async () => {
      cyclesListener?.();
    });
    await flush();
    expect(host.textContent).toContain("Created later");
    // The slow, older answer must not wipe the new card.
    await act(async () => {
      resolvers[0]?.([makeCycle("A", "Alpha")]);
    });
    await flush();
    expect(host.textContent).toContain("Created later");
    expect(host.querySelectorAll("ul[aria-label='Projects'] > li").length).toBe(2);
  });

  it("repeats an unfinished first refresh when a cycles event replaces the running one", async () => {
    const base = createMockBackend({ clockRate: 0 });
    let cyclesListener: (() => void) | null = null;
    let releaseFirst: () => void = () => {};
    let refreshCalls = 0;
    const cycle = {
      id: "OFF",
      name: "Remote project",
      participants: [],
      participantsCount: 0,
      defaultMode: "fixed" as const,
      repoId: "r",
      repoPath: "/r",
      valid: true,
      issues: [],
      stateAsOf: null,
      offline: false,
    };
    const briefing = (count: number) => ({
      cycleId: "OFF",
      cycleName: "Remote project",
      today: "2026-11-12",
      openCount: count,
      overdueCount: 0,
      groups: [],
      done: [],
      topics: [],
      hasRemote: true,
      stateAsOf: null,
      offline: false,
      fromCache: false,
      pull: null,
      error: null,
      warnings: [],
    });
    const getBriefing = vi.fn(async (_id: string, refresh: boolean) => {
      if (!refresh) return briefing(1);
      refreshCalls += 1;
      if (refreshCalls === 1) {
        await new Promise<void>((resolve) => {
          releaseFirst = resolve;
        });
        return briefing(1);
      }
      return briefing(9);
    });
    const backend: Backend = {
      ...base,
      listCycles: async () => [cycle],
      listMeetings: async () => [],
      getBriefing,
      onCyclesChanged: async (cb) => {
        cyclesListener = cb;
        return () => {
          cyclesListener = null;
        };
      },
    } as Backend;

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(refreshCalls).toBe(1);
    await act(async () => {
      cyclesListener?.();
    });
    await flush();
    releaseFirst();
    await flush();
    expect(refreshCalls).toBe(2);
    expect(host.textContent).toContain("9 open tasks");
  });
});

describe("ProjectDetailView, ProjectSettingsModal, and ImportMeetingModal", () => {
  it("renders top-5 urgent tasks with collapsible overflow, briefing refresh, and safe GitHub links", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      listMeetings: async () => {
        const list = await base.listMeetings();
        return list.map((m) =>
          m.id === "m4" ? { ...m, cycleId: "NOMAD", reportUrl: "javascript:alert(1)" } : m,
        );
      },
    };
    const briefingSpy = vi.spyOn(backend, "getBriefing");
    const onOpenMeeting = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={onOpenMeeting} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.querySelector(".project-top-grid")).not.toBeNull();
    expect(host.textContent).toContain("What to discuss next");
    expect(host.textContent).toContain("Tasks");
    expect(host.textContent).not.toContain("Action items");
    expect(host.textContent).not.toContain("NOMAD");
    expect(host.textContent).toContain("Agree on the date of the first field test");

    // Only 2 top panels (no duplicate right-hand Tasks panel).
    expect(host.querySelectorAll(".project-top-grid > section")).toHaveLength(2);

    // 7 open tasks in NOMAD mock: top 5 shown directly (numbered 1..5), remaining 2 inside <details>.
    const topTaskRows = host.querySelectorAll('ol[aria-label="Open tasks"] > li');
    expect(topTaskRows.length).toBe(5);
    expect(topTaskRows[0].textContent).toContain("1.");
    expect(topTaskRows[0].textContent).toContain("Open");
    const overflowDetails = host.querySelector('section[aria-label="Tasks"] details');
    expect(overflowDetails).not.toBeNull();
    expect(overflowDetails?.textContent).toContain("Show 2 more tasks");

    // Refresh button calls getBriefing(cycleId, true).
    briefingSpy.mockClear();
    await act(async () => {
      findButton("Refresh").click();
    });
    await flush();
    expect(briefingSpy).toHaveBeenCalledWith("NOMAD", true);

    // Safe GitHub link for m5 is rendered; unsafe javascript: URL on m4 is not rendered as anchor.
    const links = Array.from(
      host.querySelectorAll<HTMLAnchorElement>('ul[aria-label="Meetings list"] a'),
    );
    expect(links.length).toBe(1);
    expect(links[0].href).toContain("https://github.com/demo-org/nomad-cycles");

    await act(async () => {
      findButton("Open").click();
    });
    expect(onOpenMeeting).toHaveBeenCalled();
  });

  it("opens ProjectSettingsModal and saves machine-local preferences and project settings", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const savePrefsSpy = vi.spyOn(backend, "saveProjectPrefs");
    const saveCycleSpy = vi.spyOn(backend, "saveCycle");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const gearBtn = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="Project settings"]',
    )!;
    await act(async () => {
      gearBtn.click();
    });
    await flush();

    // Toggle HelpPopover on local auto-save.
    const helpBtn = document.body.querySelector<HTMLButtonElement>("button.help-popover-btn")!;
    await act(async () => {
      helpBtn.click();
    });
    expect(document.querySelector(".help-popover-card")).not.toBeNull();

    // Enable local save & override LLM backend.
    const autoExportCheck = document.body.querySelector<HTMLInputElement>(
      'form[aria-label="Machine-local project preferences"] input[type="checkbox"]',
    )!;
    await act(async () => {
      autoExportCheck.click();
    });
    await setSelectValue(
      document.body.querySelector<HTMLSelectElement>(
        'select[aria-label="Model backend override"]',
      )!,
      "external",
    );
    await setInputValue(
      document.body.querySelector<HTMLInputElement>('input[aria-label="Model override value"]')!,
      "qwen2.5-14b",
    );

    await act(async () => {
      findButton("Save local preferences").click();
    });
    await flush();

    expect(savePrefsSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        cycleId: "NOMAD",
        localSaveEnabled: true,
        llmKindOverride: "external",
        llmModelOverride: "qwen2.5-14b",
      }),
    );

    // Switch to People & Glossary tab and update project name.
    await act(async () => {
      findButton("People & Glossary").click();
    });
    await flush();

    await setInputValue(
      document.body.querySelector<HTMLInputElement>('input[aria-label="Project name"]')!,
      "Nomad Rover Mk2",
    );
    await act(async () => {
      findButton("Save project settings").click();
    });
    await flush();

    expect(saveCycleSpy).toHaveBeenCalledWith(
      expect.objectContaining({ id: "NOMAD", name: "Nomad Rover Mk2" }),
    );
  });

  it("lets a project override the global audio retention and saves the choice", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const savePrefsSpy = vi.spyOn(backend, "saveProjectPrefs");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!
        .click();
    });
    await flush();

    const select = document.body.querySelector<HTMLSelectElement>(
      'select[aria-label="Audio retention override"]',
    )!;
    // A project follows the global setting until it chooses otherwise; the global default is
    // to delete.
    expect(select.value).toBe("");
    expect(select.options[0].textContent).toContain("Use the global setting");
    expect(select.options[0].textContent).toContain("currently: delete audio");
    expect(Array.from(select.options).map((o) => o.value)).toEqual(["", "keep", "delete"]);

    // The popover explains it in the same words as the global setting.
    const help = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="Help: Keep audio after processing"]',
    )!;
    await act(async () => {
      help.click();
    });
    expect(document.querySelector(".help-popover-card")!.textContent).toContain("several GB");

    await setSelectValue(select, "keep");
    await act(async () => {
      findButton("Save local preferences").click();
    });
    await flush();
    expect(savePrefsSpy).toHaveBeenCalledWith(
      expect.objectContaining({ cycleId: "NOMAD", audioRetention: "keep" }),
    );
    expect((await backend.getProjectPrefs("NOMAD")).audioRetention).toBe("keep");

    // Back to "use the global setting" clears the override.
    await setSelectValue(select, "");
    await act(async () => {
      findButton("Save local preferences").click();
    });
    await flush();
    expect(savePrefsSpy).toHaveBeenLastCalledWith(
      expect.objectContaining({ cycleId: "NOMAD", audioRetention: null }),
    );
    expect((await backend.getProjectPrefs("NOMAD")).audioRetention).toBeNull();
  });

  it("detects video extension in ImportMeetingModal and imports with audio_and_slides", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const importSpy = vi.spyOn(backend, "importMeeting");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      findButton("+ Add meeting").click();
    });
    await flush();

    const pathInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Audio or video file path"]',
    )!;

    // Audio file hides video mode cards.
    await setInputValue(pathInput, "C:\\Audio\\sync.mp3");
    expect(document.body.querySelector(".import-mode-cards")).toBeNull();

    // Video file shows Audio only vs Audio + Visual Slides cards.
    await setInputValue(pathInput, "C:\\Videos\\sprint-demo.mkv");
    const cards = document.body.querySelector(".import-mode-cards");
    expect(cards).not.toBeNull();
    expect(cards?.textContent).toContain("Audio only");
    expect(cards?.textContent).toContain("Audio + Visual Slides");

    await act(async () => {
      findButton("Audio + Visual Slides").click();
    });
    await act(async () => {
      findButton("Import meeting").click();
    });
    await flush();

    expect(importSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        cycleId: "NOMAD",
        filePath: "C:\\Videos\\sprint-demo.mkv",
        mediaMode: "audio_and_slides",
        processNow: true,
      }),
    );
    expect(document.body.textContent).toContain("sprint-demo");
  });

  it("uses MeetingSummary.cycleId directly without N+1 IPC calls and renders GitHub issue sync & All tasks", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const draftSpy = vi.spyOn(base, "getDraft");
    const voicesSpy = vi.spyOn(base, "getMeetingVoices");
    const pullSpy = vi.spyOn(base, "pullCycleRepo");
    const backend: Backend = {
      ...base,
      listMeetings: async () => [
        {
          id: "m-fresh",
          title: "Fresh 0-participant meeting",
          startedUnixMs: Date.now(),
          durationMs: 60_000,
          state: "stopped",
          trackCount: 1,
          screenshotCount: 0,
          cycleId: "NOMAD",
        },
      ],
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    // Unprocessed 0-participant meeting with cycleId appears without calling getDraft/getMeetingVoices.
    expect(host.textContent).toContain("Fresh 0-participant meeting");
    expect(draftSpy).not.toHaveBeenCalled();
    expect(voicesSpy).not.toHaveBeenCalled();

    // Toggle "All tasks" to view GitHub issues and sync from GitHub.
    await act(async () => {
      findButton("All tasks").click();
    });
    await flush();
    expect(host.querySelector('ol[aria-label="Open GitHub issues"]')).not.toBeNull();
    expect(host.textContent).toContain("demo-org/nomad-cycles");

    await act(async () => {
      findButton("Sync GitHub issues").click();
    });
    await flush();
    expect(pullSpy).toHaveBeenCalledWith("team-cycles");
    expect(host.textContent).toContain("GitHub issues synced.");
  });

  it("splits the done issues of All tasks into recently done and archived", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const issue = (number: number, archived: boolean) => ({
      number,
      title: `Closed task ${number}`,
      assignee: null,
      url: null,
      meeting: null,
      archived,
    });
    const backend: Backend = {
      ...base,
      cycleTasks: async (id) => ({
        ...(await base.cycleTasks(id)),
        done: [issue(1, false), issue(2, true), issue(3, true)],
      }),
    };
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      findButton("All tasks").click();
    });
    await flush();

    const recent = host.querySelector('ol[aria-label="Done GitHub issues"]')!;
    const archived = host.querySelector('ol[aria-label="Archived GitHub issues"]')!;
    expect(recent.querySelectorAll("li")).toHaveLength(1);
    expect(archived.querySelectorAll("li")).toHaveLength(2);
    const summaries = Array.from(host.querySelectorAll("summary")).map((s) => s.textContent);
    expect(summaries).toContain("Done (3)");
    expect(summaries).toContain("Archived (2)");
    expect(archived.closest("details")!.open).toBe(false);
  });

  it("edits GitHub repository link and stores/tests/clears Discord webhook inside ProjectSettingsModal Integrations", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const setRepoSpy = vi.spyOn(backend, "setGithubRepo");
    const testGithubSpy = vi.spyOn(backend, "testGithubAccess");
    const setSecretSpy = vi.spyOn(backend, "setTargetSecret");
    const testWebhookSpy = vi.spyOn(backend, "testDiscordWebhook");
    const clearSecretSpy = vi.spyOn(backend, "clearTargetSecret");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!
        .click();
    });
    await flush();

    await act(async () => {
      findButton("Integrations").click();
    });
    await flush();

    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="GitHub details"]')!
        .click();
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Discord details"]')!
        .click();
    });
    await flush();

    // GitHub repository link editing & access test.
    const repoForm = document.body.querySelector<HTMLElement>(
      '[role="form"][aria-label="GitHub repository of team-cycles"]',
    )!;
    expect(repoForm).not.toBeNull();
    const repoInput = repoForm.querySelector<HTMLInputElement>('input[placeholder="owner/name"]')!;
    await setInputValue(repoInput, "demo-org/updated-nomad");
    await act(async () => {
      findButton("Save link").click();
    });
    await flush();
    // A clone moving to another repository asks first, like any project.
    await act(async () => {
      findButton("Switch repository").click();
    });
    await flush();
    expect(setRepoSpy).toHaveBeenCalledWith("team-cycles", "demo-org/updated-nomad", "");

    await act(async () => {
      findButton("Test access").click();
    });
    await flush();
    expect(testGithubSpy).toHaveBeenCalledWith("NOMAD");

    // Discord webhook store / test / clear.
    const webhookGroup = document.body.querySelector<HTMLElement>(
      '[role="form"][aria-label="Webhook for cred:discord/nomad"]',
    )!;
    expect(webhookGroup).not.toBeNull();
    const webhookInput = webhookGroup.querySelector<HTMLInputElement>('input[type="password"]')!;
    await setInputValue(
      webhookInput,
      "https://discord.com/api/webhooks/000000000000000999/secret-token",
    );
    await act(async () => {
      findButton("Store", webhookGroup).click();
    });
    await flush();
    expect(setSecretSpy).toHaveBeenCalledWith(
      "cred:discord/nomad",
      "https://discord.com/api/webhooks/000000000000000999/secret-token",
    );
    expect(webhookGroup.textContent).toContain("0000...0999");

    await act(async () => {
      findButton("Test webhook", webhookGroup).click();
    });
    await flush();
    expect(testWebhookSpy).toHaveBeenCalledWith("cred:discord/nomad");
    expect(webhookGroup.textContent).toContain("The webhook exists.");

    await act(async () => {
      findButton("Clear", webhookGroup).click();
    });
    await flush();
    expect(clearSecretSpy).toHaveBeenCalledWith("cred:discord/nomad");
    expect(webhookGroup.textContent).toContain("No webhook stored");
  });

  it("deletes a project only after typing its name to confirm", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const deleteSpy = vi.spyOn(backend, "deleteProject");
    const onBack = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={onBack} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!
        .click();
    });
    await flush();

    await act(async () => {
      findButton("Delete project").click();
    });
    await flush();

    const confirmBtn = findButton("Confirm delete project");
    expect(confirmBtn.disabled).toBe(true);

    const confirmInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Confirm project name"]',
    )!;
    await setInputValue(confirmInput, "Wrong");
    expect(findButton("Confirm delete project").disabled).toBe(true);

    const cycle = await backend.getCycle("NOMAD");
    await setInputValue(confirmInput, cycle.cycle.name);
    expect(findButton("Confirm delete project").disabled).toBe(false);

    await act(async () => {
      findButton("Confirm delete project").click();
      await Promise.resolve();
    });
    await flush();

    expect(deleteSpy).toHaveBeenCalledWith("NOMAD", false, false);
    expect(onBack).toHaveBeenCalledTimes(1);
    expect((await backend.listCycles()).some((c) => c.id === "NOMAD")).toBe(false);
  });

  it("blocks deleting only the project with an active recording and allows other projects", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    await backend.createCycle("OTHER", "Other Project");
    const sources = await backend.listSources();
    await backend.startRecording({
      sourceIds: [sources[0].id],
      report: { cycleId: "NOMAD", mode: "auto", template: null, meetingType: "sync" },
    });

    const onBack = vi.fn();
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={onBack} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!
        .click();
    });
    await flush();

    await act(async () => {
      findButton("Delete project").click();
    });
    await flush();

    const cycle = await backend.getCycle("NOMAD");
    await setInputValue(
      document.body.querySelector<HTMLInputElement>('input[aria-label="Confirm project name"]')!,
      cycle.cycle.name,
    );
    await act(async () => {
      findButton("Confirm delete project").click();
      await Promise.resolve();
    });
    await flush();

    expect(document.body.querySelector('[role="alert"]')?.textContent).toContain(
      "Stop the recording first",
    );
    expect(onBack).not.toHaveBeenCalled();
    expect((await backend.listCycles()).some((c) => c.id === "NOMAD")).toBe(true);

    // Deleting a different project while NOMAD is recording succeeds.
    await backend.deleteProject("OTHER", false, false);
    expect((await backend.listCycles()).some((c) => c.id === "OTHER")).toBe(false);
  });

  it("keeps the delete section outside the preferences form and resets it on cancel", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!
        .click();
    });
    await flush();

    const dangerZone = document.body.querySelector("fieldset.danger-zone")!;
    expect(dangerZone.closest("form")).toBeNull();

    await act(async () => {
      findButton("Delete project").click();
    });
    await flush();
    const boxes = () =>
      Array.from(
        document.body.querySelectorAll<HTMLInputElement>(
          'fieldset.danger-zone input[type="checkbox"]',
        ),
      );
    await act(async () => {
      for (const box of boxes()) box.click();
    });
    expect(boxes().every((b) => b.checked)).toBe(true);

    await act(async () => {
      findButton("Cancel").click();
    });
    await act(async () => {
      findButton("Delete project").click();
    });
    await flush();
    expect(boxes().every((b) => !b.checked)).toBe(true);
  });

  it("ticks a task done and moves it to Done", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const setDoneSpy = vi.spyOn(backend, "setTaskDone");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const openList = host.querySelector('ol[aria-label="Open tasks"]')!;
    const firstCheckbox = openList.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(firstCheckbox.checked).toBe(false);

    await act(async () => {
      firstCheckbox.click();
    });
    await flush();

    expect(setDoneSpy).toHaveBeenCalledTimes(1);
    const doneList = host.querySelector('ol[aria-label="Done tasks"]')!;
    expect(doneList.querySelectorAll("li").length).toBeGreaterThan(0);
  });

  it("shows an error and still refreshes tasks when setTaskDone fails to sync with GitHub", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const origSetTaskDone = backend.setTaskDone.bind(backend);
    vi.spyOn(backend, "setTaskDone").mockImplementation(async (c, k, d) => {
      await origSetTaskDone(c, k, d);
      throw {
        code: "not_found",
        message: "Saved locally, but could not update GitHub: GitHub issue #9 is not linked",
      };
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const openList = host.querySelector('ol[aria-label="Open tasks"]')!;
    const firstCheckbox = openList.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    await act(async () => {
      firstCheckbox.click();
    });
    await flush();

    expect(host.textContent).toContain("could not update GitHub");
    const doneList = host.querySelector('ol[aria-label="Done tasks"]')!;
    expect(doneList.querySelectorAll("li").length).toBeGreaterThan(0);
  });

  it("labels done meetings Reprocess with confirmation and hides published ones", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const processSpy = vi.spyOn(backend, "processMeeting");
    const listSpy = vi.spyOn(backend, "listMeetings").mockResolvedValue([
      {
        id: "m-done-unlocked",
        title: "Unpublished done",
        startedUnixMs: 1000,
        durationMs: 60_000,
        state: "stopped",
        trackCount: 1,
        screenshotCount: 0,
        job: "done",
        cycleId: "NOMAD",
        reportUrl: null,
      },
      {
        id: "m-done-published",
        title: "Published done",
        startedUnixMs: 2000,
        durationMs: 60_000,
        state: "stopped",
        trackCount: 1,
        screenshotCount: 0,
        job: "done",
        cycleId: "NOMAD",
        reportUrl: "https://github.com/org/repo/blob/main/report.md",
      },
    ]);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(listSpy).toHaveBeenCalled();

    // Newest meeting first (startedUnixMs: 2000 before 1000).
    const rows = Array.from(document.body.querySelectorAll('ul[aria-label="Meetings list"] > li'));
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain("Published done");
    expect(rows[1].textContent).toContain("Unpublished done");
    const publishedReprocess = Array.from(rows[0].querySelectorAll("button")).find(
      (b) => b.textContent?.trim() === "Reprocess",
    );
    expect(publishedReprocess).toBeUndefined();
    const unlockedBtn = findButton("Reprocess", rows[1]);
    expect(unlockedBtn.disabled).toBe(false);
    expect(unlockedBtn.getAttribute("title")).toContain("Analyze this meeting again");

    await act(async () => {
      unlockedBtn.click();
    });
    await flush();

    const dialog = document.body.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("What it does:");
    expect(dialog.textContent).toContain("When to use it:");
    expect(dialog.textContent).toContain("What is kept:");
    expect(dialog.textContent).toContain("manual edits to the draft or report are not overwritten");
    expect(processSpy).not.toHaveBeenCalled();

    await act(async () => {
      findButton("Reprocess", dialog).click();
    });
    await flush();
    expect(processSpy).toHaveBeenCalledWith("m-done-unlocked");
  });

  it("removes tasks from the list, paginates meetings at 10 newest-first, and uses single-column meetings list", async () => {
    window.localStorage.clear();
    const base = createMockBackend({ clockRate: 0 });
    const manyMeetings = Array.from({ length: 12 }, (_, i) => ({
      id: `m-${i + 1}`,
      title: `Meeting #${i + 1}`,
      startedUnixMs: 1_700_000_000_000 + i * 60_000,
      durationMs: 60_000,
      state: "stopped" as const,
      trackCount: 1,
      screenshotCount: 0,
      cycleId: "NOMAD",
    }));
    const backend: Backend = {
      ...base,
      listMeetings: async () => manyMeetings,
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    // Remove the first task from the list and verify it disappears.
    const removeBtn = host.querySelector<HTMLButtonElement>(
      'ol[aria-label="Open tasks"] button.task-remove-btn',
    )!;
    expect(removeBtn).not.toBeNull();
    await act(async () => {
      removeBtn.click();
    });
    await flush();
    expect(host.textContent).toContain("1 task hidden from list.");
    expect(host.textContent).not.toContain("Order the battery pack");

    // Meetings list has no cycle-rows-wide class, shows 10 newest first, and reveals 2 more on Show more.
    const meetingsUl = host.querySelector('ul[aria-label="Meetings list"]')!;
    expect(meetingsUl.classList.contains("cycle-rows-wide")).toBe(false);
    const initialRows = meetingsUl.querySelectorAll("li");
    expect(initialRows).toHaveLength(10);
    expect(initialRows[0].textContent).toContain("Meeting #12");
    expect(initialRows[9].textContent).toContain("Meeting #3");

    await act(async () => {
      findButton("Show more (2 remaining)").click();
    });
    await flush();
    expect(meetingsUl.querySelectorAll("li")).toHaveLength(12);
    window.localStorage.clear();
  });

  it("hides report mode, template and meeting types under collapsed Advanced with HelpPopovers", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!
        .click();
    });
    await flush();

    await act(async () => {
      findButton("Report & Templates").click();
    });
    await flush();

    const adv = document.body.querySelector<HTMLDetailsElement>("details.advanced-section")!;
    expect(adv).not.toBeNull();
    expect(adv.open).toBe(false);

    await act(async () => {
      adv.querySelector("summary")!.click();
    });
    await flush();
    expect(adv.open).toBe(true);
    expect(adv.querySelectorAll("button.help-popover-btn").length).toBeGreaterThanOrEqual(3);

    // Open Default report mode HelpPopover and verify all 4 modes with examples are shown.
    const modeHelpBtn = adv.querySelector<HTMLButtonElement>(
      'button[aria-label="Help: Default report mode"]',
    )!;
    expect(modeHelpBtn).not.toBeNull();
    await act(async () => {
      modeHelpBtn.click();
    });
    await flush();
    const popover = document.querySelector(".help-popover-card")!;
    expect(popover).not.toBeNull();
    for (const label of ["Auto:", "Fixed:", "Template:", "By type:"]) {
      expect(popover.textContent).toContain(label);
    }
    expect(popover.textContent).toContain("Example:");
  });

  it("shows project style preview, Follow project style switch, and Reset style button", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const details = await backend.getCycle("NOMAD");
    const seeded = structuredClone(details.cycle!);
    seeded.report.followStyle = true;
    seeded.report.style = {
      sections: [
        { id: "progress", title: "Progress", manual: false },
        { id: "risks", title: "Risks", manual: true },
      ],
      itemStyle: "Concise bullet items (~8 words).",
      learnedFrom: ["m1", "m2", "m3"],
    };
    await backend.saveCycle(seeded);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!
        .click();
    });
    await flush();

    await act(async () => {
      findButton("Report & Templates").click();
    });
    await flush();

    const styleBox = document.body.querySelector('[aria-label="Project style"]')!;
    expect(styleBox).not.toBeNull();
    expect(styleBox.textContent).toContain("Progress");
    expect(styleBox.textContent).toContain("Risks");
    expect(styleBox.textContent).toContain("manual");
    expect(styleBox.textContent).toContain("Learned from 3 meetings.");

    const followToggle = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Follow project style"]',
    )!;
    expect(followToggle.checked).toBe(true);

    // Toggle Follow project style off and reset style.
    await act(async () => {
      followToggle.click();
    });
    await flush();
    expect(followToggle.checked).toBe(false);

    const resetBtn = findButton("Reset style");
    expect(resetBtn.disabled).toBe(false);
    await act(async () => {
      resetBtn.click();
    });
    await flush();
    expect(styleBox.textContent).toContain("No project style learned yet");
    expect(findButton("Reset style").disabled).toBe(true);

    // Save changes and verify persisted state.
    await act(async () => {
      findButton("Save project settings").click();
    });
    await flush();
    const after = await backend.getCycle("NOMAD");
    expect(after.cycle?.report.followStyle).toBe(false);
    expect(after.cycle?.report.style).toBeUndefined();
  });

  async function openReportSettings(backend: Backend) {
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      host.querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!.click();
    });
    await flush();
    await act(async () => {
      findButton("Report & Templates").click();
    });
    await flush();
  }

  it("treats a project from an older file without style fields as following an empty style", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const details = await backend.getCycle("NOMAD");
    const seeded = structuredClone(details.cycle!);
    delete seeded.report.followStyle;
    delete seeded.report.style;
    await backend.saveCycle(seeded);

    await openReportSettings(backend);
    const styleBox = document.body.querySelector('[aria-label="Project style"]')!;
    expect(
      document.body.querySelector<HTMLInputElement>('input[aria-label="Follow project style"]')!
        .checked,
    ).toBe(true);
    expect(styleBox.textContent).toContain("No project style learned yet");
    expect(findButton("Reset style").disabled).toBe(true);
  });

  it("resets the project memory only after a confirmation and never shows its content", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const reset = vi.spyOn(backend, "resetProjectMemory");
    await openReportSettings(backend);

    const box = document.body.querySelector('[aria-label="Project memory"]')!;
    expect(box).not.toBeNull();
    // No content, no preview: only the button.
    expect(box.querySelector("textarea, input, ul, ol, pre")).toBeNull();

    await act(async () => {
      findButton("Reset project memory").click();
    });
    await flush();
    // Asked first; nothing is reset yet.
    expect(reset).not.toHaveBeenCalled();
    expect(
      document.body.querySelector('[aria-label="Confirm project memory reset"]'),
    ).not.toBeNull();

    await act(async () => {
      findButton("Cancel", box).click();
    });
    await flush();
    expect(reset).not.toHaveBeenCalled();

    await act(async () => {
      findButton("Reset project memory").click();
    });
    await flush();
    await act(async () => {
      findButton("Confirm reset").click();
    });
    await flush();
    expect(reset).toHaveBeenCalledTimes(1);
    expect(reset).toHaveBeenCalledWith("NOMAD");
    expect(box.textContent).toContain("Project memory was reset.");
  });

  it("shows the error and stays open when the project memory reset fails", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    vi.spyOn(backend, "resetProjectMemory").mockRejectedValue(new Error("disk is full"));
    await openReportSettings(backend);

    await act(async () => {
      findButton("Reset project memory").click();
    });
    await flush();
    await act(async () => {
      findButton("Confirm reset").click();
    });
    await flush();
    const box = document.body.querySelector('[aria-label="Project memory"]')!;
    expect(box.textContent).toContain("disk is full");
    expect(box.textContent).not.toContain("Project memory was reset.");
    // Still asking, so the user can try again or cancel.
    expect(
      document.body.querySelector('[aria-label="Confirm project memory reset"]'),
    ).not.toBeNull();
  });

  it("explains where the project memory is stored and when it leaves the computer", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    await openReportSettings(backend);
    const help = document.body.querySelector('[aria-label="Project memory"] button')!;
    await act(async () => {
      (help as HTMLButtonElement).click();
    });
    await flush();
    const text = document.querySelector(".help-popover-card")?.textContent ?? "";
    expect(text).toContain("stored only on this computer");
    expect(text).toContain("cloud backend");
  });

  it("saves the report detail level and shows Standard for a project from an older file", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const details = await backend.getCycle("NOMAD");
    const seeded = structuredClone(details.cycle!);
    delete seeded.report.detailLevel;
    await backend.saveCycle(seeded);

    await openReportSettings(backend);
    const select = document.body.querySelector<HTMLSelectElement>(
      'select[aria-label="Report detail level"]',
    )!;
    expect(select.value).toBe("standard");

    await setSelectValue(select, "detailed");
    await act(async () => {
      findButton("Save project settings").click();
    });
    await flush();
    const after = await backend.getCycle("NOMAD");
    expect(after.cycle?.report.detailLevel).toBe("detailed");
  });

  it("marks sections that are shown when empty and tolerates a style without sections", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const details = await backend.getCycle("NOMAD");
    const seeded = structuredClone(details.cycle!);
    seeded.report.style = {
      sections: [{ id: "risks", title: "Risks", manual: true, renderEmpty: true }],
      itemStyle: "",
      learnedFrom: [],
    };
    await backend.saveCycle(seeded);

    await openReportSettings(backend);
    const styleBox = document.body.querySelector('[aria-label="Project style"]')!;
    expect(styleBox.textContent).toContain("show when empty");
    expect(styleBox.querySelector("ol li")).not.toBeNull();
    expect(findButton("Reset style").disabled).toBe(false);
  });

  it("shows a style with only an item style when its sections are missing or null", async () => {
    for (const sections of [undefined, null]) {
      const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
      const details = await backend.getCycle("NOMAD");
      const seeded = structuredClone(details.cycle!);
      seeded.report.style = { sections, itemStyle: "Concise bullet items." };
      await backend.saveCycle(seeded);

      await openReportSettings(backend);
      const styleBox = document.body.querySelector('[aria-label="Project style"]')!;
      expect(styleBox.textContent).toContain("Concise bullet items.");
      expect(styleBox.querySelector("ol")).toBeNull();
      expect(findButton("Reset style").disabled).toBe(false);
      await act(async () => {
        root.unmount();
      });
      root = createRoot(host);
    }
  });

  it("clears the stored style when saved with the reset flag", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const details = await backend.getCycle("NOMAD");
    const seeded = structuredClone(details.cycle!);
    seeded.report.style = { sections: [{ id: "risks", title: "Risks" }], itemStyle: "x" };
    await backend.saveCycle(seeded);
    const again = structuredClone((await backend.getCycle("NOMAD")).cycle!);
    again.report.resetStyle = true;
    await backend.saveCycle(again);
    expect((await backend.getCycle("NOMAD")).cycle?.report.style).toBeUndefined();
  });

  it("copies the project ID from the collapsed Advanced section", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      host.querySelector<HTMLButtonElement>('button[aria-label="Project settings"]')!.click();
    });
    await flush();
    await act(async () => {
      findButton("People & Glossary", document.body).click();
    });
    await flush();
    const advanced = Array.from(document.querySelectorAll<HTMLDetailsElement>("details")).find(
      (d) => d.querySelector("summary")?.textContent === "Advanced",
    )!;
    expect(advanced.open).toBe(false);
    await act(async () => {
      findButton("Copy", advanced).click();
    });
    await flush();
    expect(writeText).toHaveBeenCalledWith("NOMAD");
    expect(findButton("Copied", advanced)).not.toBeUndefined();
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
  });
});

describe("native file dialogs", () => {
  async function openImportModal(backend: Backend) {
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      findButton("+ Add meeting").click();
    });
    await flush();
  }

  it("imports the path the file dialog returned", async () => {
    const backend = createMockBackend({
      clockRate: 0,
      jobStepMs: 5000,
      pick: { file: "D:\\Calls\\kickoff.mp4" },
    });
    const pickSpy = vi.spyOn(backend, "pickFile");
    const importSpy = vi.spyOn(backend, "importMeeting");
    await openImportModal(backend);

    await act(async () => {
      browseButton("Browse for the audio or video file").click();
    });
    await flush();

    expect(pickSpy).toHaveBeenCalledWith(expect.objectContaining({ kind: "media" }));
    const pathInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Audio or video file path"]',
    )!;
    expect(pathInput.value).toBe("D:\\Calls\\kickoff.mp4");
    expect(document.body.querySelector(".import-mode-cards")).not.toBeNull();

    await act(async () => {
      findButton("Import meeting").click();
    });
    await flush();
    expect(importSpy).toHaveBeenCalledWith(
      expect.objectContaining({ cycleId: "NOMAD", filePath: "D:\\Calls\\kickoff.mp4" }),
    );
  });

  it("does not import and shows no path after a cancelled dialog", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000, pick: { file: null } });
    const importSpy = vi.spyOn(backend, "importMeeting");
    await openImportModal(backend);

    await act(async () => {
      browseButton("Browse for the audio or video file").click();
    });
    await flush();

    const pathInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Audio or video file path"]',
    )!;
    expect(pathInput.value).toBe("");
    expect(findButton("Import meeting").disabled).toBe(true);
    expect(importSpy).not.toHaveBeenCalled();
    expect(document.body.querySelector('[role="alert"]')).toBeNull();
  });

  it("shows a clear error and keeps the field empty when the dialog gives no path", async () => {
    const base = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const backend: Backend = {
      ...base,
      pickFile: async () => {
        throw new Error("The file dialog did not return a path. Type the path instead.");
      },
    };
    await openImportModal(backend);

    await act(async () => {
      browseButton("Browse for the audio or video file").click();
    });
    await flush();

    expect(document.body.querySelector('[role="alert"]')?.textContent).toContain(
      "did not return a path",
    );
    const pathInput = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="Audio or video file path"]',
    )!;
    expect(pathInput.value).toBe("");
  });

  it("fills the project folder in the wizard from the folder dialog", async () => {
    const backend = createMockBackend({ clockRate: 0, pick: { folder: "D:\\Teams\\notes" } });
    const folderSpy = vi.spyOn(backend, "pickFolder");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      findButton("New Project").click();
    });
    await flush();
    await setInputValue(
      document.body.querySelector<HTMLInputElement>('input[aria-label="Project name"]')!,
      "Lunar Scout",
    );
    await act(async () => {
      findButton("Connect existing repository").click();
    });
    await flush();
    await act(async () => {
      findButton("Next").click();
    });
    await flush();
    await act(async () => {
      browseButton("Browse for the existing local folder").click();
    });
    await flush();

    expect(folderSpy).toHaveBeenCalledTimes(1);
    expect(
      document.body.querySelector<HTMLInputElement>(
        'input[aria-label="Existing local folder path"]',
      )!.value,
    ).toBe("D:\\Teams\\notes");
  });

  it("writes nothing when the Save as dialog is cancelled", async () => {
    const backend = createMockBackend({ clockRate: 0, pick: { save: null } });
    const saveNoteSpy = vi.spyOn(backend, "saveMeetingNoteAs");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MeetingDetailView meetingId="m5" onBack={vi.fn()} onOpenQueue={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      findButton("Download note (.md)").click();
    });
    await flush();

    expect(saveNoteSpy).not.toHaveBeenCalled();
    expect(host.textContent).not.toContain("Saved note to");
  });
});

describe("MeetingDetailView note download guard", () => {
  it("opens one Save as dialog on a double click", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveAsSpy = vi.spyOn(backend, "saveFileAs");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MeetingDetailView meetingId="m5" onBack={vi.fn()} onOpenQueue={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    const btn = findButton("Download note (.md)");
    await act(async () => {
      btn.click();
      btn.click();
    });
    await flush();
    expect(saveAsSpy).toHaveBeenCalledTimes(1);
  });
});

describe("MeetingDetailView and DraftEditor markdown export", () => {
  it("switches between Draft & Report, Transcript, and Speakers tabs and exports Markdown", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveAsSpy = vi.spyOn(backend, "saveFileAs");
    const saveNoteSpy = vi.spyOn(backend, "saveMeetingNoteAs");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MeetingDetailView meetingId="m5" onBack={vi.fn()} onOpenQueue={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.textContent).toContain("Thruster test 7 pressure flat");
    expect(host.textContent).toContain("Draft");
    // BUG-42: the three tabs stay, and no duplicate Transcript button exists outside the tablist.
    const tabLabels = Array.from(host.querySelectorAll('[role="tab"]')).map((t) =>
      t.textContent?.trim(),
    );
    expect(tabLabels).toEqual(["Draft & Report", "Transcript", "Speakers"]);
    const nonTabTranscriptButtons = Array.from(host.querySelectorAll("button")).filter(
      (b) => b.getAttribute("role") !== "tab" && b.textContent?.trim() === "Transcript",
    );
    expect(nonTabTranscriptButtons).toHaveLength(0);

    await act(async () => {
      findButton("Download note (.md)").click();
    });
    await flush();
    expect(saveAsSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        extension: "md",
        defaultName: expect.stringMatching(/^Summary-Nomad-rover-\d{4}-\d{2}-\d{2}\.md$/),
      }),
    );
    expect(saveNoteSpy).toHaveBeenCalledWith(
      "m5",
      expect.stringMatching(
        /^Documents\\BlahBlahBot\\notes\\Summary-Nomad-rover-\d{4}-\d{2}-\d{2}\.md$/,
      ),
    );
    expect(host.textContent).toContain("Saved note to");

    // Switch to Transcript tab.
    const tabs = host.querySelector('div[role="tablist"][aria-label="Meeting sections"]')!;
    await act(async () => {
      findButton("Transcript", tabs).click();
    });
    await flush();
    expect(host.querySelector('ol[aria-label="Transcript"]')).not.toBeNull();

    // Switch to Speakers tab.
    await act(async () => {
      findButton("Speakers", tabs).click();
    });
    await flush();
    expect(host.querySelector('ul[aria-label="Detected voices"]')).not.toBeNull();

    // Top-left BackButton is present and old far-right "Back to meetings" is removed.
    expect(host.querySelector(".page-head-start .back-btn")?.textContent).toBe("Back");
    expect(host.textContent).not.toContain("Back to meetings");
  });

  it("shows Action needed: confirm speakers warning on meeting list and meeting detail when speakersConfirmationNeeded is true", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const origList = backend.listMeetings.bind(backend);
    vi.spyOn(backend, "listMeetings").mockImplementation(async () => {
      const list = await origList();
      return list.map((m) => (m.id === "m5" ? { ...m, speakersConfirmationNeeded: true } : m));
    });
    const origGet = backend.getMeeting.bind(backend);
    vi.spyOn(backend, "getMeeting").mockImplementation(async (id) => {
      const d = await origGet(id);
      return id === "m5"
        ? { ...d, summary: { ...d.summary, speakersConfirmationNeeded: true } }
        : d;
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(host.textContent).toContain("Action needed: confirm speakers");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MeetingDetailView meetingId="m5" onBack={vi.fn()} onOpenQueue={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    const warnBtn = host.querySelector<HTMLButtonElement>(".badge-warn-btn");
    expect(warnBtn).not.toBeNull();
    expect(warnBtn!.textContent).toContain("Action needed: confirm speakers");
    expect(warnBtn!.title).toContain("Automatic publishing");
  });

  it("tags a meeting with undecided status changes until they are decided", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const tag = "Action needed: decide status changes";
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectDetailView cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(host.textContent).toContain(tag);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MeetingDetailView meetingId="m5" onBack={vi.fn()} onOpenQueue={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(host.querySelector(".badge-warn-btn")?.textContent).toContain(tag);

    const { draft } = await backend.getDraft("m5");
    for (const p of draft.statusProposals ?? []) {
      await act(async () => {
        await backend.setStatusDecision("m5", p.id, "rejected");
      });
    }
    await flush();
    expect(host.textContent).not.toContain(tag);
  });

  it("drops the status decision tag once the meeting is published", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const origList = backend.listMeetings.bind(backend);
    vi.spyOn(backend, "listMeetings").mockImplementation(async () =>
      (await origList()).map((m) => (m.id === "m5" ? { ...m, publishLocked: true } : m)),
    );
    const origGet = backend.getMeeting.bind(backend);
    vi.spyOn(backend, "getMeeting").mockImplementation(async (id) => {
      const d = await origGet(id);
      return { ...d, summary: { ...d.summary, publishLocked: true } };
    });
    expect((await backend.getMeeting("m5")).summary.undecidedStatusChanges).toBeGreaterThan(0);

    for (const view of [
      <ProjectDetailView key="list" cycleId="NOMAD" onBack={vi.fn()} onOpenMeeting={vi.fn()} />,
      <MeetingDetailView key="detail" meetingId="m5" onBack={vi.fn()} onOpenQueue={vi.fn()} />,
    ]) {
      await act(async () => {
        root.render(<BackendProvider value={backend}>{view}</BackendProvider>);
      });
      await flush();
      expect(host.textContent).toContain("ORBIT weekly sync");
      expect(host.textContent).not.toContain("Action needed: decide status changes");
    }
  });

  it("F-8 / BUG-14: reorders projects via handle Alt+Arrow keys and pointer drag-and-drop without arrow buttons", async () => {
    expect(reorderProjectIds(["A", "B", "C"], "C", "A")).toEqual(["C", "A", "B"]);
    expect(reorderProjectIds(["A", "B"], "A", "A")).toBeNull();
    expect(moveProjectId(["A", "B", "C"], "A", -1)).toBeNull();
    expect(moveProjectId(["A", "B", "C"], "C", 1)).toBeNull();
    expect(moveProjectId(["A", "B", "C"], "B", -1)).toEqual(["B", "A", "C"]);

    const backend = createMockBackend({ clockRate: 0 });
    const setOrderSpy = vi.spyOn(backend, "setProjectOrder");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const cardNames = () =>
      Array.from(host.querySelectorAll<HTMLElement>('ul[aria-label="Projects"] > li article')).map(
        (el) => el.getAttribute("aria-label"),
      );

    const initial = cardNames();
    expect(initial.length).toBeGreaterThanOrEqual(3);
    const firstName = initial[0]!.replace(/^Project /, "");
    const secondName = initial[1]!.replace(/^Project /, "");

    // Arrow buttons are removed; reordering uses the focusable drag handle.
    expect(host.querySelector('button[aria-label^="Move "]')).toBeNull();
    expect(host.querySelector(".project-card-reorder")).toBeNull();

    const firstHandle = host.querySelector<HTMLButtonElement>(
      `button.project-drag-handle[aria-label="Reorder ${firstName}"]`,
    )!;
    expect(firstHandle).not.toBeNull();
    // Handle must not sit inside the <h3> (heading accessible name stays the project name).
    expect(firstHandle.closest("h3")).toBeNull();
    expect(firstHandle.getAttribute("aria-keyshortcuts")).toContain("Alt+ArrowUp");
    expect(firstHandle.getAttribute("aria-keyshortcuts")).toContain("Alt+ArrowDown");

    const liveRegion = host.querySelector<HTMLElement>('[role="status"][aria-live="polite"]')!;
    expect(liveRegion).not.toBeNull();

    // Alt+ArrowUp on the first card is a no-op; Alt+ArrowDown swaps it with the second,
    // keeps focus on the moved handle, and announces the new position.
    firstHandle.focus();
    await act(async () => {
      firstHandle.dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowUp", altKey: true, bubbles: true }),
      );
    });
    await flush();
    expect(setOrderSpy).not.toHaveBeenCalled();

    await act(async () => {
      firstHandle.dispatchEvent(
        new KeyboardEvent("keydown", { key: "ArrowDown", altKey: true, bubbles: true }),
      );
    });
    await flush();

    expect(setOrderSpy).toHaveBeenCalledTimes(1);
    expect(cardNames().slice(0, 2)).toEqual([`Project ${secondName}`, `Project ${firstName}`]);
    expect(document.activeElement).toBe(
      host.querySelector<HTMLButtonElement>(
        `button.project-drag-handle[aria-label="Reorder ${firstName}"]`,
      ),
    );
    expect(liveRegion.textContent).toContain(`Moved ${firstName} to position 2`);

    // Helper to mock horizontal 3-card layout geometry for pointer hit-testing.
    const mockHorizontalRects = () => {
      const list = host.querySelector<HTMLUListElement>('ul[aria-label="Projects"]')!;
      const lis = Array.from(list.querySelectorAll<HTMLLIElement>(":scope > li"));
      vi.spyOn(list, "getBoundingClientRect").mockReturnValue({
        x: 0,
        y: 0,
        left: 0,
        top: 0,
        right: lis.length * 360,
        bottom: 200,
        width: lis.length * 360,
        height: 200,
        toJSON: () => ({}),
      });
      lis.forEach((li, idx) => {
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
      return lis;
    };

    const pointerEvt = (
      type: string,
      clientX: number,
      clientY: number,
      opts: { button?: number; pointerId?: number } = {},
    ) => {
      const Ctor = typeof PointerEvent !== "undefined" ? PointerEvent : MouseEvent;
      const evt = new Ctor(type, {
        bubbles: true,
        cancelable: true,
        button: opts.button ?? 0,
        clientX,
        clientY,
      });
      Object.defineProperty(evt, "pointerId", { value: opts.pointerId ?? 1 });
      return evt;
    };

    const assertNoDragClasses = () => {
      expect(document.body.classList.contains("projects-dragging-active")).toBe(false);
      expect(host.querySelector(".cards-dragging")).toBeNull();
      expect(host.querySelector(".project-card-dragging")).toBeNull();
      expect(host.querySelector(".project-card-dragover-before")).toBeNull();
      expect(host.querySelector(".project-card-dragover-after")).toBeNull();
    };

    // Right click (button 2) is ignored.
    let items = mockHorizontalRects();
    let thirdHandle = items[2].querySelector<HTMLButtonElement>("button.project-drag-handle")!;
    await act(async () => {
      thirdHandle.dispatchEvent(pointerEvt("pointerdown", 740, 20, { button: 2 }));
      window.dispatchEvent(pointerEvt("pointermove", 100, 100, { button: 2 }));
      window.dispatchEvent(pointerEvt("pointerup", 100, 100, { button: 2 }));
    });
    await flush();
    expect(setOrderSpy).toHaveBeenCalledTimes(1);
    assertNoDragClasses();

    // Plain click (movement < 5px) does not start drag or persist order.
    await act(async () => {
      thirdHandle.dispatchEvent(pointerEvt("pointerdown", 740, 20));
      window.dispatchEvent(pointerEvt("pointermove", 742, 21));
      window.dispatchEvent(pointerEvt("pointerup", 742, 21));
    });
    await flush();
    expect(setOrderSpy).toHaveBeenCalledTimes(1);
    assertNoDragClasses();

    // Drop on itself is a no-op.
    await act(async () => {
      thirdHandle.dispatchEvent(pointerEvt("pointerdown", 740, 20));
      window.dispatchEvent(pointerEvt("pointermove", 800, 100));
      window.dispatchEvent(pointerEvt("pointerup", 800, 100));
    });
    await flush();
    expect(setOrderSpy).toHaveBeenCalledTimes(1);
    assertNoDragClasses();

    // Cancel via pointercancel, Escape, and window blur all restore order and clear classes without persisting.
    for (const cancelKind of ["pointercancel", "Escape", "blur"] as const) {
      items = mockHorizontalRects();
      thirdHandle = items[2].querySelector<HTMLButtonElement>("button.project-drag-handle")!;
      await act(async () => {
        thirdHandle.dispatchEvent(pointerEvt("pointerdown", 740, 20));
        window.dispatchEvent(pointerEvt("pointermove", 100, 100));
      });
      expect(items[2].classList.contains("project-card-dragging")).toBe(true);
      expect(items[0].classList.contains("project-card-dragover-before")).toBe(true);
      expect(document.body.classList.contains("projects-dragging-active")).toBe(true);

      // Secondary pointerId during active drag is ignored.
      const firstCardHandle = items[0].querySelector<HTMLButtonElement>(
        "button.project-drag-handle",
      )!;
      await act(async () => {
        firstCardHandle.dispatchEvent(pointerEvt("pointerdown", 10, 10, { pointerId: 2 }));
        window.dispatchEvent(pointerEvt("pointermove", 450, 100, { pointerId: 2 }));
        window.dispatchEvent(pointerEvt("pointerup", 450, 100, { pointerId: 2 }));
      });
      expect(items[2].classList.contains("project-card-dragging")).toBe(true);

      await act(async () => {
        if (cancelKind === "pointercancel") {
          window.dispatchEvent(pointerEvt("pointercancel", 100, 100));
        } else if (cancelKind === "Escape") {
          window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
        } else {
          window.dispatchEvent(new Event("blur"));
        }
      });
      await flush();
      expect(setOrderSpy).toHaveBeenCalledTimes(1);
      assertNoDragClasses();
    }

    // Drop BEFORE: drag third card onto first card.
    items = mockHorizontalRects();
    const thirdLabel = items[2].querySelector("article")!.getAttribute("aria-label")!;
    thirdHandle = items[2].querySelector<HTMLButtonElement>("button.project-drag-handle")!;

    await act(async () => {
      thirdHandle.dispatchEvent(pointerEvt("pointerdown", 740, 20));
      window.dispatchEvent(pointerEvt("pointermove", 100, 100));
    });
    expect(items[2].classList.contains("project-card-dragging")).toBe(true);
    expect(items[0].classList.contains("project-card-dragover-before")).toBe(true);

    await act(async () => {
      window.dispatchEvent(pointerEvt("pointerup", 100, 100));
    });
    await flush();

    expect(setOrderSpy).toHaveBeenCalledTimes(2);
    expect(cardNames()[0]).toBe(thirdLabel);
    assertNoDragClasses();

    // Drop AFTER: drag first card onto third card.
    items = mockHorizontalRects();
    const movedFirstLabel = items[0].querySelector("article")!.getAttribute("aria-label")!;
    const movedFirstHandle = items[0].querySelector<HTMLButtonElement>(
      "button.project-drag-handle",
    )!;
    await act(async () => {
      movedFirstHandle.dispatchEvent(pointerEvt("pointerdown", 20, 20));
      window.dispatchEvent(pointerEvt("pointermove", 800, 100));
    });
    expect(items[2].classList.contains("project-card-dragover-after")).toBe(true);
    await act(async () => {
      window.dispatchEvent(pointerEvt("pointerup", 800, 100));
    });
    await flush();

    expect(setOrderSpy).toHaveBeenCalledTimes(3);
    expect(cardNames()[2]).toBe(movedFirstLabel);
    assertNoDragClasses();

    // Persisted order survives remounting ProjectsView.
    await act(async () => {
      root.unmount();
      root = createRoot(host);
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(cardNames()[2]).toBe(movedFirstLabel);
  });

  it("hides drag handles when only the default project plus one movable project exist", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      listCycles: async () => [
        {
          id: "inbox",
          name: "Default (no context)",
          participantsCount: 0,
          defaultMode: "fixed",
          valid: true,
          issues: [],
          repoId: "local",
          stateAsOf: null,
          offline: false,
        },
        {
          id: "SOLO",
          name: "Solo project",
          participantsCount: 1,
          defaultMode: "fixed",
          valid: true,
          issues: [],
          repoId: "local",
          stateAsOf: null,
          offline: false,
        },
      ],
      listMeetings: async () => [],
    };
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();
    expect(host.querySelector("button.project-drag-handle")).toBeNull();
    expect(host.querySelectorAll('li[data-movable="true"]').length).toBe(0);
    expect(host.querySelector(".projects-reorder-hint")).toBeNull();
  });

  it("N-2 & BUG-24: places the Alt+Arrows hint outside clipped cards and renders an unclipped drop-position indicator on drag", async () => {
    const base = createMockBackend({ clockRate: 0 });
    await act(async () => {
      root.render(
        <BackendProvider value={base}>
          <ProjectsView onOpenProject={vi.fn()} onOpenMeeting={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    // Hint sits outside any clipped .panel card and contains Alt+Arrows text.
    const hint = host.querySelector(".projects-reorder-hint");
    expect(hint).not.toBeNull();
    expect(hint!.closest(".panel")).toBeNull();
    expect(hint!.textContent).toContain("Alt+Arrows");
    expect(host.querySelector(".panel .project-drag-hint")).toBeNull();

    // Mock bounding rects and drag the last movable card over the first movable card.
    const items = Array.from(
      host.querySelectorAll<HTMLLIElement>('ul[aria-label="Projects"] > li'),
    );
    const movable = items.filter((li) => li.dataset.movable === "true");
    expect(movable.length).toBeGreaterThanOrEqual(2);
    movable.forEach((li, idx) => {
      vi.spyOn(li, "getBoundingClientRect").mockReturnValue({
        left: idx * 360,
        top: 0,
        right: idx * 360 + 340,
        bottom: 180,
        width: 340,
        height: 180,
        x: idx * 360,
        y: 0,
        toJSON: () => ({}),
      });
    });

    const sourceHandle = movable[1].querySelector<HTMLButtonElement>("button.project-drag-handle")!;
    await act(async () => {
      sourceHandle.dispatchEvent(
        new PointerEvent("pointerdown", {
          bubbles: true,
          button: 0,
          pointerId: 1,
          clientX: 380,
          clientY: 20,
        }),
      );
      window.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          pointerId: 1,
          clientX: 100,
          clientY: 20,
        }),
      );
    });
    await flush();

    // Drop indicator renders as a direct child of <li> (outside .panel's clip-path).
    const indicator = movable[0].querySelector(":scope > .project-drop-indicator");
    expect(indicator).not.toBeNull();
    expect(indicator!.getAttribute("data-drop-side")).toBe("before");

    // Cancel drag with Escape and verify indicator disappears.
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(host.querySelector(".project-drop-indicator")).toBeNull();
  });
});
