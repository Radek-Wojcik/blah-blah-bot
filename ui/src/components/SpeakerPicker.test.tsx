import { describe, expect, it, vi } from "vitest";
import { act, type FormEvent } from "react";
import { createRoot } from "react-dom/client";
import {
  filterSpeakerOptions,
  projectBadgeStyle,
  SPEAKER_PICKER_PAGE_SIZE,
  SpeakerPicker,
  type SpeakerOption,
} from "./SpeakerPicker";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

const css = readFileSync(resolve(process.cwd(), "src/styles.css"), "utf8");

/** The declarations of every plain rule `selector { ... }` in the stylesheet, joined. */
function cssRule(selector: string, source: string): string {
  const bodies: string[] = [];
  let from = 0;
  for (;;) {
    const at = source.indexOf(`\n${selector} {`, from);
    if (at < 0) break;
    const open = source.indexOf("{", at);
    const close = source.indexOf("}", open);
    bodies.push(source.slice(open + 1, close));
    from = close;
  }
  return bodies.join("\n");
}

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

    // Check ARIA roles and relationships (dialog trigger -> dialog -> search + listbox).
    expect(trigger.getAttribute("aria-haspopup")).toBe("dialog");
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    const popover = document.querySelector<HTMLElement>(".speaker-picker-popover")!;
    expect(popover.getAttribute("role")).toBe("dialog");
    expect(popover.getAttribute("aria-label")).toBe("Choose speaker for Speaker 1");
    expect(trigger.getAttribute("aria-controls")).toBe(popover.id);

    const searchInput = document.querySelector<HTMLInputElement>(".speaker-picker-search")!;
    const listbox = document.querySelector<HTMLElement>('[role="listbox"]')!;
    expect(searchInput.getAttribute("aria-controls")).toBe(listbox.id);
    expect(searchInput.getAttribute("aria-activedescendant")).toBeTruthy();
    expect(listbox.getAttribute("aria-activedescendant")).toBe(
      searchInput.getAttribute("aria-activedescendant"),
    );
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

  it("portals into .modal-backdrop, clamps within viewport, flips X/Y, focuses searchbox with preventScroll, and closes on scroll-out", () => {
    const backdrop = document.createElement("div");
    backdrop.className = "modal-backdrop";
    const host = document.createElement("div");
    backdrop.appendChild(host);
    document.body.appendChild(backdrop);
    const root = createRoot(host);

    const origInnerWidth = window.innerWidth;
    const origInnerHeight = window.innerHeight;
    Object.defineProperty(window, "innerWidth", { value: 800, configurable: true });
    Object.defineProperty(window, "innerHeight", { value: 600, configurable: true });

    let triggerRect = {
      left: 650,
      top: 550,
      right: 780,
      bottom: 580,
      width: 130,
      height: 30,
      x: 650,
      y: 550,
      toJSON: () => ({}),
    };
    const popoverRect = {
      left: 0,
      top: 0,
      right: 320,
      bottom: 240,
      width: 320,
      height: 240,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    };

    const origGetRect = HTMLElement.prototype.getBoundingClientRect;
    const rectSpy = vi
      .spyOn(HTMLElement.prototype, "getBoundingClientRect")
      .mockImplementation(function (this: HTMLElement) {
        if (this.classList.contains("speaker-picker-trigger")) {
          return triggerRect as DOMRect;
        }
        if (this.classList.contains("speaker-picker-popover")) {
          return popoverRect as DOMRect;
        }
        return origGetRect.call(this);
      });

    const origFocus = HTMLElement.prototype.focus;
    const focusCalls: Array<{ el: HTMLElement; options?: FocusOptions }> = [];
    vi.spyOn(HTMLElement.prototype, "focus").mockImplementation(function (
      this: HTMLElement,
      options?: FocusOptions,
    ) {
      focusCalls.push({ el: this, options });
      return origFocus.call(this, options);
    });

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
    act(() => {
      trigger.click();
    });

    const popover = document.querySelector<HTMLElement>(".speaker-picker-popover")!;
    const searchInput = document.querySelector<HTMLInputElement>(".speaker-picker-search")!;
    expect(popover).not.toBeNull();
    expect(popover.parentElement).toBe(backdrop);
    expect(popover.dataset.flippedX).toBe("true");
    expect(popover.dataset.flippedY).toBe("true");

    const left = Number.parseFloat(popover.style.left);
    const top = Number.parseFloat(popover.style.top);
    expect(left).toBeGreaterThanOrEqual(8);
    expect(left + popoverRect.width).toBeLessThanOrEqual(window.innerWidth - 8);
    expect(top).toBeGreaterThanOrEqual(8);
    expect(top + popoverRect.height).toBeLessThanOrEqual(window.innerHeight - 8);
    expect(popover.style.maxWidth).toBeTruthy();
    expect(popover.style.maxHeight).toBeTruthy();

    // Search input receives explicit focus with preventScroll after positioning.
    expect(document.activeElement).toBe(searchInput);
    expect(focusCalls.some((c) => c.el === searchInput && c.options?.preventScroll === true)).toBe(
      true,
    );

    // Internal scroll inside .speaker-picker-list is ignored (does not reposition).
    const rectCallsBeforeInternalScroll = rectSpy.mock.calls.length;
    const list = popover.querySelector<HTMLElement>(".speaker-picker-list")!;
    act(() => {
      list.dispatchEvent(new Event("scroll", { bubbles: false }));
    });
    expect(rectSpy.mock.calls.length).toBe(rectCallsBeforeInternalScroll);
    expect(document.querySelector(".speaker-picker-popover")).not.toBeNull();

    // Scrolling the trigger out of the viewport closes the popover.
    triggerRect = {
      ...triggerRect,
      top: -50,
      bottom: -20,
      y: -50,
    };
    act(() => {
      window.dispatchEvent(new Event("scroll"));
    });
    expect(document.querySelector(".speaker-picker-popover")).toBeNull();

    Object.defineProperty(window, "innerWidth", { value: origInnerWidth, configurable: true });
    Object.defineProperty(window, "innerHeight", { value: origInnerHeight, configurable: true });
    act(() => root.unmount());
    backdrop.remove();
    vi.restoreAllMocks();
  });

  it("supports keyboard navigation (ArrowDown/ArrowUp/Home/End/Enter) without submitting a form, and captures Escape before parent modal", () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    const onSelect = vi.fn();
    const onSubmit = vi.fn((e: FormEvent) => e.preventDefault());

    act(() => {
      root.render(
        <form onSubmit={onSubmit}>
          <SpeakerPicker
            voiceLabel="Speaker 1"
            currentProjectId="NOMAD"
            options={makeOptions(5)}
            selectedId={null}
            selectedLabel={null}
            skipped={false}
            onSelect={onSelect}
            onCreateNew={vi.fn()}
            onSkip={vi.fn()}
          />
        </form>,
      );
    });

    // Register a parent modal Escape handler on document BEFORE opening the picker.
    const parentEscape = vi.fn();
    const onParentKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") parentEscape();
    };
    document.addEventListener("keydown", onParentKeyDown);

    const trigger = host.querySelector<HTMLButtonElement>(".speaker-picker-trigger")!;
    act(() => {
      trigger.click();
    });

    const search = document.querySelector<HTMLInputElement>(".speaker-picker-search")!;
    const options = Array.from(document.querySelectorAll<HTMLButtonElement>('[role="option"]'));
    expect(options.length).toBe(5);
    expect(search.getAttribute("aria-activedescendant")).toBe(options[0].id);

    // ArrowDown moves to index 1, ArrowUp moves back to index 0, End moves to last, Home moves to first.
    act(() => {
      search.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    });
    expect(search.getAttribute("aria-activedescendant")).toBe(options[1].id);
    expect(options[1].classList.contains("is-highlighted")).toBe(true);

    act(() => {
      search.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true }));
    });
    expect(search.getAttribute("aria-activedescendant")).toBe(options[0].id);

    act(() => {
      search.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
    });
    expect(search.getAttribute("aria-activedescendant")).toBe(options[4].id);

    act(() => {
      search.dispatchEvent(new KeyboardEvent("keydown", { key: "Home", bubbles: true }));
    });
    expect(search.getAttribute("aria-activedescendant")).toBe(options[0].id);

    act(() => {
      search.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    });
    expect(search.getAttribute("aria-activedescendant")).toBe(options[1].id);

    // Enter selects the active option, closes picker, returns focus to trigger, and does not submit form.
    const enterEvent = new KeyboardEvent("keydown", {
      key: "Enter",
      bubbles: true,
      cancelable: true,
    });
    act(() => {
      search.dispatchEvent(enterEvent);
    });
    expect(enterEvent.defaultPrevented).toBe(true);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(document.querySelector(".speaker-picker-popover")).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Reopen, filter to 0 results, press Enter -> still prevents default and does not submit form.
    act(() => {
      trigger.click();
    });
    const search2 = document.querySelector<HTMLInputElement>(".speaker-picker-search")!;
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    act(() => {
      setter.call(search2, "zzzz-no-match");
      search2.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const emptyEnter = new KeyboardEvent("keydown", {
      key: "Enter",
      bubbles: true,
      cancelable: true,
    });
    act(() => {
      search2.dispatchEvent(emptyEnter);
    });
    expect(emptyEnter.defaultPrevented).toBe(true);
    expect(onSubmit).not.toHaveBeenCalled();

    // Escape in capture phase closes picker and stops propagation before parentEscape fires.
    act(() => {
      search2.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
    });
    expect(document.querySelector(".speaker-picker-popover")).toBeNull();
    expect(document.activeElement).toBe(trigger);
    expect(parentEscape).not.toHaveBeenCalled();

    document.removeEventListener("keydown", onParentKeyDown);
    act(() => root.unmount());
    host.remove();
  });

  it("renders the search field as a compact single-line search input (B-21)", () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);

    act(() => {
      root.render(
        <SpeakerPicker
          voiceLabel="Speaker 1"
          currentProjectId="proj-a"
          options={[{ id: "p1", name: "Alice", projects: ["proj-a"], inCurrentProject: true }]}
          selectedId={null}
          selectedLabel={null}
          skipped={false}
          onSelect={() => {}}
          onCreateNew={() => {}}
          onSkip={() => {}}
        />,
      );
    });

    const trigger = host.querySelector<HTMLButtonElement>(".speaker-picker-trigger")!;
    act(() => {
      trigger.click();
    });

    const search = document.querySelector<HTMLInputElement>(".speaker-picker-search");
    expect(search).not.toBeNull();
    expect(search?.tagName).toBe("INPUT");
    expect(search?.type).toBe("search");
    // The generic `.voice-input` rule gives fields `flex: 1 1 160px`, which stretches a field
    // inside the column-flex popover. The picker search must opt out in the stylesheet.
    const rule = cssRule(".speaker-picker-search", css);
    expect(rule).toMatch(/flex:\s*0 0 auto/);

    act(() => root.unmount());
    host.remove();
  });
});
