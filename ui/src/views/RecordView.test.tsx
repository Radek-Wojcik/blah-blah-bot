import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { RecordView } from "./RecordView";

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

async function mount(backend: ReturnType<typeof createMockBackend>) {
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <RecordView />
      </BackendProvider>,
    );
  });
  await flush();
}

function checkboxFor(labelText: string): HTMLInputElement {
  const row = Array.from(host.querySelectorAll<HTMLLabelElement>("label.pick-row")).find((l) =>
    l.textContent?.includes(labelText),
  );
  if (!row) throw new Error(`No source row matching ${labelText}`);
  return row.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
}

describe("RecordView layout, Sources checklist, and per-meeting detail level", () => {
  it("B-4: renders two-column layout with Briefing on the right, prominent Record button, and collapsible Recording tips", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await mount(backend);

    // Two-column layout: left holds RecorderPanel (recording on top, sources below), right holds Briefing.
    const grid = host.querySelector(".record-tab-grid");
    expect(grid).not.toBeNull();
    const left = grid!.querySelector(".record-tab-left");
    const right = grid!.querySelector(".record-tab-right");
    expect(left?.querySelector(".recorder-panel-full")).not.toBeNull();
    expect(right?.querySelector(".record-briefing-panel")).not.toBeNull();

    // Primary large Record button is visible in the top recording block.
    const recordBtn = left!.querySelector<HTMLButtonElement>(
      "button.btn-record.btn-record-primary",
    );
    expect(recordBtn).not.toBeNull();
    expect(recordBtn!.textContent).toBe("Record");

    // Recording tips are collapsed by default while shortcut hints remain visible.
    const toggle = host.querySelector<HTMLButtonElement>(".record-tips-toggle")!;
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(host.querySelector("#record-tips-panel")).toBeNull();
    expect(host.querySelector(".record-shortcut-hint")?.textContent).toContain("Ctrl+Alt+Shift+F9");

    // Opening tips shows the overlay panel; Escape closes it and restores focus.
    await act(async () => toggle.click());
    await flush();
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(host.querySelector("#record-tips-panel")).not.toBeNull();

    await act(async () => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await flush();
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(host.querySelector("#record-tips-panel")).toBeNull();
  });

  it("B-5: keeps the Sources checkbox layout while recording and adds/removes sources via checkboxes", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const addSpy = vi.spyOn(backend, "addSource");
    const removeSpy = vi.spyOn(backend, "removeSource");
    await mount(backend);

    // Pre-recording: fieldset.picker with checkboxes; start with microphone only.
    expect(host.querySelector("fieldset.picker")).not.toBeNull();
    const micBefore = checkboxFor("Microphone (USB headset)");
    expect(micBefore.checked).toBe(true);
    const discordBefore = checkboxFor("Discord");
    if (discordBefore.checked) {
      await act(async () => discordBefore.click());
      await flush();
    }

    const recordBtn = host.querySelector<HTMLButtonElement>("button.btn-record")!;
    await act(async () => recordBtn.click());
    await flush();

    // During recording: still the same fieldset.picker, no separate Add source dropdown.
    expect(host.querySelector("fieldset.picker")).not.toBeNull();
    expect(host.querySelector("#recorder-add-source")).toBeNull();
    expect(checkboxFor("Microphone (USB headset)").checked).toBe(true);
    expect(checkboxFor("Discord").checked).toBe(false);

    // Ticking Discord adds it to the running recording.
    await act(async () => checkboxFor("Discord").click());
    await flush();
    expect(addSpy).toHaveBeenCalledWith(expect.stringContaining("app:"));
    expect(checkboxFor("Discord").checked).toBe(true);

    // Unticking Discord removes it (N-35) and marks it as removed.
    await act(async () => checkboxFor("Discord").click());
    await flush();
    expect(removeSpy).toHaveBeenCalledWith(expect.stringContaining("app:"));
    expect(checkboxFor("Discord").checked).toBe(false);
    expect(host.textContent).toContain("Removed by user");
  });

  it("B-8: lets the user override report detail level for one meeting without changing project defaults", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const startSpy = vi.spyOn(backend, "startRecording");
    await mount(backend);

    const detailSelect = host.querySelector<HTMLSelectElement>(
      'select[aria-label="Report detail"]',
    )!;
    expect(detailSelect).not.toBeNull();
    expect(detailSelect.value).toBe("");
    expect(detailSelect.options[0].textContent).toContain("Project setting (Standard)");

    // Choose Detailed for this meeting only.
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!;
      setter.call(detailSelect, "detailed");
      detailSelect.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    expect(detailSelect.value).toBe("detailed");

    const recordBtn = host.querySelector<HTMLButtonElement>("button.btn-record")!;
    await act(async () => recordBtn.click());
    await flush();

    expect(startSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        report: expect.objectContaining({ detailLevel: "detailed" }),
      }),
    );

    // Project's own setting must remain unchanged (standard).
    const defaults = await backend.reportDefaults("NOMAD");
    expect(defaults.detailLevel).toBe("standard");

    // After stopping, the detail selector resets to Project setting for the next meeting.
    const stopBtn = host.querySelector<HTMLButtonElement>("button.btn-stop")!;
    await act(async () => stopBtn.click());
    await flush();
    const detailAfter = host.querySelector<HTMLSelectElement>(
      'select[aria-label="Report detail"]',
    )!;
    expect(detailAfter.value).toBe("");
  });

  it("BUG-3: responsive Record view CSS stretches the Record block across 1280, 1920, and 2560 layouts", () => {
    const css = readFileSync(resolve(import.meta.dirname, "../styles.css"), "utf8");
    // Base (1280px): left recorder column gets more space and stretches to 100% width.
    expect(css).toMatch(
      /\.record-tab-grid\s*\{[^}]*grid-template-columns:\s*minmax\(0,\s*1\.25fr\)\s+minmax\(300px,\s*0\.95fr\)/,
    );
    const panelWidthRule = css.match(/\.record-tab-left\s+\.record-current-panel[^{]*\{([^}]*)\}/);
    expect(panelWidthRule).not.toBeNull();
    expect(panelWidthRule![0]).toContain(".record-tab-left .recorder-continue-panel");
    expect(panelWidthRule![1]).toMatch(/width:\s*100%/);
    expect(panelWidthRule![1]).toMatch(/min-width:\s*0/);
    expect(css).toMatch(/\.record-primary-actions\s*\{[^}]*width:\s*100%/);
    // 1920px (>= 1600px): Record panel children (except config/sources) span full width of the expanded left column.
    expect(css).toMatch(
      /\.record-tab-left\s+\.recorder-panel-full\s*>\s*:not\(\.recorder-config-panel\):not\(\.recorder-sources\)\s*\{[^}]*grid-column:\s*1\s*\/\s*-1/,
    );
    // 2560px (>= 2200px): left recorder column stretches further on ultrawide displays.
    expect(css).toMatch(
      /@media\s*\(min-width:\s*2200px\)\s*\{\s*\.record-tab-grid\s*\{[^}]*1\.6fr/,
    );
  });

  it("BUG-16: places the settings card and Sources side by side on wide screens without stranding settings", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await mount(backend);

    const panel = host.querySelector(".record-tab-left .recorder-panel-full");
    expect(panel).not.toBeNull();
    expect(panel!.querySelector(":scope > .record-current-panel")).not.toBeNull();
    expect(panel!.querySelector(":scope > .recorder-config-panel")).not.toBeNull();
    expect(panel!.querySelector(":scope > .recorder-sources")).not.toBeNull();

    const css = readFileSync(resolve(import.meta.dirname, "../styles.css"), "utf8");
    // Regression guard: :last-child must not force .recorder-sources onto a separate row
    // leaving empty space beside .recorder-config-panel.
    expect(css).not.toMatch(/\.recorder-panel-full\s*>\s*:last-child/);
    expect(css).toMatch(
      /\.recorder-panel-full\s*>\s*:not\(\.recorder-config-panel\):not\(\.recorder-sources\)\s*\{[^}]*grid-column:\s*1\s*\/\s*-1/,
    );
    expect(css).toMatch(
      /\.recorder-panel-full:not\(:has\(>\s*\.recorder-config-panel\)\)\s*>\s*\.recorder-sources\s*\{[^}]*grid-column:\s*1\s*\/\s*-1/,
    );
  });
});
