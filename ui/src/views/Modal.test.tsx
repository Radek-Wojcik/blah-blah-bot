import { act, useState } from "react";
import { flushSync } from "react-dom";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Modal } from "./Modal";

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

function dialogOf(): HTMLElement {
  return document.querySelector('[role="dialog"]') as HTMLElement;
}

describe("Modal", () => {
  it("moves focus into the dialog and gives it back to the opener when closed", async () => {
    const opener = document.createElement("button");
    opener.textContent = "Open";
    document.body.append(opener);
    opener.focus();

    await act(async () => {
      root.render(
        <Modal title="Confirm" onClose={() => {}}>
          <button type="button">Yes</button>
        </Modal>,
      );
    });
    expect(document.activeElement?.textContent).toBe("Yes");

    await act(async () => {
      root.render(<div />);
    });
    expect(document.activeElement).toBe(opener);
    opener.remove();
  });

  it("closes on Escape and names the dialog by its heading", async () => {
    const onClose = vi.fn();
    await act(async () => {
      root.render(
        <Modal title="Force process" onClose={onClose}>
          <p>Body</p>
        </Modal>,
      );
    });
    const heading = document.querySelector("h3")!;
    expect(heading.id).toBe(dialogOf().getAttribute("aria-labelledby"));

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("keeps Tab inside the dialog, wrapping from the last control to the first", async () => {
    await act(async () => {
      root.render(
        <Modal title="Edit" onClose={() => {}}>
          <input aria-label="First" />
          <button type="button">Last</button>
        </Modal>,
      );
    });
    const first = document.querySelector<HTMLInputElement>("input")!;
    const last = dialogOf().querySelector<HTMLButtonElement>("button:not(.modal-close)")!;
    last.focus();

    const tab = new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true });
    await act(async () => {
      dialogOf().dispatchEvent(tab);
    });
    expect(tab.defaultPrevented).toBe(true);
    // The close button is the first stop of the dialog, then the content and the controls.
    expect(document.activeElement).toBe(document.querySelector(".modal-close"));
    expect(first).not.toBeNull();
  });

  it("makes the scrollable content reachable by keyboard and keeps the footer", async () => {
    await act(async () => {
      root.render(
        <Modal title="Long" onClose={() => {}} footer={<button type="button">Save</button>}>
          <p>Long text</p>
        </Modal>,
      );
    });
    const content = document.querySelector<HTMLElement>(".modal-content")!;
    expect(content.tabIndex).toBe(0);
    expect(content.getAttribute("aria-label")).toBe("Long content");
    expect(document.querySelector(".modal-footer")?.textContent).toContain("Save");
  });

  it("renders into the document body, outside the element that declares it", async () => {
    await act(async () => {
      root.render(
        <Modal title="Outside" onClose={() => {}}>
          <p>Body</p>
        </Modal>,
      );
    });
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    expect(dialogOf().parentElement?.parentElement).toBe(document.body);
  });

  it("closes from the header button, which is not the first focus", async () => {
    const onClose = vi.fn();
    await act(async () => {
      root.render(
        <Modal title="Items" onClose={onClose}>
          <input aria-label="Search" />
        </Modal>,
      );
    });
    expect(document.activeElement?.getAttribute("aria-label")).toBe("Search");
    const close = dialogOf().querySelector<HTMLButtonElement>('[aria-label="Close window"]')!;
    expect(close.closest(".modal-content")).toBeNull();
    await act(async () => close.click());
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("attaches the Escape listener once and calls the latest onClose", async () => {
    const add = vi.spyOn(window, "addEventListener");
    const first = vi.fn();
    const second = vi.fn();
    for (const onClose of [first, second]) {
      await act(async () => {
        root.render(
          <Modal title="Again" onClose={onClose}>
            <p>Body</p>
          </Modal>,
        );
      });
    }
    expect(add.mock.calls.filter(([type]) => type === "keydown")).toHaveLength(1);
    add.mockRestore();
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(first).not.toHaveBeenCalled();
    expect(second).toHaveBeenCalledTimes(1);
  });

  it("lets only the topmost dialog react to Escape, one per key press", async () => {
    const lower = vi.fn();
    const upper = vi.fn();
    function Stack() {
      const [open, setOpen] = useState(false);
      const [upperOpen, setUpperOpen] = useState(true);
      return (
        <>
          <Modal title="Lower" onClose={lower}>
            <button type="button" className="open-upper" onClick={() => setOpen(true)}>
              Open
            </button>
          </Modal>
          {open && upperOpen && (
            <Modal
              title="Upper"
              onClose={() => {
                upper();
                flushSync(() => setUpperOpen(false));
              }}
            >
              <p>Body</p>
            </Modal>
          )}
        </>
      );
    }
    await act(async () => root.render(<Stack />));
    await act(async () => document.querySelector<HTMLButtonElement>(".open-upper")!.click());
    const escape = () =>
      act(async () => {
        window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
      });

    await escape();
    expect(upper).toHaveBeenCalledTimes(1);
    expect(lower).not.toHaveBeenCalled();
    await escape();
    expect(lower).toHaveBeenCalledTimes(1);
  });
});
