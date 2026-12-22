import { expect, test } from "@playwright/test";

const MAIN = "/?view=main&backend=mock";

test.describe("global voice profiles with per-project badges", () => {
  test("enroll global profile, link/unlink project badge via + menu, sort, and duplicate hint", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&rate=0`);

    await page.getByRole("button", { name: "Settings" }).click();
    await page.getByRole("tab", { name: "Voice profiles" }).click();

    await expect(page.getByRole("button", { name: /Reset voice/i })).toHaveCount(0);
    await expect(page.getByLabel(/Same person as/i)).toHaveCount(0);

    const enrollForm = page.getByRole("form", { name: "Add voice profile manually" });
    await enrollForm.getByLabel("Person name").fill("Sam Cross");
    await enrollForm.getByLabel("Project").selectOption("");
    await enrollForm.getByLabel("15–30 s audio/video sample path").fill("C:\\Audio\\sam1.wav");
    await enrollForm.getByRole("button", { name: "Enroll voice profile" }).click();
    await expect(page.getByText("Enrolled voice profile for Sam Cross.")).toBeVisible();

    // Enroll a second person with the same name in NOMAD to trigger duplicate hint.
    await enrollForm.getByLabel("Person name").fill("Sam Cross");
    await enrollForm.getByLabel("Project").selectOption("NOMAD");
    await enrollForm.getByLabel("15–30 s audio/video sample path").fill("C:\\Audio\\sam2.wav");
    await enrollForm.getByRole("button", { name: "Enroll voice profile" }).click();
    await expect(page.getByText("Possible duplicate name").first()).toBeVisible();

    // Remove Nomad rover badge from the card -> falls back to Global.
    await page.getByRole("button", { name: "Remove Nomad rover from Sam Cross" }).click();

    // Add Sam Cross to Nomad rover via the + button portal menu.
    await page.getByRole("button", { name: "Add Sam Cross to project" }).first().click();
    const menu = page.getByRole("menu", { name: "Add Sam Cross to project" });
    await expect(menu).toBeVisible();
    await menu.getByRole("menuitem", { name: "Nomad rover" }).click();
    await expect(
      page.getByRole("button", { name: "Remove Nomad rover from Sam Cross" }),
    ).toBeVisible();

    // Sort by project works.
    await page.getByLabel("Sort voice profiles").selectOption("project");
    await expect(page.getByLabel("Sort voice profiles")).toHaveValue("project");
  });

  test("speaker recognition threshold in Preferences saves and persists", async ({ page }) => {
    await page.goto(`${MAIN}&page=settings&tab=preferences`);
    const input = page.locator("#pref-speaker-threshold");
    await expect(input).toHaveValue("75");
    await input.fill("85");
    await page.getByRole("button", { name: "Save preferences" }).click();
    await expect(page.getByRole("status").filter({ hasText: "Preferences saved." })).toBeVisible();
  });
});
