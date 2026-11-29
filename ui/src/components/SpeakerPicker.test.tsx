import { describe, expect, it, vi } from "vitest";
import { act } from "react";
import { createRoot } from "react-dom/client";
import {
  filterSpeakerOptions,
  projectBadgeStyle,
  SPEAKER_PICKER_PAGE_SIZE,
  SpeakerPicker,
  type SpeakerOption,
} from "./SpeakerPicker";

function makeOptions(count: number): SpeakerOption[] {
  return Array.from({ length: count }, (_, i) => ({
    id: `p-${i + 1}`,
    name:
      i === 0
        ? "Jan Kowalski"
        : i === 1
          ? "Anna Nowak"
          : `Person ${String(i + 1).padStart(2, "0")}`,
    projects: i % 3 === 0 ? ["NOMAD"] : i % 3 === 1 ? ["ATLAS"] : [],
    inCurrentProject: i % 3 === 0,
  }));
}

describe("SpeakerPicker", () => {
  it("filters by first and last name and groups current project first", () => {
    const opts = makeOptions(6);
    const byLast = filterSpeakerOptions(opts, "kowalski");
    expect(byLast.map((o) => o.id)).toEqual(["p-1"]);

    const byBoth = filterSpeakerOptions(opts, "anna now");
    expect(byBoth.map((o) => o.id)).toEqual(["p-2"]);

    const all = filterSpeakerOptions(opts, "");
    const firstNonCurrent = all.findIndex((o) => !o.inCurrentProject);
    expect(firstNonCurrent).toBeGreaterThan(0);
    expect(all.slice(0, firstNonCurrent).every((o) => o.inCurrentProject)).toBe(true);
  });

  it("caps visible rows to 10 and reveals more with Show more, showing project badges", () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    const onSelect = vi.fn();

    act(() => {
      root.render(
        <SpeakerPicker
          voiceLabel="Speaker 1"
          currentProjectId="NOMAD"
          options={makeOptions(15)}
          selectedId={null}
          selectedLabel={null}
          skipped={false}
          onSelect={onSelect}
          onCreateNew={vi.fn()}
          onSkip={vi.fn()}
        />,
      );
    });

    const trigger = host.querySelector<HTMLButtonElement>(".speaker-picker-trigger")!;
    act(() => {
      trigger.click();
    });

    const popover = document.querySelector<HTMLElement>(".speaker-picker-popover")!;
    expect(popover).not.toBeNull();
    expect(popover.parentElement).toBe(document.body);
    expect(host.querySelector(".speaker-picker-popover")).toBeNull();

    expect(popover.querySelectorAll('[role="option"]').length).toBe(SPEAKER_PICKER_PAGE_SIZE);
    const moreBtn = popover.querySelector<HTMLButtonElement>(".speaker-picker-more")!;
    expect(moreBtn.textContent).toContain("Show more (5 remaining)");

    // Project badges are rendered with deterministic colours.
    expect(popover.querySelectorAll(".speaker-project-badge").length).toBeGreaterThan(0);
    expect(projectBadgeStyle("NOMAD")).toEqual(projectBadgeStyle("NOMAD"));

    act(() => {
      moreBtn.click();
    });
    expect(popover.querySelectorAll('[role="option"]').length).toBe(15);

    // Clicking an option invokes onSelect and closes the popover.
    act(() => {
      popover.querySelector<HTMLButtonElement>('[role="option"]')!.click();
    });
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(document.querySelector(".speaker-picker-popover")).toBeNull();

    act(() => root.unmount());
    host.remove();
  });

  it("filters via search input, resets query on Escape/outside click/toggle, and uses valid ARIA roles", () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);

    act(() => {
      root.render(
        <SpeakerPicker
          voiceLabel="Speaker 1"
          currentProjectId="NOMAD"
          options={makeOptions(12)}
          selectedId={null}
          selectedLabel={null}
          skipped={false}
          onSelect={vi.fn()}
          onCreateNew={vi.fn()}
          onSkip={vi.fn()}
        />,
      );
    });

    const trigger = host.querySelector<HTMLButtonElement>(".speaker-picker-trigger")!;
    act(() => {
      trigger.click();
    });

    // Check ARIA roles inside listbox.
    const listbox = document.querySelector('[role="listbox"]')!;
    expect(listbox.querySelectorAll('[role="group"]').length).toBeGreaterThan(0);
    for (const ul of listbox.querySelectorAll("ul")) {
      expect(ul.getAttribute("role")).toBe("none");
    }
    for (const li of listbox.querySelectorAll("li")) {
      expect(li.getAttribute("role")).toBe("none");
    }

    // Type into search input and verify filtered results.
    const setSearch = (val: string) => {
      const input = document.querySelector<HTMLInputElement>(".speaker-picker-search")!;
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      act(() => {
        setter.call(input, val);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
    };

    setSearch("kowalski");
    expect(document.querySelectorAll('[role="option"]').length).toBe(1);
    expect(document.querySelector('[role="option"]')!.textContent).toContain("Jan Kowalski");

    // Clicking inside the portaled popover does not close it.
    act(() => {
      document
        .querySelector(".speaker-picker-popover")!
        .dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    expect(document.querySelector(".speaker-picker-popover")).not.toBeNull();

    // Closing with Escape clears query on reopen and returns focus to trigger.
    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(document.querySelector(".speaker-picker-popover")).toBeNull();
    expect(document.activeElement).toBe(trigger);

    act(() => {
      trigger.click();
    });
    expect(document.querySelector<HTMLInputElement>(".speaker-picker-search")!.value).toBe("");
    expect(document.querySelectorAll('[role="option"]').length).toBe(SPEAKER_PICKER_PAGE_SIZE);

    // Closing via toggle button also clears query.
    setSearch("nowak");
    expect(document.querySelectorAll('[role="option"]').length).toBe(1);
    act(() => {
      trigger.click();
    });
    act(() => {
      trigger.click();
    });
    expect(document.querySelector<HTMLInputElement>(".speaker-picker-search")!.value).toBe("");

    // Closing via outside mousedown also clears query.
    setSearch("kowalski");
    act(() => {
      document.body.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    expect(document.querySelector(".speaker-picker-popover")).toBeNull();
    act(() => {
      trigger.click();
    });
    expect(document.querySelector<HTMLInputElement>(".speaker-picker-search")!.value).toBe("");

    act(() => root.unmount());
    host.remove();
  });

  it("portals into the nearest .modal-backdrop when inside a modal and flips up near viewport bottom", () => {
    const backdrop = document.createElement("div");
    backdrop.className = "modal-backdrop";
    const host = document.createElement("div");
    backdrop.appendChild(host);
    document.body.appendChild(backdrop);
    const root = createRoot(host);

    act(() => {
      root.render(
        <SpeakerPicker
          voiceLabel="Speaker 1"
          currentProjectId="NOMAD"
          options={makeOptions(5)}
          selectedId={null}
          selectedLabel={null}
          skipped={false}
          onSelect={vi.fn()}
          onCreateNew={vi.fn()}
          onSkip={vi.fn()}
        />,
      );
    });

    const trigger = host.querySelector<HTMLButtonElement>(".speaker-picker-trigger")!;
    vi.spyOn(trigger, "getBoundingClientRect").mockReturnValue({
      left: 100,
      top: window.innerHeight - 40,
      right: 320,
      bottom: window.innerHeight - 10,
      width: 220,
      height: 30,
      x: 100,
      y: window.innerHeight - 40,
      toJSON: () => ({}),
    });

    act(() => {
      trigger.click();
    });

    const popover = document.querySelector<HTMLElement>(".speaker-picker-popover")!;
    expect(popover).not.toBeNull();
    expect(popover.parentElement).toBe(backdrop);
    expect(popover.dataset.flippedY).toBe("true");
    expect(popover.style.maxWidth).toBeTruthy();
    expect(popover.style.maxHeight).toBeTruthy();

    act(() => root.unmount());
    backdrop.remove();
    vi.restoreAllMocks();
  });
});
