// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { ProjectSettingsModal } from "./ProjectSettingsModal";
import { TemplateEditor } from "./TemplateEditor";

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

function findButton(text: string, container: ParentNode = document.body): HTMLButtonElement {
  const btn = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent?.trim() === text,
  );
  if (!btn) throw new Error(`Button not found: ${text}`);
  return btn;
}

describe("P8 publishing and settings polish", () => {
  it("B-18: Details opens independently of the enable checkbox for GitHub, Discord, and Notion", async () => {
    const backend = createMockBackend();
    const baseGetCycle = backend.getCycle.bind(backend);
    vi.spyOn(backend, "getCycle").mockImplementation(async (id) => {
      const details = await baseGetCycle(id);
      return {
        ...details,
        cycle: {
          ...details.cycle,
          targets: {
            github: null,
            discord: null,
            notion: null,
          },
        },
      };
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ProjectSettingsModal cycleId="NOMAD" onClose={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      findButton("Integrations").click();
    });
    await flush();

    const targets = [
      {
        label: "GitHub details",
        disabledPattern: /GitHub repository of team-cycles[\s\S]*Save link/,
      },
      { label: "Discord details", disabledPattern: /disabled/i },
      { label: "Notion details", disabledPattern: /disabled/i },
    ];

    for (const target of targets) {
      const btn = document.body.querySelector<HTMLButtonElement>(
        `button[aria-label="${target.label}"]`,
      )!;
      expect(btn).not.toBeNull();
      expect(btn.getAttribute("aria-expanded")).toBe("false");
      expect(btn.textContent?.trim()).toBe("Details");

      await act(async () => {
        btn.click();
      });
      await flush(2);

      // Clicking Details opens the panel immediately without requiring the checkbox to be ticked.
      expect(btn.getAttribute("aria-expanded")).toBe("true");
      expect(btn.textContent?.trim()).toBe("Hide");

      const fieldset = btn.closest("fieldset")!;
      expect(fieldset.textContent).toMatch(target.disabledPattern);

      // Clicking Hide collapses it back.
      await act(async () => {
        btn.click();
      });
      await flush(2);
      expect(btn.getAttribute("aria-expanded")).toBe("false");
      expect(btn.textContent?.trim()).toBe("Details");
    }
  });

  it("B-19: TemplateEditor provides HelpPopover explanations and field placeholders/hints", async () => {
    const backend = createMockBackend();
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TemplateEditor cycleId="NOMAD" templates={[]} onChanged={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const nameInput = host.querySelector<HTMLInputElement>('input[placeholder="weekly"]')!;
    await setInputValue(nameInput, "standup");
    await act(async () => {
      findButton("New template", host).click();
    });
    await flush();

    // Help popovers are present for the template editor, sections, and body.
    const sectionsHelp = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Help: Template sections"]',
    );
    const bodyHelp = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Help: Template body"]',
    );
    expect(sectionsHelp).not.toBeNull();
    expect(bodyHelp).not.toBeNull();

    // Opening sections help explains Id, Title, and What belongs in it.
    await act(async () => {
      sectionsHelp!.click();
    });
    await flush(2);
    const sectionsCard = document.body.querySelector<HTMLElement>(".help-popover-card");
    expect(sectionsCard).not.toBeNull();
    expect(sectionsCard!.textContent).toMatch(/Id/i);
    expect(sectionsCard!.textContent).toMatch(/Title/i);
    expect(sectionsCard!.textContent).toMatch(/What belongs in it/i);

    // Close sections help and open body help.
    await act(async () => {
      sectionsHelp!.click();
      bodyHelp!.click();
    });
    await flush(2);
    const bodyCard = document.body.querySelector<HTMLElement>(".help-popover-card");
    expect(bodyCard).not.toBeNull();
    expect(bodyCard!.textContent).toMatch(/placeholder/i);

    // Adding a section shows helpful placeholders on its inputs.
    await act(async () => {
      findButton("Add section", host).click();
    });
    await flush(2);
    const idInput = host.querySelector<HTMLInputElement>('input[aria-label="Section 1 id"]')!;
    const titleInput = host.querySelector<HTMLInputElement>('input[aria-label="Section 1 title"]')!;
    const descInput = host.querySelector<HTMLInputElement>(
      'input[aria-label="Section 1 description"]',
    )!;
    expect(idInput.placeholder.trim().length).toBeGreaterThan(0);
    expect(titleInput.placeholder.trim().length).toBeGreaterThan(0);
    expect(descInput.placeholder.trim().length).toBeGreaterThan(0);

    const bodyTextarea = host.querySelector<HTMLTextAreaElement>(
      'textarea[aria-label="Template body"]',
    )!;
    expect(bodyTextarea.placeholder.trim().length).toBeGreaterThan(0);
  });

  it("B-23 & B-16: styles.css prevents 240px vertical flex stretch in PublishPanel and aligns page-head h2 glitch text on baseline", () => {
    const css = readFileSync(resolve(import.meta.dirname, "../styles.css"), "utf8");
    expect(css).toMatch(
      /\.target-row\s+\.rule-choice\s+\.rule-inherit[\s\S]*?flex:\s*0\s+0\s+auto/i,
    );
    expect(css).toMatch(/\.page-head\s+h2\s+\.glitch[\s\S]*?overflow:\s*clip/i);
  });
});
