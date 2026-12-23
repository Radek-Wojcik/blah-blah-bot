import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TaskDetails } from "./TaskDetails";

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
});

type Save = (details: string | null) => Promise<boolean>;

async function mount(details: string | null, editable = true, ok = true) {
  const onSave = vi.fn<Save>().mockResolvedValue(ok);
  await act(async () =>
    root.render(
      <TaskDetails task="Order parts" details={details} editable={editable} onSave={onSave} />,
    ),
  );
  return onSave;
}

const trigger = () => host.querySelector<HTMLButtonElement>("button")!;
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]');
const textarea = () => document.querySelector("textarea")!;
const button = (name: string) =>
  [...(dialog()?.querySelectorAll("button") ?? [])].find((b) => b.textContent === name)!;
const click = (el: Element) =>
  act(async () => void el.dispatchEvent(new MouseEvent("click", { bubbles: true })));
const escape = () =>
  act(
    async () =>
      void (document.activeElement ?? document.body).dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      ),
  );
const clickOutside = () =>
  act(async () => {
    const el = document.querySelector(".task-details-shield") ?? document.body;
    el.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
  });
const type = (value: string) =>
  act(async () => {
    const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    set.call(textarea(), value);
    textarea().dispatchEvent(new Event("input", { bubbles: true }));
  });

describe("TaskDetails", () => {
  it("hides the description until Details is pressed, and Escape gives the focus back", async () => {
    await mount("Two pieces.");
    expect(trigger().textContent).toBe("Details");
    expect(trigger().getAttribute("aria-label")).toBe("Details of: Order parts");
    expect(document.body.textContent).not.toContain("Two pieces.");
    await click(trigger());
    expect(dialog()?.getAttribute("aria-label")).toBe("Description of: Order parts");
    expect(dialog()?.textContent).toContain("Two pieces.");
    expect(dialog()?.contains(document.activeElement)).toBe(true);
    await escape();
    expect(dialog()).toBeNull();
    expect(document.activeElement).toBe(trigger());
  });

  it("saves trimmed text typed under Add details", async () => {
    const onSave = await mount(null);
    expect(trigger().textContent).toBe("Add details");
    await click(trigger());
    await type("  Four profiles.  ");
    await click(button("Save"));
    expect(onSave).toHaveBeenCalledWith("Four profiles.");
    expect(dialog()).toBeNull();
  });

  it("keeps typed text on Escape, a click outside and the trigger until Cancel", async () => {
    const onSave = await mount("Two pieces.");
    await click(trigger());
    await click(button("Edit"));
    await type("Three pieces.");
    for (const leave of [escape, clickOutside, () => click(trigger())]) {
      await leave();
      expect(textarea().value).toBe("Three pieces.");
      expect(dialog()?.textContent).toContain("not saved");
    }
    await click(button("Cancel"));
    expect(dialog()?.textContent).toContain("Two pieces.");
    expect(onSave).not.toHaveBeenCalled();
  });

  it("closes on a click outside when nothing was typed", async () => {
    await mount("Two pieces.");
    await click(trigger());
    await click(button("Edit"));
    await clickOutside();
    expect(dialog()).toBeNull();
  });

  it("clears the description and keeps the text when saving fails", async () => {
    const onSave = await mount("Two pieces.", true, false);
    await click(trigger());
    await click(button("Clear"));
    expect(onSave).toHaveBeenCalledWith(null);
    expect(dialog()?.textContent).toContain("was not saved");
  });

  it("can be read but not changed while sending", async () => {
    await mount("Two pieces.", false);
    await click(trigger());
    expect(button("Edit").disabled).toBe(true);
    expect(button("Clear").disabled).toBe(true);
    await act(async () => root.unmount());
    root = createRoot(host);
    await mount(null, false);
    expect(trigger().disabled).toBe(true);
  });
});
