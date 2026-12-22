import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { computePopoverPosition, HelpPopover } from "./HelpPopover";
import { RecorderPanel } from "./RecorderPanel";
import { UnsavedDialog } from "./UnsavedDialog";
import { WaveformEq } from "./WaveformEq";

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

describe("HelpPopover", () => {
  it("toggles open on click and closes on Escape or outside click", async () => {
    await act(async () => {
      root.render(
        <div>
          <HelpPopover title="GPU Threshold" recommended="40% max utilization">
            <p>Waits while the GPU is busy in another application.</p>
          </HelpPopover>
          <button type="button" className="outside">
            Outside
          </button>
        </div>,
      );
    });

    const btn = host.querySelector("button.help-popover-btn") as HTMLButtonElement;
    expect(btn.getAttribute("aria-label")).toBe("Help: GPU Threshold");
    expect(btn.getAttribute("aria-expanded")).toBe("false");
    expect(document.querySelector(".help-popover-card")).toBeNull();

    await act(async () => {
      btn.click();
    });
    expect(btn.getAttribute("aria-expanded")).toBe("true");
    const card = document.querySelector(".help-popover-card") as HTMLElement;
    expect(card).not.toBeNull();
    // Rendered in a document.body portal so overflow:hidden / clip-path tiles do not clip it.
    expect(card.parentElement).toBe(document.body);
    expect(card.textContent).toContain("GPU Threshold");
    expect(card.textContent).toContain("40% max utilization");

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(document.querySelector(".help-popover-card")).toBeNull();

    await act(async () => {
      btn.click();
    });
    expect(document.querySelector(".help-popover-card")).not.toBeNull();

    const outside = host.querySelector("button.outside") as HTMLButtonElement;
    await act(async () => {
      outside.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    expect(document.querySelector(".help-popover-card")).toBeNull();
  });

  it("flips left/up near viewport edges and clamps maxWidth at narrow viewports", () => {
    // Near the right edge of a 1280px window: flips left so it stays inside the viewport.
    const rightEdge = computePopoverPosition(
      { left: 1240, top: 100, right: 1262, bottom: 122, width: 22, height: 22 },
      { width: 300, height: 140 },
      { width: 1280, height: 800 },
    );
    expect(rightEdge.flippedX).toBe(true);
    expect(rightEdge.left + 300).toBeLessThanOrEqual(1280 - 8);
    expect(rightEdge.left).toBeGreaterThanOrEqual(8);

    // Near the bottom edge: flips above the trigger.
    const bottomEdge = computePopoverPosition(
      { left: 100, top: 560, right: 122, bottom: 582, width: 22, height: 22 },
      { width: 280, height: 140 },
      { width: 800, height: 600 },
    );
    expect(bottomEdge.flippedY).toBe(true);
    expect(bottomEdge.top + 140).toBeLessThanOrEqual(560);
    expect(bottomEdge.top).toBeGreaterThanOrEqual(8);

    // Narrow 320px viewport: maxWidth shrinks to viewport - 16px and stays clamped.
    const narrow = computePopoverPosition(
      { left: 280, top: 80, right: 302, bottom: 102, width: 22, height: 22 },
      { width: 320, height: 120 },
      { width: 320, height: 600 },
    );
    expect(narrow.maxWidth).toBe(304);
    expect(narrow.left).toBe(8);
    expect(narrow.left + narrow.maxWidth).toBeLessThanOrEqual(320 - 8);

    // Short viewport with a tall card: maxHeight is bounded by available room so it never overlaps its trigger.
    const shortVp = computePopoverPosition(
      { left: 100, top: 190, right: 122, bottom: 210, width: 22, height: 20 },
      { width: 280, height: 320 },
      { width: 800, height: 400 },
    );
    expect(shortVp.maxHeight).toBeLessThanOrEqual(176);
    expect(shortVp.top).toBeGreaterThanOrEqual(210 + 6);
    expect(shortVp.top + shortVp.maxHeight).toBeLessThanOrEqual(400 - 8);
  });

  it("portals into an enclosing modal backdrop and stops Escape from closing the modal", async () => {
    const onModalEscape = vi.fn();
    const modalListener = (e: KeyboardEvent) => {
      if (e.key === "Escape") onModalEscape();
    };
    window.addEventListener("keydown", modalListener);
    try {
      await act(async () => {
        root.render(
          <div className="modal-backdrop">
            <div role="dialog" aria-modal="true">
              <HelpPopover title="Modal help" text="Explains a modal field." />
            </div>
          </div>,
        );
      });

      const backdrop = host.querySelector(".modal-backdrop") as HTMLElement;
      const btn = host.querySelector("button.help-popover-btn") as HTMLButtonElement;
      await act(async () => {
        btn.click();
      });

      const card = document.querySelector(".help-popover-card") as HTMLElement;
      expect(card).not.toBeNull();
      expect(card.parentElement).toBe(backdrop);
      expect(btn.getAttribute("aria-describedby")).toBe(card.id);

      await act(async () => {
        window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
      });
      expect(document.querySelector(".help-popover-card")).toBeNull();
      expect(onModalEscape).not.toHaveBeenCalled();
    } finally {
      window.removeEventListener("keydown", modalListener);
    }
  });

  it("closes when the trigger scrolls outside the viewport", async () => {
    await act(async () => {
      root.render(<HelpPopover title="Scroll help" text="Closes when scrolled away." />);
    });
    const btn = host.querySelector("button.help-popover-btn") as HTMLButtonElement;
    vi.spyOn(btn, "getBoundingClientRect").mockReturnValue({
      left: 100,
      top: 100,
      right: 122,
      bottom: 122,
      width: 22,
      height: 22,
      x: 100,
      y: 100,
      toJSON: () => ({}),
    });
    await act(async () => {
      btn.click();
    });
    expect(document.querySelector(".help-popover-card")).not.toBeNull();

    vi.spyOn(btn, "getBoundingClientRect").mockReturnValue({
      left: 100,
      top: -40,
      right: 122,
      bottom: -18,
      width: 22,
      height: 22,
      x: 100,
      y: -40,
      toJSON: () => ({}),
    });
    await act(async () => {
      window.dispatchEvent(new Event("scroll"));
    });
    expect(document.querySelector(".help-popover-card")).toBeNull();
  });
});

describe("WaveformEq", () => {
  it("renders 12 bars scaled dynamically by real RecordingLevels", async () => {
    const bars = [0.1, 0.2, 0.35, 0.5, 0.75, 0.9, 0.65, 0.4, 0.3, 0.25, 0.15, 0.8];
    await act(async () => {
      root.render(<WaveformEq levels={{ peak: 0.9, rms: 0.48, bars }} active={true} />);
    });

    const container = host.querySelector(".waveform-eq") as HTMLElement;
    expect(container.dataset.active).toBe("true");
    expect(container.dataset.peak).toBe("0.90");
    const barNodes = host.querySelectorAll(".waveform-eq-bar");
    expect(barNodes.length).toBe(12);
    expect((barNodes[5] as HTMLElement).dataset.level).toBe("0.90");
    expect((barNodes[5] as HTMLElement).style.transform).toMatch(/scaleY\(0\.90*\)/);
  });
});

describe("UnsavedDialog", () => {
  it("renders banner and modal confirmation and triggers save, discard, and cancel", async () => {
    const onSave = vi.fn();
    const onDiscard = vi.fn();
    const onCancel = vi.fn();

    await act(async () => {
      root.render(
        <UnsavedDialog
          open={true}
          dirty={true}
          onSave={onSave}
          onDiscard={onDiscard}
          onCancel={onCancel}
        />,
      );
    });

    expect(host.querySelector(".unsaved-bar")).not.toBeNull();
    const dialog = host.querySelector("[role=dialog]") as HTMLElement;
    expect(dialog).not.toBeNull();

    const buttons = Array.from(dialog.querySelectorAll("button"));
    const cancelBtn = buttons.find((b) => b.textContent === "Cancel")!;
    const discardBtn = buttons.find((b) => b.textContent === "Discard")!;
    const saveBtn = buttons.find((b) => b.textContent === "Save")!;

    await act(async () => {
      cancelBtn.click();
      discardBtn.click();
      saveBtn.click();
    });

    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onDiscard).toHaveBeenCalledTimes(1);
    expect(onSave).toHaveBeenCalledTimes(1);
  });
});

describe("RecorderPanel", () => {
  it("restores persisted sources, auto-saves toggled sources, records and returns to standby on stop", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await backend.saveLastSources(["mic:default", "app_name:discord"]);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <RecorderPanel />
        </BackendProvider>,
      );
    });

    // Wait for initial promises (listCycles, getSettings, listSources, reportDefaults).
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });

    const checkboxes = Array.from(
      host.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
    );
    expect(checkboxes.length).toBeGreaterThanOrEqual(3);
    const checkedCount = checkboxes.filter((c) => c.checked).length;
    expect(checkedCount).toBe(2);

    // Toggle Teams checkbox and verify saveLastSources was updated.
    const teamsCheckbox = checkboxes.find((c) => !c.checked && !c.closest(".recorder-skip-tasks"))!;
    await act(async () => {
      teamsCheckbox.click();
      await new Promise((r) => setTimeout(r, 10));
    });
    expect((await backend.getSettings()).lastSourceKeys).toContain("app_name:microsoft teams");

    // Start recording.
    const recordBtn = host.querySelector("button.btn-record") as HTMLButtonElement;
    expect(recordBtn.disabled).toBe(false);
    await act(async () => {
      recordBtn.click();
      await new Promise((r) => setTimeout(r, 20));
    });
    expect((await backend.recordingState()).status).toBe("recording");

    // Stop recording and verify panel returns cleanly to standby without an inline banner.
    const stopBtn = host.querySelector("button.btn-stop") as HTMLButtonElement;
    expect(stopBtn).not.toBeNull();
    await act(async () => {
      stopBtn.click();
      await new Promise((r) => setTimeout(r, 20));
    });
    expect((await backend.recordingState()).status).toBe("idle");
    expect(host.querySelector(".recorder-post-stop")).toBeNull();
    expect(host.textContent).toContain("Standby");
  });
});
