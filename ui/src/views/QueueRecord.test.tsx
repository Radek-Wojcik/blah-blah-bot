import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { RecorderPanel } from "../components/RecorderPanel";
import type { QueueState } from "../ipc/types";
import { Main } from "./Main";
import { MeetingDetailView } from "./MeetingDetail";
import { Modal } from "./Modal";
import { ProcessPrompt } from "./ProcessPrompt";
import {
  formatEta,
  nextLocalMidnightMs,
  parseLocalDateTimeMs,
  QueueView,
  roundUpToFiveMinutesMs,
  scheduleInOneHourMs,
  scheduleTonight22Ms,
  scheduleTomorrow08Ms,
  startOfLocalDayMs,
} from "./Queue";
import { RecordView } from "./RecordView";
import { Widget } from "./Widget";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;
let initialUrl = "/";

async function flush(ticks = 5) {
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
  initialUrl = `${window.location.pathname}${window.location.search}${window.location.hash}`;
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  window.history.replaceState({}, "", initialUrl);
});

function buttonIn(scope: ParentNode | null, text: string): HTMLButtonElement | undefined {
  return Array.from(scope?.querySelectorAll("button") ?? []).find((b) => b.textContent === text);
}

describe("RecordView", () => {
  it("renders full RecorderPanel, hotkey tips, HelpPopover, and handles post-stop ProcessPrompt", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const processSpy = vi.spyOn(backend, "processMeeting");
    const briefingSpy = vi.spyOn(backend, "openBriefing").mockResolvedValue();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecordView />
          <ProcessPrompt />
        </BackendProvider>,
      );
    });
    await flush(6);

    expect(document.body.querySelector(".recorder-panel-full")).not.toBeNull();
    expect(document.body.querySelector(".ticker")).toBeNull();
    expect(document.body.textContent).toContain("Ctrl+Alt+Shift+F9");
    expect(document.body.textContent).toContain("Ctrl+Alt+Shift+F10");

    // Open briefing is a proper styled button (not link-btn) and calls openBriefing for selected project.
    // "New project…" link is removed from Record view, and project picker shows project names only (no IDs).
    expect(document.body.textContent).not.toContain("New project");
    const projectSelect = document.body.querySelector<HTMLSelectElement>(
      'select[aria-label="Project"]',
    )!;
    const optionTexts = Array.from(projectSelect.options).map((o) => o.textContent ?? "");
    expect(optionTexts).toContain("Nomad rover");
    expect(optionTexts.some((t) => t.includes("NOMAD"))).toBe(false);

    const openBriefingBtn = Array.from(document.body.querySelectorAll("button")).find(
      (b) => b.textContent === "Open briefing",
    ) as HTMLButtonElement;
    expect(openBriefingBtn).not.toBeUndefined();
    expect(openBriefingBtn.classList.contains("btn")).toBe(true);
    expect(openBriefingBtn.classList.contains("link-btn")).toBe(false);
    await act(async () => {
      openBriefingBtn.click();
    });
    expect(briefingSpy).toHaveBeenCalledWith("NOMAD");

    // Separate briefing panel under the recording section shows topics and urgent tasks for the selected project.
    const briefingSection = document.body.querySelector('section[aria-label="Project briefing"]');
    expect(briefingSection).not.toBeNull();
    expect(briefingSection?.textContent).toContain("Briefing · Nomad rover");
    expect(briefingSection?.textContent).toContain("Decide the rover wheel size");
    expect(briefingSection?.textContent).toContain("Order the battery pack");

    // Open tip HelpPopover.
    const helpBtn = document.body.querySelector(
      'button.help-popover-btn[aria-label="Help: Main window recorder"]',
    ) as HTMLButtonElement;
    expect(helpBtn).not.toBeNull();
    await act(async () => {
      helpBtn.click();
    });
    expect(document.querySelector(".help-popover-card")?.textContent).toContain(
      "Main window recorder",
    );

    // Record and stop to trigger ProcessPrompt dialog, then dismiss with Later.
    const recordBtn = document.body.querySelector("button.btn-record") as HTMLButtonElement;
    await act(async () => {
      recordBtn.click();
    });
    await flush();
    expect((await backend.recordingState()).status).toBe("recording");

    const stopBtn = document.body.querySelector("button.btn-stop") as HTMLButtonElement;
    await act(async () => {
      stopBtn.click();
    });
    await flush();

    const dialog1 = document.body.querySelector('[role="dialog"]') as HTMLElement;
    expect(dialog1).not.toBeNull();
    expect(dialog1.textContent).toContain("Process now or later?");
    const laterBtn = Array.from(dialog1.querySelectorAll("button")).find(
      (b) => b.textContent === "Later",
    ) as HTMLButtonElement;
    expect(laterBtn).not.toBeUndefined();
    await act(async () => {
      laterBtn.click();
    });
    await flush();
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
    expect(processSpy).not.toHaveBeenCalled();

    // Record and stop again, then click Process now.
    await act(async () => {
      (document.body.querySelector("button.btn-record") as HTMLButtonElement).click();
    });
    await flush();
    await act(async () => {
      (document.body.querySelector("button.btn-stop") as HTMLButtonElement).click();
    });
    await flush();

    const dialog2 = document.body.querySelector('[role="dialog"]') as HTMLElement;
    expect(dialog2).not.toBeNull();
    const processNowBtn = Array.from(dialog2.querySelectorAll("button")).find(
      (b) => b.textContent === "Process now",
    ) as HTMLButtonElement;
    expect(processNowBtn).not.toBeUndefined();
    await act(async () => {
      processNowBtn.click();
    });
    await flush();
    expect(processSpy).toHaveBeenCalledTimes(1);
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
  });

  it("opens ProcessPrompt modal with backend selection when stopping in Main Record view", async () => {
    const backend = createMockBackend({ clockRate: 0 });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Main />
        </BackendProvider>,
      );
    });
    await flush(6);

    const recordNav = Array.from(document.body.querySelectorAll("nav button")).find(
      (b) => b.textContent === "Record",
    ) as HTMLButtonElement;
    await act(async () => {
      recordNav.click();
    });
    await flush(6);

    await act(async () => {
      (document.body.querySelector("button.btn-record") as HTMLButtonElement).click();
    });
    await flush();
    await act(async () => {
      (document.body.querySelector("button.btn-stop") as HTMLButtonElement).click();
    });
    await flush();

    expect(document.body.querySelector(".recorder-post-stop")).toBeNull();
    const dialogs = document.body.querySelectorAll('[role="dialog"]');
    expect(dialogs).toHaveLength(1);
    expect(dialogs[0].textContent).toContain("Process now or later?");
    expect(dialogs[0].textContent).toContain("Local model");
  });
});

