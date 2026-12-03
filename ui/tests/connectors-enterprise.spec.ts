import { expect, test } from "@playwright/test";

const MAIN = "/?view=main&backend=mock&rate=0&jobms=80";
const TOKEN = "github_pat_0123456789abcdefghijklmnopqrstuvwxyz";

test.describe("GitHub Enterprise and Discord bot fields", () => {
  test("a GitHub Enterprise token does not reset the github.com connected state", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "GitHub details" }).click();
    await page.getByLabel("GitHub API address").fill("https://ghe.example.com/api/v3");
    await page.getByRole("button", { name: "Save link" }).click();
    await page.getByRole("button", { name: "Switch repository" }).click();
    await expect(page.getByText("GitHub repository link saved.")).toBeVisible();
    await page.getByRole("button", { name: "Close", exact: true }).first().click();

    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("tab", { name: "Connectors" }).click();
    await page.getByRole("button", { name: "Connect account" }).click();
    const connected = page.getByTestId("github-connected");
    await expect(connected).toHaveText("Connected as demo-user", { timeout: 10_000 });

    const enterprise = page.getByRole("form", { name: "GitHub Token (ghe.example.com)" });
    await enterprise.getByLabel("GitHub Token (ghe.example.com)").fill(TOKEN);
    await enterprise.getByRole("button", { name: "Store" }).click();
    await expect(enterprise).toContainText("Token stored");
    await expect(connected).toHaveText("Connected as demo-user");

    await enterprise.getByRole("button", { name: "Clear" }).click();
    await expect(enterprise).toContainText("No token stored");
    await expect(connected).toHaveText("Connected as demo-user");

    // Control: clearing the github.com token itself does end the sign-in.
    const dotcom = page.getByRole("form", { name: "GitHub Token (api.github.com)" });
    await dotcom.getByRole("button", { name: "Clear" }).click();
    await expect(connected).toHaveCount(0);
  });

  test("Discord bot fields are labelled and no label wraps another control", async ({ page }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await page.getByRole("button", { name: "Project settings" }).click();
    const modal = page.getByRole("dialog", { name: /Project Settings/ });
    await modal.getByRole("tab", { name: "Integrations" }).click();
    await modal.getByRole("button", { name: "Discord details" }).click();
    await modal
      .getByRole("radiogroup", { name: "Discord delivery mode" })
      .getByRole("radio", { name: "Bot" })
      .click();

    for (const name of ["Bot token reference", "Server (guild) id", "Channel id"])
      await expect(modal.getByLabel(name)).toBeVisible();
    await expect(
      modal.getByRole("checkbox", { name: "Open one thread per meeting under the summary" }),
    ).toBeVisible();
    await expect(
      modal.getByRole("checkbox", { name: "Edit the summary when a correction is published" }),
    ).toBeVisible();

    const bad = await modal.evaluate((root) => {
      const issues: string[] = [];
      for (const label of root.querySelectorAll("label")) {
        const text = (label.textContent ?? "").trim().slice(0, 40);
        if (label.querySelector("label, button, a, [role='radio'], [role='tab']"))
          issues.push(`interactive element inside label: ${text}`);
        if (label.querySelectorAll("input, select, textarea").length > 1)
          issues.push(`label wraps several fields: ${text}`);
      }
      return issues;
    });
    expect(bad).toEqual([]);
  });
});
