// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { ProjectSettingsModal } from "./ProjectSettingsModal";
import { renderTemplatePreview, TemplateEditor } from "./TemplateEditor";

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
        expectedPattern: /GitHub repository of team-cycles[\s\S]*Save link/,
      },
      {
        label: "Discord details",
        expectedPattern: /Delivery mode[\s\S]*Webhook credential reference/,
      },
      {
        label: "Notion details",
        expectedPattern: /Integration token reference[\s\S]*Database ID/i,
      },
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

      // Clicking Details opens the editable fields immediately without requiring the checkbox to be ticked.
      expect(btn.getAttribute("aria-expanded")).toBe("true");
      expect(btn.textContent?.trim()).toBe("Hide");

      const fieldset = btn.closest("fieldset")!;
      expect(fieldset.textContent).toMatch(target.expectedPattern);

      // Clicking Hide collapses it back.
      await act(async () => {
        btn.click();
      });
      await flush(2);
      expect(btn.getAttribute("aria-expanded")).toBe("false");
      expect(btn.textContent?.trim()).toBe("Details");
    }

    // BUG-8: filling Discord fields while checkbox is unticked keeps publishing off and saves the data.
    const saveSpy = vi.spyOn(backend, "saveCycle");
    const discordDetailsBtn = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="Discord details"]',
    )!;
    await act(async () => {
      discordDetailsBtn.click();
    });
    await flush(2);

    const discordFieldset = discordDetailsBtn.closest("fieldset")!;
    const discordCheckbox =
      discordFieldset.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(discordCheckbox.checked).toBe(false);

    const webhookInput = discordFieldset.querySelector<HTMLInputElement>(
      'input[placeholder="cred:discord/nomad"]',
    )!;
    expect(webhookInput).not.toBeNull();
    await setInputValue(webhookInput, "cred:discord/custom-channel");
    // Still unchecked (publishing off), yet editable and saveable.
    expect(discordCheckbox.checked).toBe(false);

    await act(async () => {
      findButton("Save project settings").click();
    });
    await flush();
    expect(saveSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        targets: expect.objectContaining({
          discord: expect.objectContaining({
            webhook: "cred:discord/custom-channel",
            publish: "off",
          }),
        }),
      }),
    );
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

    // BUG-9: inline descriptions with concrete examples are visible on section fields and body.
    expect(host.textContent).toContain("Example: blockers");
    expect(host.textContent).toContain("Example: Blockers");
    expect(host.textContent).toContain("Available placeholders (click to insert)");

    // Custom section Id dynamically appears as a click-to-insert placeholder button.
    await setInputValue(idInput, "risks");
    await setInputValue(titleInput, "Key Risks");
    await setInputValue(descInput, "Delivery risks and owners");
    const customInsertBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label^="Insert {section:risks}"]',
    );
    expect(customInsertBtn).not.toBeNull();

    // Clicking a placeholder button inserts it into the body and updates the live preview.
    await act(async () => {
      customInsertBtn!.click();
    });
    await flush(2);
    expect(bodyTextarea.value).toContain("{section:risks}");

    const preview = host.querySelector<HTMLElement>('section[aria-label="Live preview"]')!;
    expect(preview).not.toBeNull();
    expect(preview.textContent).toContain("Weekly Product Sync");
    expect(preview.textContent).toContain("## Key Risks");
    expect(preview.textContent).toContain("Delivery risks and owners");

    // Pure preview renderer handles literal braces and custom sections cleanly.
    const rendered = renderTemplatePreview({
      name: "t",
      sections: [{ id: "risks", title: "Risks", description: "Launch blockers" }],
      body: "# {title} {{literal}}\n{section:risks}",
    });
    expect(rendered).toContain("# Weekly Product Sync {literal}");
    expect(rendered).toContain("## Risks");
    expect(rendered).toContain("Launch blockers");
  });

  it("BUG-15: separates template title/badge and Sections headings into flex-wrap rows so help icons do not overlap", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <TemplateEditor cycleId="NOMAD" templates={[]} onChanged={vi.fn()} />
        </BackendProvider>,
      );
    });
    await flush();

    const newName = host.querySelector<HTMLInputElement>('input[placeholder="weekly"]')!;
    await setInputValue(newName, "weekly");
    await act(async () => {
      findButton("New template", host).click();
    });
    await flush();

    const headingRows = Array.from(
      host.querySelectorAll<HTMLElement>(".template-edit > .template-heading-row"),
    );
    expect(headingRows).toHaveLength(2);
    expect(headingRows[0].textContent).toContain("Not saved yet");
    expect(headingRows[0].querySelector(".help-popover-btn")).not.toBeNull();
    expect(headingRows[1].textContent).toContain("Sections (front matter)");
    expect(headingRows[1].querySelector(".help-popover-btn")).not.toBeNull();

    const css = readFileSync(resolve(import.meta.dirname, "../styles.css"), "utf8");
    const templateEditBlock = css.match(/\.template-edit\s*\{([^}]*)\}/i);
    expect(templateEditBlock).not.toBeNull();
    expect(templateEditBlock![1]).toMatch(/display:\s*flex/i);
    expect(templateEditBlock![1]).toMatch(/flex-direction:\s*column/i);

    const headingRowBlock = css.match(/\.template-heading-row\s*\{([^}]*)\}/i);
    expect(headingRowBlock).not.toBeNull();
    expect(headingRowBlock![1]).toMatch(/display:\s*flex/i);
    expect(headingRowBlock![1]).toMatch(/flex-wrap:\s*wrap/i);
    expect(headingRowBlock![1]).toMatch(/gap:\s*8px/i);
  });

  it("B-23 & B-16: styles.css prevents 240px vertical flex stretch in PublishPanel and aligns page-head h2 glitch text on baseline", () => {
    const css = readFileSync(resolve(import.meta.dirname, "../styles.css"), "utf8");
    const inheritBlock = css.match(
      /\.target-row\s+\.rule-choice\s+\.rule-inherit[^{]*\{([^}]*)\}/i,
    );
    expect(inheritBlock).not.toBeNull();
    expect(inheritBlock![1]).toMatch(/flex:\s*0\s+0\s+auto/i);

    const glitchBlock = css.match(/\.page-head\s+h2\s+\.glitch\s*\{([^}]*)\}/i);
    expect(glitchBlock).not.toBeNull();
    expect(glitchBlock![1]).toMatch(/overflow:\s*clip/i);
  });
});