describe("Widget", () => {
  it("renders compact WaveformEq driven by live levels and persists source selection", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await backend.saveLastSources(["mic:default", "app_name:discord"]);
    const saveSpy = vi.spyOn(backend, "saveLastSources");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Widget />
        </BackendProvider>,
      );
    });
    await flush(6);

    // No fake .ticker and no static CSS .eq-live class.
    expect(document.body.querySelector(".ticker")).toBeNull();
    expect(document.body.querySelector(".eq-live")).toBeNull();
    expect(document.body.querySelector(".recorder-panel-compact")).not.toBeNull();

    const eq = document.body.querySelector(".waveform-eq") as HTMLElement;
    expect(eq).not.toBeNull();
    expect(document.body.querySelectorAll(".waveform-eq-bar")).toHaveLength(12);
    expect(eq.dataset.active).toBe("false");

    // Restored selection matches mic + Discord.
    const checkboxes = Array.from(
      document.body.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
    );
    expect(checkboxes.filter((c) => c.checked)).toHaveLength(2);

    // Toggling Teams saves updated stable source keys.
    const teamsBox = checkboxes.find((c) => !c.checked && !c.closest(".recorder-skip-tasks"))!;
    await act(async () => {
      teamsBox.click();
    });
    await flush();
    expect(saveSpy).toHaveBeenCalled();
    expect((await backend.getSettings()).lastSourceKeys).toContain("app_name:microsoft teams");

    // Start recording and confirm WaveformEq transitions to active with non-zero levels.
    await act(async () => {
      (document.body.querySelector("button.btn-record") as HTMLButtonElement).click();
    });
    await flush(6);

    const liveEq = document.body.querySelector(".waveform-eq") as HTMLElement;
    expect(liveEq.dataset.active).toBe("true");
    expect(liveEq.classList.contains("waveform-eq-live")).toBe(true);
    expect(Number(liveEq.dataset.peak)).toBeGreaterThan(0);
    const firstBar = liveEq.querySelector(".waveform-eq-bar") as HTMLElement;
    expect(firstBar.style.transform).toMatch(/^scaleY\(/);
    expect(firstBar.style.height).toBe("");

    await act(async () => {
      (document.body.querySelector("button.btn-stop") as HTMLButtonElement).click();
    });
    await flush();

    // Widget opens ProcessPrompt modal on stop without an inline post-stop banner.
    expect(document.body.querySelector(".recorder-post-stop")).toBeNull();
    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.textContent).toContain("Process now or later?");
  });

  it("ticks captured browser_tab sources by default in mock backend", async () => {
    const backend = createMockBackend({ clockRate: 0, browserTabs: "ok" });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Widget />
        </BackendProvider>,
      );
    });
    await flush(6);

    const checkboxes = Array.from(
      host.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
    );
    // mic:default + 3 captured browser tabs should be ticked by default.
    expect(checkboxes.filter((c) => c.checked)).toHaveLength(4);
  });
});

describe("Automatic post-stop processing", () => {
  it("auto-enqueues on stop when processAfterRecording is 'now' without opening the ask modal", async () => {
    const backend = createMockBackend({ clockRate: 0, jobStepMs: 5000 });
    const proc = await backend.getProcessingSettings();
    await backend.saveProcessingSettings({ ...proc, processAfterRecording: "now" });
    const beforeJobs = (await backend.queueState()).jobs.map((j) => j.meetingId);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecordView />
          <ProcessPrompt />
        </BackendProvider>,
      );
    });
    await flush(6);

    await act(async () => {
      (host.querySelector("button.btn-record") as HTMLButtonElement).click();
    });
    await flush(4);

    await act(async () => {
      (host.querySelector("button.btn-stop") as HTMLButtonElement).click();
    });
    await flush(6);

    const afterJobs = (await backend.queueState()).jobs;
    const added = afterJobs.filter((j) => !beforeJobs.includes(j.meetingId));
    expect(added).toHaveLength(1);
    expect(added[0].state).toBe("queued");
    expect(host.querySelector('[role="dialog"]')).toBeNull();
  });

  it("shows a visible alert and Open setup button when automatic processing fails after stop", async () => {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    const proc = await backend.getProcessingSettings();
    await backend.saveProcessingSettings({ ...proc, processAfterRecording: "now" });
    const beforeJobs = (await backend.queueState()).jobs.map((j) => j.meetingId);
    const onOpenSetup = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecordView />
          <ProcessPrompt onOpenSetup={onOpenSetup} />
        </BackendProvider>,
      );
    });
    await flush(6);

    await act(async () => {
      (document.body.querySelector("button.btn-record") as HTMLButtonElement).click();
    });
    await flush(4);

    await act(async () => {
      (document.body.querySelector("button.btn-stop") as HTMLButtonElement).click();
    });
    await flush(6);

    // Persisted failed job exists in the queue and does NOT dismiss ProcessPrompt.
    const added = (await backend.queueState()).jobs.filter(
      (j) => !beforeJobs.includes(j.meetingId),
    );
    expect(added).toHaveLength(1);
    expect(added[0].state).toBe("failed");

    const dialog = document.body.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.textContent).toContain("Automatic processing could not start");
    const alert = dialog?.querySelector('[role="alert"]');
    expect(alert?.textContent?.trim().length).toBeGreaterThan(0);

    const openSetupBtn = Array.from(dialog?.querySelectorAll("button") ?? []).find((b) =>
      b.textContent?.includes("Open setup"),
    ) as HTMLButtonElement | undefined;
    expect(openSetupBtn).toBeDefined();
    await act(async () => {
      openSetupBtn!.click();
    });
    expect(onOpenSetup).toHaveBeenCalledTimes(1);
  });

  it("surfaces persisted automatic processing failure in QueueView even when no window was open on stop", async () => {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    const proc = await backend.getProcessingSettings();
    await backend.saveProcessingSettings({ ...proc, processAfterRecording: "now" });
    const beforeJobs = (await backend.queueState()).jobs.map((j) => j.meetingId);

    // Record and stop with no UI mounted (simulating global hotkey while main window is hidden).
    await backend.startRecording({
      sourceIds: ["mic:default"],
      report: { cycleId: "NOMAD", mode: "fixed" },
    });
    await backend.stopRecording();

    const added = (await backend.queueState()).jobs.filter(
      (j) => !beforeJobs.includes(j.meetingId),
    );
    expect(added).toHaveLength(1);
    expect(added[0].state).toBe("failed");

    // Later the user opens QueueView: the failed job and error message are visible.
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    expect(host.textContent).toContain("Untitled meeting");
    expect(host.textContent).toContain("Failed");
    expect(added[0].stages[0].error).toBeTruthy();
    expect(host.textContent).toContain(added[0].stages[0].error!);
  });
});

