import { expect, test } from "@playwright/test";

function parseRgb(color: string): [number, number, number] {
  const m = color.match(/rgba?\(\s*(\d+),\s*(\d+),\s*(\d+)/);
  if (!m) throw new Error(`Unexpected color format: ${color}`);
  return [Number(m[1]), Number(m[2]), Number(m[3])];
}

function relativeLuminance([r, g, b]: [number, number, number]): number {
  const channel = (v: number) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function contrastRatio(fg: string, bg: string): number {
  const l1 = relativeLuminance(parseRgb(fg));
  const l2 = relativeLuminance(parseRgb(bg));
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

test.describe("UI polish layout regressions", () => {
  test("tall modal scrolls internally inside a 600px window and keeps footer visible", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1000, height: 600 });
    await page.goto("/?window=main&page=project&cycle=NOMAD");
    await page.getByRole("button", { name: "Project settings" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toBeVisible();
    // Switch to Integrations tab and expand GitHub details so content genuinely overflows at 600px.
    await dialog.getByRole("tab", { name: /Integrations/ }).click();
    await dialog.getByRole("button", { name: "GitHub details" }).click();
    await expect(dialog.getByRole("button", { name: "Close" })).toBeVisible();

    const metrics = await dialog.evaluate((el) => {
      const dRect = el.getBoundingClientRect();
      const body = el.querySelector<HTMLElement>(".modal-panel-body")!;
      const bRect = body.getBoundingClientRect();
      const content = el.querySelector<HTMLElement>(".modal-content")!;
      const closeBtn = Array.from(el.querySelectorAll<HTMLElement>("button")).find(
        (b) => b.textContent?.trim() === "Close",
      )!;
      const fRectBefore = closeBtn.getBoundingClientRect();
      content.scrollTop = content.scrollHeight;
      const fRectAfter = closeBtn.getBoundingClientRect();
      return {
        vh: window.innerHeight,
        dialogBottom: dRect.bottom,
        dialogHeight: dRect.height,
        bodyBottom: bRect.bottom,
        footerBottomBefore: fRectBefore.bottom,
        footerBottomAfter: fRectAfter.bottom,
        contentScrollHeight: content.scrollHeight,
        contentClientHeight: content.clientHeight,
        contentOverflowY: getComputedStyle(content).overflowY,
      };
    });

    expect(metrics.contentScrollHeight).toBeGreaterThan(metrics.contentClientHeight);
    expect(metrics.dialogHeight).toBeLessThanOrEqual(metrics.vh);
    expect(metrics.dialogBottom).toBeLessThanOrEqual(metrics.vh);
    expect(metrics.bodyBottom).toBeLessThanOrEqual(metrics.dialogBottom + 1);
    expect(metrics.footerBottomBefore).toBeLessThanOrEqual(metrics.dialogBottom + 1);
    expect(metrics.footerBottomBefore).toBeLessThanOrEqual(metrics.vh);
    expect(metrics.footerBottomAfter).toBeLessThanOrEqual(metrics.vh);
    expect(["auto", "scroll"]).toContain(metrics.contentOverflowY);
  });

  test("schedule date/time header and inputs stay readable with high contrast in dark and light color schemes", async ({
    page,
  }) => {
    await page.goto("/?window=main&page=queue");
    const header = page.locator(".schedule-dt-header").first();
    await expect(header).toBeVisible();
    const input = page.locator(".schedule-dt-input").first();
    await expect(input).toBeVisible();
    const inputColors = await input.evaluate((el) => {
      const style = getComputedStyle(el);
      return { color: style.color, bg: style.backgroundColor, scheme: style.colorScheme };
    });
    expect(inputColors.scheme).toContain("dark");
    expect(contrastRatio(inputColors.color, inputColors.bg)).toBeGreaterThanOrEqual(4.5);

    const darkColors = await header.evaluate((el) => {
      const style = getComputedStyle(el);
      return { color: style.color, bg: style.backgroundColor };
    });
    expect(darkColors.color).toBe("rgb(223, 233, 255)");
    expect(contrastRatio(darkColors.color, darkColors.bg)).toBeGreaterThanOrEqual(4.5);

    // Emulate OS light color scheme: theme tokens remain readable.
    await page.emulateMedia({ colorScheme: "light" });
    const osLightColors = await header.evaluate((el) => {
      const style = getComputedStyle(el);
      return { color: style.color, bg: style.backgroundColor };
    });
    expect(contrastRatio(osLightColors.color, osLightColors.bg)).toBeGreaterThanOrEqual(4.5);

    // Verify the header inherits --text and --panel-2 tokens when a light token palette is applied.
    await page.evaluate(() => {
      document.documentElement.style.setProperty("--text", "#111827");
      document.documentElement.style.setProperty("--panel-2", "#f3f4f6");
    });
    const lightPaletteColors = await header.evaluate((el) => {
      const style = getComputedStyle(el);
      return { color: style.color, bg: style.backgroundColor };
    });
    expect(lightPaletteColors.color).toBe("rgb(17, 24, 39)");
    expect(lightPaletteColors.bg).toBe("rgb(243, 244, 246)");
    expect(contrastRatio(lightPaletteColors.color, lightPaletteColors.bg)).toBeGreaterThanOrEqual(
      4.5,
    );
  });

  test("help popover stays inside narrow viewport and works cleanly inside modals", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 480, height: 640 });
    await page.goto("/?window=main&page=queue");
    const helpBtn = page.getByRole("button", { name: "Help: Temporary GPU overrides" });
    await helpBtn.click();

    const card = page.locator(".help-popover-card");
    await expect(card).toBeVisible();

    const rect = await card.evaluate((el) => {
      const r = el.getBoundingClientRect();
      return {
        parentTag: el.parentElement?.tagName,
        position: getComputedStyle(el).position,
        left: r.left,
        right: r.right,
        top: r.top,
        bottom: r.bottom,
        vw: window.innerWidth,
        vh: window.innerHeight,
      };
    });

    expect(rect.parentTag).toBe("BODY");
    expect(rect.position).toBe("fixed");
    expect(rect.left).toBeGreaterThanOrEqual(0);
    expect(rect.right).toBeLessThanOrEqual(rect.vw);
    expect(rect.top).toBeGreaterThanOrEqual(0);
    expect(rect.bottom).toBeLessThanOrEqual(rect.vh);

    // Inside a modal: popover portals into .modal-backdrop and Escape closes only the popover.
    await page.setViewportSize({ width: 900, height: 640 });
    await page.goto("/?window=main&page=project&cycle=NOMAD");
    await page.getByRole("button", { name: "Project settings" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toBeVisible();

    const modalHelpBtn = dialog.getByRole("button", { name: "Help: Local folder auto-save" });
    await modalHelpBtn.click();
    const modalCard = page.locator(".help-popover-card");
    await expect(modalCard).toBeVisible();
    const inBackdrop = await modalCard.evaluate(
      (el) => el.parentElement?.classList.contains("modal-backdrop") ?? false,
    );
    expect(inBackdrop).toBe(true);

    await page.keyboard.press("Escape");
    await expect(modalCard).toHaveCount(0);
    await expect(dialog).toBeVisible();
  });

  test("first-run wizard and main sidebar scale without horizontal scroll and truncate long paths", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 2000, height: 1100 });
    await page.goto("/?window=main&setup=fresh");
    await expect(page.getByRole("heading", { name: "Welcome", level: 2 })).toBeVisible();

    const layout = await page.evaluate(() => {
      const nav = document.querySelector<HTMLElement>(".setup-nav")!;
      const navBody = document.querySelector<HTMLElement>(".setup-nav > .panel-body")!;
      const outer = document.querySelector<HTMLElement>(".setup-body > .panel")!;
      const inner = document.querySelector<HTMLElement>(".setup-panel")!;
      const oRect = outer.getBoundingClientRect();
      const iRect = inner.getBoundingClientRect();
      return {
        navScrollW: nav.scrollWidth,
        navClientW: nav.clientWidth,
        navBodyScrollW: navBody.scrollWidth,
        navBodyClientW: navBody.clientWidth,
        outerW: oRect.width,
        innerW: iRect.width,
        outerH: oRect.height,
        vh: window.innerHeight,
      };
    });

    expect(layout.navScrollW).toBeLessThanOrEqual(layout.navClientW + 1);
    expect(layout.navBodyScrollW).toBeLessThanOrEqual(layout.navBodyClientW + 1);
    // No empty panel on the right: .setup-panel fills .panel (minus 2px border padding).
    expect(layout.outerW - layout.innerW).toBeLessThanOrEqual(4);
    expect(layout.outerH).toBeGreaterThan(layout.vh * 0.85);

    // Go to llama-server step and check path tooltip, ellipsis CSS, and non-overflowing layout.
    await page.getByRole("button", { name: /llama-server/ }).click();
    const candidate = page.locator(".backend-choice .pick-label").first();
    await expect(candidate).toBeVisible();
    const titleAttr = await candidate.getAttribute("title");
    expect(titleAttr).toContain("llama-server.exe");

    await page.setViewportSize({ width: 640, height: 800 });
    const pathStyles = await page.evaluate(() => {
      const label = document.querySelector<HTMLElement>(".backend-choice .pick-label")!;
      const panel = document.querySelector<HTMLElement>(".setup-panel")!;
      const style = getComputedStyle(label);
      return {
        textOverflow: style.textOverflow,
        overflowX: style.overflowX,
        whiteSpace: style.whiteSpace,
        labelRight: label.getBoundingClientRect().right,
        panelRight: panel.getBoundingClientRect().right,
      };
    });
    expect(pathStyles.textOverflow).toBe("ellipsis");
    expect(pathStyles.overflowX).toBe("hidden");
    expect(pathStyles.whiteSpace).toBe("nowrap");
    expect(pathStyles.labelRight).toBeLessThanOrEqual(pathStyles.panelRight + 1);

    // Verify main app sidebar has no horizontal overflow either.
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.goto("/?window=main&page=projects");
    await page.waitForSelector(".sidebar > .panel-body");
    const mainSidebar = await page.evaluate(() => {
      const nav = document.querySelector<HTMLElement>(".sidebar")!;
      const body = document.querySelector<HTMLElement>(".sidebar > .panel-body")!;
      return {
        navScrollW: nav.scrollWidth,
        navClientW: nav.clientWidth,
        bodyScrollW: body.scrollWidth,
        bodyClientW: body.clientWidth,
      };
    });
    expect(mainSidebar.navScrollW).toBeLessThanOrEqual(mainSidebar.navClientW + 1);
    expect(mainSidebar.bodyScrollW).toBeLessThanOrEqual(mainSidebar.bodyClientW + 1);
  });

  test("connectors spacing, collapsible publishing tab, and project settings rule alignment", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.goto("/?window=main&page=settings&tab=connectors");
    await expect(page.getByTestId("github-permissions")).toBeVisible();
    await expect(page.locator(".secret-list .token-state").first()).toBeVisible();

    // GitHub permissions list does not overlap "Token stored in Windows Credential Manager".
    const githubGap = await page.evaluate(() => {
      const perms = document.querySelector<HTMLElement>('[data-testid="github-permissions"]')!;
      const tokenState = perms.nextElementSibling?.querySelector<HTMLElement>(
        ".token-state",
      ) as HTMLElement;
      return {
        permsBottom: perms.getBoundingClientRect().bottom,
        tokenTop: tokenState.getBoundingClientRect().top,
      };
    });
    expect(githubGap.tokenTop).toBeGreaterThanOrEqual(githubGap.permsBottom + 8);

    // Discord Application ID label, input, and help text are stacked vertically.
    const discordStack = await page.evaluate(() => {
      const box = document.querySelector<HTMLElement>(".discord-invite-box")!;
      const label = box.querySelector<HTMLElement>("label")!;
      const input = label.querySelector<HTMLElement>("input")!;
      const small = label.querySelector<HTMLElement>("small")!;
      return {
        flexDir: getComputedStyle(label).flexDirection,
        labelTop: label.getBoundingClientRect().top,
        inputTop: input.getBoundingClientRect().top,
        inputBottom: input.getBoundingClientRect().bottom,
        smallTop: small.getBoundingClientRect().top,
      };
    });
    expect(discordStack.flexDir).toBe("column");
    expect(discordStack.inputTop).toBeGreaterThan(discordStack.labelTop);
    expect(discordStack.smallTop).toBeGreaterThanOrEqual(discordStack.inputBottom);

    // "When to publish" deep link and collapsed per-project list.
    await page.goto("/?window=main&page=settings&tab=publishing");
    await expect(page.getByRole("tab", { name: "When to publish" })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    await expect(page.getByText("Default for all projects")).toBeVisible();
    const toggle = page.getByRole("button", { name: /Per-project publishing rules/ });
    await expect(toggle).toHaveAttribute("aria-expanded", "false");
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-expanded", "true");

    // Project Settings > Integrations: .rule-choice inside .form stays compact and aligned.
    await page.goto("/?window=main&page=project&cycle=NOMAD");
    await page.getByRole("button", { name: "Project settings" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("tab", { name: /Integrations/ }).click();
    await dialog.getByRole("button", { name: "GitHub details" }).click();
    const formRule = dialog.locator(".form .rule-choice").first();
    await expect(formRule).toBeVisible();

    const ruleLayout = await formRule.evaluate((choice) => {
      const inherit = choice.querySelector<HTMLElement>(".rule-inherit")!;
      const checkbox = inherit.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
      const sw = choice.querySelector<HTMLElement>(".rule-switch")!;
      const cRect = choice.getBoundingClientRect();
      const iRect = inherit.getBoundingClientRect();
      const cbRect = checkbox.getBoundingClientRect();
      const sRect = sw.getBoundingClientRect();
      const cbStyle = getComputedStyle(checkbox);
      return {
        inheritFlexDir: getComputedStyle(inherit).flexDirection,
        inheritLeftOffset: iRect.left - cRect.left,
        verticalGap: sRect.top - iRect.bottom,
        cbWidth: cbRect.width,
        cbPaddingTop: cbStyle.paddingTop,
        cbBorderWidth: cbStyle.borderTopWidth,
      };
    });
    expect(ruleLayout.inheritFlexDir).toBe("row");
    expect(ruleLayout.inheritLeftOffset).toBeLessThan(20);
    expect(ruleLayout.verticalGap).toBeGreaterThanOrEqual(0);
    expect(ruleLayout.verticalGap).toBeLessThan(32);
    expect(ruleLayout.cbWidth).toBeLessThan(24);
    expect(ruleLayout.cbPaddingTop).toBe("0px");
    expect(ruleLayout.cbBorderWidth).toBe("0px");
  });

  test("PublishPanel target rows hug their content without 240px empty gaps and section headings align with //", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    await page.goto("/?view=main&backend=mock&rate=0&jobms=80&page=draft&meeting=m5");
    const panel = page.getByRole("region", { name: "Publishing" });
    await expect(panel).toBeVisible();

    const inheritHeights = await panel
      .locator(".target-row .rule-choice .rule-inherit")
      .evaluateAll((els) => els.map((el) => el.getBoundingClientRect().height));
    expect(inheritHeights.length).toBeGreaterThanOrEqual(2);
    for (const h of inheritHeights) {
      expect(h).toBeGreaterThan(0);
      expect(h).toBeLessThan(90);
    }

    for (const view of ["settings", "record", "projects"]) {
      await page.goto(`/?window=main&backend=mock&page=${view}`);
      const glitch = page.locator(".page-head h2 .glitch").first();
      await expect(glitch).toBeVisible();
      const metrics = await glitch.evaluate((el) => {
        const h2 = el.closest("h2")!;
        const gRect = el.getBoundingClientRect();
        const hRect = h2.getBoundingClientRect();
        const style = getComputedStyle(el);
        return {
          overflowX: style.overflowX,
          overflowY: style.overflowY,
          verticalAlign: style.verticalAlign,
          topDelta: Math.abs(gRect.top - hRect.top),
        };
      });
      expect(metrics.overflowX).toBe("clip");
      expect(metrics.overflowY).toBe("clip");
      expect(metrics.verticalAlign).toBe("baseline");
      expect(metrics.topDelta).toBeLessThanOrEqual(4);
    }
  });
});