describe("QueueView", () => {
  it("formats ETA values cleanly", () => {
    expect(formatEta(null)).toBeNull();
    expect(formatEta(undefined)).toBeNull();
    expect(formatEta(-5)).toBeNull();
    expect(formatEta(0)).toBe("< 1s left");
    expect(formatEta(45)).toBe("~45s left");
    expect(formatEta(260)).toBe("~4m 20s left");
    expect(formatEta(120)).toBe("~2m left");
    expect(formatEta(3900)).toBe("~1h 5m left");
  });

  it("renders ETA, percentage, Force process, Schedule controls, and temporary GPU overrides", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const baseQueue = await backend.queueState();
    const customQueue: QueueState = {
      gpuOverride: null,
      jobs: baseQueue.jobs.map((j) => {
        if (j.meetingId === "m4") return { ...j, progress: 0.42, etaSeconds: 260 };
        return j;
      }),
    };
    vi.spyOn(backend, "queueState").mockResolvedValue(customQueue);
    const setOverrideSpy = vi.spyOn(backend, "setQueueGpuOverride");
    const forceSpy = vi.spyOn(backend, "forceProcess");
    const scheduleSpy = vi.spyOn(backend, "scheduleJob");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    expect(host.querySelector(".queue-layout-grid")).not.toBeNull();

    // Verify granular progress % and ETA display on running job.
    const runningCard = host.querySelector('article[aria-label="Thruster review"]') as HTMLElement;
    expect(runningCard.textContent).toContain("42%");
    expect(runningCard.textContent).toContain("~4m 20s left");

    // Verify GPU overrides side panel note and controls.
    const sidePanel = host.querySelector(
      'aside[aria-label="Queue GPU overrides (temporary)"]',
    ) as HTMLElement;
    expect(sidePanel).not.toBeNull();
    expect(sidePanel.textContent).toContain(
      "Applies only to jobs currently in the queue. Automatically reverts to global settings once the queue finishes.",
    );

    const maxUtilLabel = Array.from(sidePanel.querySelectorAll("label")).find((l) =>
      l.textContent?.includes("Max GPU utilization"),
    )!;
    const maxUtilInput = (
      maxUtilLabel.htmlFor
        ? sidePanel.querySelector(`#${CSS.escape(maxUtilLabel.htmlFor)}`)
        : maxUtilLabel.querySelector("input")
    ) as HTMLInputElement;
    const idleLabel = Array.from(sidePanel.querySelectorAll("label")).find((l) =>
      l.textContent?.includes("Wait for idle"),
    )!;
    const idleInput = (
      idleLabel.htmlFor
        ? sidePanel.querySelector(`#${CSS.escape(idleLabel.htmlFor)}`)
        : idleLabel.querySelector("input")
    ) as HTMLInputElement;

    expect(maxUtilInput.min).toBe("1");
    expect(maxUtilInput.max).toBe("100");
    await setInputValue(maxUtilInput, "0");
    const overrideForm = sidePanel.querySelector("form") as HTMLFormElement;
    await act(async () => {
      overrideForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();
    expect(sidePanel.textContent).toContain("Max GPU utilization must be between 1% and 100%.");
    expect(setOverrideSpy).not.toHaveBeenCalled();

    await setInputValue(maxUtilInput, "85");
    await setInputValue(idleInput, "10");

    await act(async () => {
      overrideForm.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();

    expect(setOverrideSpy).toHaveBeenCalledWith({
      gpuMaxUtilPercent: 85,
      gpuIdleSeconds: 10,
    });

    const resetBtn = Array.from(sidePanel.querySelectorAll("button")).find(
      (b) => b.textContent === "Reset",
    ) as HTMLButtonElement;
    await act(async () => {
      resetBtn.click();
    });
    await flush();
    expect(setOverrideSpy).toHaveBeenLastCalledWith(null);

    // Verify prefilled schedule date/time fields + wake lock note + scheduleJob call on waiting job.
    const waitingCard = host.querySelector('article[aria-label="Budget check-in"]') as HTMLElement;
    expect(waitingCard.textContent).toContain("PC stays awake (monitors may turn off)");

    const picker = waitingCard.querySelector(
      '[role="group"][aria-label="Schedule date and time for Budget check-in"]',
    ) as HTMLElement;
    expect(picker).not.toBeNull();
    const dateInput = picker.querySelector('input[aria-label="Schedule date"]') as HTMLInputElement;
    const timeInput = picker.querySelector(
      'input[aria-label="Schedule time (24h)"]',
    ) as HTMLInputElement;
    expect(dateInput).not.toBeNull();
    expect(timeInput).not.toBeNull();
    expect(dateInput.value).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    expect(timeInput.value).toMatch(/^\d{2}:\d{2}$/);

    const futureDate = new Date(Date.now() + 3 * 24 * 60 * 60 * 1000);
    const pad2 = (n: number) => String(n).padStart(2, "0");
    const targetDate = `${futureDate.getFullYear()}-${pad2(futureDate.getMonth() + 1)}-${pad2(futureDate.getDate())}`;
    const targetTime = "22:30";
    const expectedMs = parseLocalDateTimeMs(targetDate, targetTime)!;
    await setInputValue(dateInput, targetDate);
    await setInputValue(timeInput, targetTime);

    const scheduleBtn = Array.from(waitingCard.querySelectorAll("button")).find(
      (b) => b.textContent === "Schedule",
    ) as HTMLButtonElement;
    await act(async () => {
      scheduleBtn.click();
    });
    await flush();

    expect(scheduleSpy).toHaveBeenCalledWith("m3", expectedMs);

    // Clear schedule should now be visible and call scheduleJob("m3", null).
    const clearScheduleBtn = Array.from(waitingCard.querySelectorAll("button")).find(
      (b) => b.textContent === "Clear schedule",
    ) as HTMLButtonElement;
    expect(clearScheduleBtn).not.toBeUndefined();
    await act(async () => {
      clearScheduleBtn.click();
    });
    await flush();

    expect(scheduleSpy).toHaveBeenLastCalledWith("m3", null);

    // Verify Force process button + HelpPopover.
    const forceHelpBtn = waitingCard.querySelector(
      'button.help-popover-btn[aria-label="Help: Force process"]',
    ) as HTMLButtonElement;
    expect(forceHelpBtn).not.toBeNull();
    await act(async () => {
      forceHelpBtn.click();
    });
    expect(document.querySelector(".help-popover-card")?.textContent).toContain(
      "GPU utilization limit",
    );

    const forceBtn = Array.from(waitingCard.querySelectorAll("button")).find(
      (b) => b.textContent === "Force process",
    ) as HTMLButtonElement;
    await act(async () => {
      forceBtn.click();
    });
    await flush();

    expect(forceSpy).toHaveBeenCalledWith("m3");
  });

  it("hides finished jobs immediately by default and reveals them with Show finished", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const baseQueue = await backend.queueState();
    const midnight = startOfLocalDayMs();
    const doneTemplate = baseQueue.jobs.find((j) => j.state === "done")!;
    const runningJob = baseQueue.jobs.find((j) => j.state === "running")!;

    const customQueue: QueueState = {
      gpuOverride: null,
      jobs: [
        runningJob,
        {
          ...doneTemplate,
          meetingId: "done-today",
          title: "Finished today meeting",
          finishedUnixMs: midnight + 60_000,
        },
        {
          ...doneTemplate,
          meetingId: "done-yesterday",
          title: "Finished yesterday meeting",
          finishedUnixMs: midnight - 60_000,
        },
      ],
    };
    vi.spyOn(backend, "queueState").mockResolvedValue(customQueue);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    expect(host.querySelector('article[aria-label="Thruster review"]')).not.toBeNull();
    expect(host.querySelector('article[aria-label="Finished today meeting"]')).toBeNull();
    expect(host.querySelector('article[aria-label="Finished yesterday meeting"]')).toBeNull();

    const toggle = host.querySelector(
      '.queue-show-finished input[type="checkbox"]',
    ) as HTMLInputElement;
    expect(toggle).not.toBeNull();
    expect(toggle.checked).toBe(false);

    await act(async () => {
      toggle.click();
    });
    await flush();

    expect(toggle.checked).toBe(true);
    expect(host.querySelector('article[aria-label="Finished today meeting"]')).not.toBeNull();
    expect(host.querySelector('article[aria-label="Finished yesterday meeting"]')).not.toBeNull();
  });

  it("says why nothing is shown when every finished job is from an earlier day", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const doneTemplate = (await backend.queueState()).jobs.find((j) => j.state === "done")!;
    vi.spyOn(backend, "queueState").mockResolvedValue({
      gpuOverride: null,
      jobs: [
        {
          ...doneTemplate,
          meetingId: "old",
          title: "Old meeting",
          finishedUnixMs: startOfLocalDayMs() - 60_000,
        },
      ],
    });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);
    expect(host.querySelector(".empty")?.textContent).toContain('Turn on "Show finished"');
    expect(host.querySelector('article[aria-label="Old meeting"]')).toBeNull();
  });

  it("rejects an empty idle-seconds field instead of sending 0", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const setOverrideSpy = vi.spyOn(backend, "setQueueGpuOverride");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);
    const idleInput = host.querySelectorAll<HTMLInputElement>('input[type="number"]')[1];
    await setInputValue(idleInput, "");
    const apply = Array.from(host.querySelectorAll("button")).find(
      (b) => b.textContent === "Apply override",
    )!;
    await act(async () => {
      apply.click();
    });
    await flush();
    expect(setOverrideSpy).not.toHaveBeenCalled();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain(
      "Wait for idle seconds must be between 0 and 3600.",
    );
  });

  it("computes the next local midnight", () => {
    const noon = new Date(2026, 10, 27, 12, 0, 0).getTime();
    expect(nextLocalMidnightMs(noon)).toBe(new Date(2026, 10, 28, 0, 0, 0).getTime());
  });

  it("keeps GPU override sliders and number inputs synchronized", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const setOverrideSpy = vi.spyOn(backend, "setQueueGpuOverride");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    const sidePanel = host.querySelector(
      'aside[aria-label="Queue GPU overrides (temporary)"]',
    ) as HTMLElement;
    const utilSlider = sidePanel.querySelector(
      'input[type="range"][aria-label="Max GPU utilization (%) slider"]',
    ) as HTMLInputElement;
    const idleSlider = sidePanel.querySelector(
      'input[type="range"][aria-label="Wait for idle (seconds) slider"]',
    ) as HTMLInputElement;
    const numberInputs = Array.from(
      sidePanel.querySelectorAll<HTMLInputElement>('input[type="number"]'),
    );
    expect(utilSlider).not.toBeNull();
    expect(idleSlider).not.toBeNull();
    expect(idleSlider.min).toBe("0");
    expect(idleSlider.max).toBe("60");
    expect(idleSlider.step).toBe("1");
    expect(numberInputs).toHaveLength(2);

    await setInputValue(utilSlider, "75");
    expect(numberInputs[0].value).toBe("75");

    await setInputValue(idleSlider, "10");
    expect(numberInputs[1].value).toBe("10");
    expect(idleSlider.value).toBe("10");
    expect(sidePanel.textContent).toContain("10 s");

    await setInputValue(numberInputs[1], "120");
    expect(idleSlider.value).toBe("60");
    expect(idleSlider.getAttribute("aria-valuetext")).toBe("120 s");

    const form = sidePanel.querySelector("form") as HTMLFormElement;
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flush();

    expect(setOverrideSpy).toHaveBeenCalledWith({
      gpuMaxUtilPercent: 75,
      gpuIdleSeconds: 120,
    });
  });

  it("renders Modal with scrollable content container and pinned footer", async () => {
    const onClose = vi.fn();
    await act(async () => {
      root.render(
        <Modal
          title="Force process"
          onClose={onClose}
          footer={
            <div className="actions">
              <button type="button" className="btn">
                Confirm
              </button>
            </div>
          }
        >
          <p className="modal-text">Dialog body</p>
        </Modal>,
      );
    });

    expect(document.body.querySelector(".modal-panel-body")).not.toBeNull();
    expect(document.body.querySelector(".modal-content")?.textContent).toContain("Dialog body");
    expect(document.body.querySelector(".modal-footer")?.textContent).toContain("Confirm");
  });

  it("displays Waiting reason on head job and Queued, position 2 on following job", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "queueState").mockResolvedValue({
      jobs: [
        {
          meetingId: "m-head",
          title: "Head meeting",
          state: "waiting",
          progress: 0.1,
          waitingReason: "Waiting for the GPU to stay idle (4 of 5 s)",
          queuePosition: 1,
          scheduledUnixMs: null,
          etaSeconds: null,
          finishedUnixMs: null,
          stages: [],
        },
        {
          meetingId: "m-next",
          title: "Second meeting",
          state: "queued",
          progress: 0,
          waitingReason: null,
          queuePosition: 2,
          scheduledUnixMs: null,
          etaSeconds: null,
          finishedUnixMs: null,
          stages: [],
        },
      ],
      gpuOverride: null,
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush();

    expect(host.textContent).toContain("Waiting: Waiting for the GPU to stay idle (4 of 5 s)");
    expect(host.textContent).toContain("Queued, position 2");
    const headCard = host.querySelector('article[aria-label="Head meeting"]')!;
    const nextCard = host.querySelector('article[aria-label="Second meeting"]')!;
    expect(headCard.querySelector(".badge-queue-pos")?.textContent).toBe("#1");
    expect(nextCard.querySelector(".badge-queue-pos")?.textContent).toBe("#2");
  });

  it("shows remove button only on done and failed jobs and calls dismissJob", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const dismissSpy = vi.spyOn(backend, "dismissJob");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    // Turn on "Show finished" so the done card is visible alongside running, waiting, and failed.
    const showFinished = host.querySelector(
      '.queue-show-finished input[type="checkbox"]',
    ) as HTMLInputElement;
    await act(async () => {
      showFinished.click();
    });
    await flush(4);

    const runningCard = host.querySelector('article[aria-label="Thruster review"]')!;
    const waitingCard = host.querySelector('article[aria-label="Budget check-in"]')!;
    const failedCard = host.querySelector('article[aria-label="Ground station planning"]')!;
    const doneCard = host.querySelector('article[aria-label="ORBIT weekly sync"]')!;

    expect(runningCard.querySelector('button[aria-label="Remove from list"]')).toBeNull();
    expect(waitingCard.querySelector('button[aria-label="Remove from list"]')).toBeNull();

    const failedBtn = failedCard.querySelector(
      'button[aria-label="Remove from list"]',
    ) as HTMLButtonElement;
    const doneBtn = doneCard.querySelector(
      'button[aria-label="Remove from list"]',
    ) as HTMLButtonElement;
    expect(failedBtn).not.toBeNull();
    expect(failedBtn.getAttribute("title")).toBe("Remove from list");
    expect(doneBtn).not.toBeNull();
    expect(doneBtn.getAttribute("title")).toBe("Remove from list");

    await act(async () => {
      doneBtn.click();
    });
    await flush(4);

    expect(dismissSpy).toHaveBeenCalledWith("m5");
    expect(host.querySelector('article[aria-label="ORBIT weekly sync"]')).toBeNull();

    await act(async () => {
      failedBtn.click();
    });
    await flush(4);

    expect(dismissSpy).toHaveBeenCalledWith("m2");
    expect(host.querySelector('article[aria-label="Ground station planning"]')).toBeNull();

    // Underlying meetings remain untouched in the backend.
    const meetings = await backend.listMeetings();
    expect(meetings.some((m) => m.id === "m5")).toBe(true);
    expect(meetings.some((m) => m.id === "m2")).toBe(true);
  });

  it("shows Clear all to the left of Show finished only when enabled and dismisses finished/failed after confirmation", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const dismissSpy = vi.spyOn(backend, "dismissJob");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    // Hidden when "Show finished" is off.
    expect(document.body.querySelector(".queue-clear-all")).toBeNull();

    const toggle = document.body.querySelector(
      '.queue-show-finished input[type="checkbox"]',
    ) as HTMLInputElement;
    await act(async () => {
      toggle.click();
    });
    await flush();

    // Appears to the left of "Show finished" when enabled.
    const controls = document.body.querySelector(".page-head-controls") as HTMLElement;
    const clearBtn = controls.querySelector(".queue-clear-all") as HTMLButtonElement;
    const showFinishedLabel = controls.querySelector(".queue-show-finished") as HTMLElement;
    expect(clearBtn).not.toBeNull();
    expect(clearBtn.textContent).toBe("Clear all");
    expect(
      Boolean(
        clearBtn.compareDocumentPosition(showFinishedLabel) & Node.DOCUMENT_POSITION_FOLLOWING,
      ),
    ).toBe(true);

    // Clicking opens confirmation modal; Cancel keeps entries.
    await act(async () => {
      clearBtn.click();
    });
    await flush();
    const dialog1 = document.body.querySelector('[role="dialog"]') as HTMLElement;
    expect(dialog1).not.toBeNull();
    expect(dialog1.textContent).toContain("Clear finished jobs");
    const cancelBtn = Array.from(dialog1.querySelectorAll("button")).find(
      (b) => b.textContent === "Cancel",
    ) as HTMLButtonElement;
    await act(async () => {
      cancelBtn.click();
    });
    await flush();
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
    expect(dismissSpy).not.toHaveBeenCalled();

    // Confirming dismisses all visible finished and failed jobs, keeping active ones and meetings.
    await act(async () => {
      clearBtn.click();
    });
    await flush();
    const dialog2 = document.body.querySelector('[role="dialog"]') as HTMLElement;
    const confirmBtn = Array.from(dialog2.querySelectorAll("button")).find(
      (b) => b.textContent === "Clear all",
    ) as HTMLButtonElement;
    await act(async () => {
      confirmBtn.click();
    });
    await flush(6);

    expect(dismissSpy).toHaveBeenCalledWith("m5");
    expect(dismissSpy).toHaveBeenCalledWith("m2");
    expect(dismissSpy).not.toHaveBeenCalledWith("m4");
    expect(dismissSpy).not.toHaveBeenCalledWith("m3");
    expect(document.body.querySelector('article[aria-label="ORBIT weekly sync"]')).toBeNull();
    expect(document.body.querySelector('article[aria-label="Ground station planning"]')).toBeNull();
    expect(document.body.querySelector('article[aria-label="Thruster review"]')).not.toBeNull();
    expect(document.body.querySelector('article[aria-label="Budget check-in"]')).not.toBeNull();

    // Turning off "Show finished" hides "Clear all" again.
    await act(async () => {
      toggle.click();
    });
    await flush();
    expect(document.body.querySelector(".queue-clear-all")).toBeNull();
  });

  it("excludes finished entries older than 7 days even when Show finished is on (fake clock)", async () => {
    vi.useFakeTimers();
    try {
      const fakeNow = new Date(2026, 11, 10, 12, 0, 0).getTime();
      vi.setSystemTime(fakeNow);
      const dayMs = 24 * 60 * 60 * 1000;

      const backend = createMockBackend({ clockRate: 0 });
      const doneTemplate = (await backend.queueState()).jobs.find((j) => j.state === "done")!;
      vi.spyOn(backend, "queueState").mockResolvedValue({
        gpuOverride: null,
        jobs: [
          {
            ...doneTemplate,
            meetingId: "done-2d",
            title: "Two days old",
            finishedUnixMs: fakeNow - 2 * dayMs,
          },
          {
            ...doneTemplate,
            meetingId: "done-8d",
            title: "Eight days old",
            finishedUnixMs: fakeNow - 8 * dayMs,
          },
        ],
      });

      await act(async () => {
        root.render(
          <BackendProvider value={backend}>
            <QueueView />
          </BackendProvider>,
        );
      });
      await flush(6);

      expect(host.querySelector('article[aria-label="Two days old"]')).toBeNull();
      expect(host.querySelector('article[aria-label="Eight days old"]')).toBeNull();

      const toggle = host.querySelector(
        '.queue-show-finished input[type="checkbox"]',
      ) as HTMLInputElement;
      await act(async () => {
        toggle.click();
      });
      await flush();

      expect(host.querySelector('article[aria-label="Two days old"]')).not.toBeNull();
      expect(host.querySelector('article[aria-label="Eight days old"]')).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("prefills schedule start rounded up to 5 min, applies quick buttons, and rejects past times", async () => {
    vi.useFakeTimers();
    try {
      const fakeNow = new Date(2026, 11, 2, 14, 12, 15).getTime();
      vi.setSystemTime(fakeNow);

      expect(roundUpToFiveMinutesMs(fakeNow)).toBe(new Date(2026, 11, 2, 14, 15, 0).getTime());
      expect(roundUpToFiveMinutesMs(new Date(2026, 11, 2, 14, 15, 0).getTime())).toBe(
        new Date(2026, 11, 2, 14, 20, 0).getTime(),
      );
      expect(scheduleInOneHourMs(fakeNow)).toBe(new Date(2026, 11, 2, 15, 12, 0).getTime());
      expect(scheduleTonight22Ms(fakeNow)).toBe(new Date(2026, 11, 2, 22, 0, 0).getTime());
      expect(scheduleTonight22Ms(new Date(2026, 11, 2, 22, 30, 0).getTime())).toBe(
        new Date(2026, 11, 3, 22, 0, 0).getTime(),
      );
      expect(scheduleTomorrow08Ms(fakeNow)).toBe(new Date(2026, 11, 3, 8, 0, 0).getTime());

      const backend = createMockBackend({ clockRate: 0 });
      const scheduleSpy = vi.spyOn(backend, "scheduleJob");

      await act(async () => {
        root.render(
          <BackendProvider value={backend}>
            <QueueView />
          </BackendProvider>,
        );
      });
      await flush(6);

      const waitingCard = host.querySelector(
        'article[aria-label="Budget check-in"]',
      ) as HTMLElement;
      const dateInput = waitingCard.querySelector(
        'input[aria-label="Schedule date"]',
      ) as HTMLInputElement;
      const timeInput = waitingCard.querySelector(
        'input[aria-label="Schedule time (24h)"]',
      ) as HTMLInputElement;

      // Prefilled with current time rounded up to 5 minutes.
      expect(dateInput.value).toBe("2026-12-02");
      expect(timeInput.value).toBe("14:15");

      // Quick buttons update date & time fields.
      const quickBtn = (label: string) =>
        Array.from(waitingCard.querySelectorAll("button")).find(
          (b) => b.textContent === label,
        ) as HTMLButtonElement;

      await act(async () => {
        quickBtn("In 1 hour").click();
      });
      expect(dateInput.value).toBe("2026-12-02");
      expect(timeInput.value).toBe("15:12");

      await act(async () => {
        quickBtn("Tonight 22:00").click();
      });
      expect(dateInput.value).toBe("2026-12-02");
      expect(timeInput.value).toBe("22:00");

      await act(async () => {
        quickBtn("Tomorrow 08:00").click();
      });
      expect(dateInput.value).toBe("2026-12-03");
      expect(timeInput.value).toBe("08:00");

      // Past time is rejected with an alert message.
      await setInputValue(dateInput, "2026-12-02");
      await setInputValue(timeInput, "13:00");
      const scheduleBtn = Array.from(waitingCard.querySelectorAll("button")).find(
        (b) => b.textContent === "Schedule",
      ) as HTMLButtonElement;
      await act(async () => {
        scheduleBtn.click();
      });
      await flush();

      expect(scheduleSpy).not.toHaveBeenCalled();
      expect(waitingCard.querySelector('[role="alert"]')?.textContent).toContain(
        "Scheduled time must be in the future.",
      );
    } finally {
      vi.useRealTimers();
    }
  });

  it("omits position badge on running job and updates waiting badges live when head finishes", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    let queueListener: ((s: QueueState) => void) | null = null;
    vi.spyOn(backend, "onQueueChanged").mockImplementation((cb) => {
      queueListener = cb;
      return Promise.resolve(() => {
        queueListener = null;
      });
    });
    const initial: QueueState = {
      gpuOverride: null,
      jobs: [
        {
          meetingId: "m1",
          title: "Running job",
          state: "running",
          progress: 0.5,
          waitingReason: null,
          queuePosition: 1,
          scheduledUnixMs: null,
          etaSeconds: 20,
          finishedUnixMs: null,
          stages: [],
        },
        {
          meetingId: "m2",
          title: "Queued one",
          state: "queued",
          progress: 0,
          waitingReason: null,
          queuePosition: 2,
          scheduledUnixMs: null,
          etaSeconds: null,
          finishedUnixMs: null,
          stages: [],
        },
        {
          meetingId: "m3",
          title: "Queued two",
          state: "queued",
          progress: 0,
          waitingReason: null,
          queuePosition: 3,
          scheduledUnixMs: null,
          etaSeconds: null,
          finishedUnixMs: null,
          stages: [],
        },
      ],
    };
    vi.spyOn(backend, "queueState").mockResolvedValue(initial);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(4);

    expect(host.querySelector('article[aria-label="Running job"] .badge-queue-pos')).toBeNull();
    expect(
      host.querySelector('article[aria-label="Queued one"] .badge-queue-pos')?.textContent,
    ).toBe("#2");
    expect(
      host.querySelector('article[aria-label="Queued two"] .badge-queue-pos')?.textContent,
    ).toBe("#3");

    // Head finishes: Queued one becomes running (unnumbered), Queued two moves to #2.
    await act(async () => {
      queueListener?.({
        gpuOverride: null,
        jobs: [
          {
            ...initial.jobs[0],
            state: "done",
            progress: 1,
            queuePosition: null,
            finishedUnixMs: Date.now(),
          },
          { ...initial.jobs[1], state: "running", progress: 0.1, queuePosition: 1 },
          { ...initial.jobs[2], state: "queued", progress: 0, queuePosition: 2 },
        ],
      });
    });
    await flush();

    expect(host.querySelector('article[aria-label="Queued one"] .badge-queue-pos')).toBeNull();
    expect(
      host.querySelector('article[aria-label="Queued two"] .badge-queue-pos')?.textContent,
    ).toBe("#2");
  });

  it("shows silence warning with one-click switch to System audio during recording", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "recordingState").mockResolvedValue({
      status: "recording",
      meetingId: "m-live",
      elapsedMs: 42_000,
      screenshotCount: 0,
      sources: [
        {
          id: "mic:default",
          label: "Microphone (USB headset)",
          kind: "microphone",
          status: "recording",
          offsetMs: 0,
          level: 0.42,
        },
        {
          id: "app:discord",
          label: "Discord",
          kind: "application",
          status: "recording",
          offsetMs: 0,
          level: 0,
          silentWarning: true,
        },
      ],
    });
    const addSpy = vi.spyOn(backend, "addSource").mockResolvedValue(undefined);
    const removeSpy = vi.spyOn(backend, "removeSource").mockResolvedValue(undefined);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });
    await flush(4);

    const alert = host.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain("Discord: no audio captured, try System audio");
    const switchBtn = [...host.querySelectorAll("button")].find(
      (b) => b.textContent?.trim() === "Switch to System audio",
    );
    expect(switchBtn).toBeDefined();

    await act(async () => {
      switchBtn!.click();
    });
    await flush(4);

    expect(addSpy).toHaveBeenCalledWith("system:default");
    expect(removeSpy).toHaveBeenCalledWith("app:discord");
  });

  it("surfaces post-recording audioWarning on MeetingDetailView", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const base = await backend.getMeeting("m5");
    vi.spyOn(backend, "getMeeting").mockResolvedValue({
      ...base,
      summary: {
        ...base.summary,
        audioWarning:
          "Application audio captured almost no speech (< 5% of recording). Try System audio next time.",
      },
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MeetingDetailView meetingId="m5" onBack={() => {}} onOpenQueue={() => {}} />
        </BackendProvider>,
      );
    });
    await flush(4);

    const status = host.querySelector('[role="status"]');
    expect(status?.textContent).toContain("Application audio captured almost no speech");
  });

  it("shows an accessible processing indicator next to Queue in Main navigation while running", async () => {
    const queueListeners = new Set<(q: QueueState) => void>();
    const emitQueue = (q: QueueState) => {
      for (const cb of queueListeners) cb(q);
    };
    const base = createMockBackend({ clockRate: 0 });
    const idleQueue: QueueState = { jobs: [], gpuOverride: null };
    const backend = {
      ...base,
      queueState: async () => idleQueue,
      onQueueChanged: async (cb: (q: QueueState) => void) => {
        queueListeners.add(cb);
        return () => {
          queueListeners.delete(cb);
        };
      },
    };

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Main />
        </BackendProvider>,
      );
    });
    await flush(6);

    const queueBtn = () =>
      [...host.querySelectorAll("nav button")].find((b) =>
        b.textContent?.trim().startsWith("Queue"),
      );
    expect(queueBtn()).toBeDefined();
    expect(queueBtn()?.querySelector(".nav-queue-spinner")).toBeNull();

    await act(async () => {
      emitQueue?.({
        jobs: [
          {
            meetingId: "m1",
            title: "Sprint sync",
            state: "running",
            progress: 0.4,
            waitingReason: null,
            scheduledUnixMs: null,
            etaSeconds: 30,
            finishedUnixMs: null,
            stages: [],
          },
        ],
        gpuOverride: null,
      });
    });
    await flush(4);

    const spinner = queueBtn()?.querySelector(".nav-queue-spinner");
    expect(spinner).not.toBeNull();
    // Decorative for assistive technology: the label is hidden text, not a live region.
    expect(spinner?.getAttribute("aria-hidden")).toBe("true");
    expect(queueBtn()?.querySelector('[role="status"]')).toBeNull();
    // The button name stays exactly "Queue"; the state is exposed via aria-describedby.
    expect(queueBtn()?.getAttribute("aria-label")).toBe("Queue");
    const describedBy = queueBtn()?.getAttribute("aria-describedby");
    expect(describedBy).toBe("nav-queue-status");
    expect(document.getElementById(describedBy ?? "")?.textContent).toBe("Queue is processing");

    await act(async () => {
      emitQueue?.({
        jobs: [
          {
            meetingId: "m1",
            title: "Sprint sync",
            state: "done",
            progress: 1,
            waitingReason: null,
            scheduledUnixMs: null,
            etaSeconds: null,
            finishedUnixMs: Date.now(),
            stages: [],
          },
        ],
        gpuOverride: null,
      });
    });
    await flush(4);

    expect(queueBtn()?.querySelector(".nav-queue-spinner")).toBeNull();
    expect(queueBtn()?.hasAttribute("aria-describedby")).toBe(false);
    expect(document.getElementById("nav-queue-status")).toBeNull();
  });

  it("shows project name labels on queue items (F-3)", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const baseQueue = await backend.queueState();
    const running = baseQueue.jobs.find((j) => j.state === "running")!;
    vi.spyOn(backend, "queueState").mockResolvedValue({
      gpuOverride: null,
      jobs: [{ ...running, projectName: "Nomad rover" }],
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    const card = host.querySelector('article[aria-label="Thruster review"]')!;
    expect(card.querySelector(".badge-project")?.textContent).toBe("Nomad rover");
  });

  it("supports pausing, resuming, and cancelling a running job with confirmation (F-9)", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const pauseSpy = vi.spyOn(backend, "pauseJob");
    const resumeSpy = vi.spyOn(backend, "resumeJob");
    const cancelSpy = vi.spyOn(backend, "cancelJob");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    const card = () => host.querySelector('article[aria-label="Thruster review"]');
    const dialog = () => document.body.querySelector('[role="dialog"]');
    const doneCount = () => card()?.querySelectorAll(".step-done").length ?? 0;
    const doneBefore = doneCount();
    expect(doneBefore).toBeGreaterThan(0);

    // Pause the running job: it transitions to Paused and shows Resume + Cancel.
    await act(async () => {
      buttonIn(card(), "Pause")!.click();
    });
    await flush(4);
    expect(pauseSpy).toHaveBeenCalledWith("m4");
    expect(card()?.querySelector(".badge-job-paused")?.textContent).toBe("Paused");
    expect(card()?.textContent).toContain("Completed stages are kept");
    expect(buttonIn(card(), "Pause")).toBeUndefined();
    expect(doneCount()).toBe(doneBefore);

    // Resume re-queues the job: the paused badge and the Resume button are gone.
    await act(async () => {
      buttonIn(card(), "Resume")!.click();
    });
    await flush(4);
    expect(resumeSpy).toHaveBeenCalledWith("m4");
    expect(card()?.querySelector(".badge-job-paused")).toBeNull();
    expect(buttonIn(card(), "Resume")).toBeUndefined();
    expect(card()?.textContent).not.toContain("Completed stages are kept");
    expect(doneCount()).toBe(doneBefore);

    // Cancel on a paused job asks for confirmation; Keep closes the dialog without cancelling.
    await act(async () => {
      await backend.pauseJob("m4");
    });
    await flush(4);
    await act(async () => {
      buttonIn(card(), "Cancel")!.click();
    });
    await flush(2);
    expect(dialog()).not.toBeNull();
    expect(dialog()?.textContent).toContain("Cancel processing");
    await act(async () => {
      buttonIn(dialog(), "Keep")!.click();
    });
    await flush(2);
    expect(dialog()).toBeNull();
    expect(cancelSpy).not.toHaveBeenCalled();

    // Open again and confirm: the job is cancelled and the dialog goes away.
    await act(async () => {
      buttonIn(card(), "Cancel")!.click();
    });
    await flush(2);
    await act(async () => {
      buttonIn(dialog(), "Cancel processing")!.click();
    });
    await flush(4);
    expect(cancelSpy).toHaveBeenCalledWith("m4");
    expect(card()).toBeNull();
    expect(dialog()).toBeNull();
  });

  it("cancels a RUNNING job through the confirmation modal and closes the dialog", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const cancelSpy = vi.spyOn(backend, "cancelJob");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);

    const card = () => host.querySelector('article[aria-label="Thruster review"]');
    const dialog = () => document.body.querySelector('[role="dialog"]');
    expect(card()?.querySelector(".badge-job-running")).not.toBeNull();

    await act(async () => {
      buttonIn(card(), "Cancel")!.click();
    });
    await flush(2);
    // A running job is never cancelled without asking first.
    expect(dialog()).not.toBeNull();
    expect(cancelSpy).not.toHaveBeenCalled();

    await act(async () => {
      buttonIn(dialog(), "Cancel processing")!.click();
    });
    await flush(4);
    expect(cancelSpy).toHaveBeenCalledWith("m4");
    expect(card()).toBeNull();
    expect(dialog()).toBeNull();
    expect((await backend.queueState()).jobs.some((j) => j.meetingId === "m4")).toBe(false);
  });

  it("closes the cancel dialog when the job stops being cancellable", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <QueueView />
        </BackendProvider>,
      );
    });
    await flush(6);
    const card = () => host.querySelector('article[aria-label="Thruster review"]');
    await act(async () => {
      buttonIn(card(), "Cancel")!.click();
    });
    await flush(2);
    expect(document.body.querySelector('[role="dialog"]')).not.toBeNull();

    // The job disappears behind the open dialog (cancelled elsewhere): the dialog must go too.
    await act(async () => {
      await backend.cancelJob("m4");
    });
    await flush(4);
    expect(card()).toBeNull();
    expect(document.body.querySelector('[role="dialog"]')).toBeNull();
  });

  it("shows no project label in the recorder panel when the recording has no project name", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "recordingState").mockResolvedValue({
      status: "recording",
      meetingId: "m-free",
      elapsedMs: 1000,
      sources: [],
      screenshotCount: 0,
      continuing: false,
      cycleId: null,
      projectName: null,
    });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });
    await flush(8);
    expect(host.textContent).toContain("Recording");
    expect(host.querySelector(".recording-project-label")).toBeNull();
  });

  it("shows the active project name in Record view and sidebar recording indicator while recording (F-2)", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await backend.setFirstRunDone(true);
    window.history.replaceState({}, "", "/?page=record");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Main />
        </BackendProvider>,
      );
    });
    await flush(8);

    // Start recording for the NOMAD project.
    await act(async () => {
      await backend.startRecording({
        sourceIds: ["mic:default"],
        report: { cycleId: "NOMAD", mode: "auto" },
      });
    });
    await flush(6);

    const recordLabel = host.querySelector(".recording-project-label");
    expect(recordLabel?.textContent).toBe("Nomad rover");
    const sideLive = host.querySelector(".side-live");
    expect(sideLive?.textContent).toContain("Nomad rover");
  });
});
