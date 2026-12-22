import { type Page, expect, test } from "@playwright/test";

// `jobms=40` makes the simulated downloads and the environment preparation take a moment only.
const url = (setup: string, jobms = 40) =>
  `/?view=main&backend=mock&rate=0&jobms=${jobms}&setup=${setup}`;

const steps = (page: Page) => page.getByRole("navigation", { name: "Setup steps" });
// The heading carries a decorative "// " before its text, which the accessible name includes.
const title = (page: Page, name: string) =>
  page.getByRole("heading", { level: 2, name: new RegExp(`${name}$`) });
const next = (page: Page) => page.getByRole("button", { name: "Next", exact: true }).click();
const goTo = (page: Page, step: RegExp) => steps(page).getByRole("button", { name: step }).click();

async function leaveSetup(page: Page) {
  await page.getByRole("button", { name: "Leave setup" }).click();
  await expect(page.getByRole("heading", { name: "Projects", level: 2 })).toBeVisible();
}

test.describe("first-run wizard on the mock backend", () => {
  test("a fresh installation goes through every step to a ready setup", async ({ page }) => {
    await page.goto(url("fresh"));
    await expect(title(page, "Welcome")).toBeVisible();
    await expect(
      page.getByText(
        "This takes 10-30 minutes and needs about 8 GB of free space. Keep the PC on.",
      ),
    ).toBeVisible();
    await next(page);

    // Processing environment, with progress.
    await expect(title(page, "Processing environment")).toBeVisible();
    await page.getByRole("button", { name: "Prepare environment" }).click();
    await expect(
      page.getByRole("progressbar", { name: "Preparing the environment" }),
    ).toBeVisible();
    await expect(page.getByText("The processing environment is ready.")).toBeVisible();
    await next(page);

    // Speech models and the token.
    await expect(title(page, "Speech models")).toBeVisible();
    await page.getByRole("button", { name: /^Download Whisper turbo/ }).click();
    await expect(
      page.getByRole("progressbar", { name: /^Download of Whisper turbo/ }),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: /^Download Speaker/ })).toBeDisabled();
    await page.getByLabel("Hugging Face token").fill("hf_demo_token_for_the_test");
    await page.getByRole("button", { name: "Store token" }).click();
    await expect(page.getByText("A token is stored")).toBeVisible();
    await expect(page.getByLabel("Hugging Face token")).toHaveValue("");
    const speaker = page.getByRole("button", { name: /^Download Speaker/ });
    await expect(speaker).toBeEnabled();
    await expect(page.getByText("Downloaded", { exact: true })).toBeVisible();
    await speaker.click();
    await expect(page.getByText("Downloaded", { exact: true })).toHaveCount(2);
    await next(page);

    // llama-server: detected, then chosen.
    await expect(title(page, "llama-server")).toBeVisible();
    await expect(page.getByText("llama-server was not found on this computer.")).toBeVisible();
    await page.getByRole("radio", { name: /llama-server\.exe/ }).check();
    await page.getByRole("button", { name: "Use this llama-server" }).click();
    await expect(page.getByText(/^In use:/)).toBeVisible();
    await next(page);

    // Language model: scan, choose, validate.
    await expect(title(page, "Language model")).toBeVisible();
    await page.getByRole("button", { name: "Find model files" }).click();
    await page.getByRole("radio", { name: /gemma-4-12b/ }).check();
    await page.getByRole("button", { name: "Use this model" }).click();
    await expect(page.getByText("A language model is chosen.")).toBeVisible();
    await next(page);

    // Screenshot analysis: download the vision model.
    await expect(title(page, "Screenshot analysis")).toBeVisible();
    await page.getByRole("button", { name: /^Download Screenshot descriptions/ }).click();
    await expect(page.getByText("The screenshot model is downloaded.")).toBeVisible();
    await next(page);

    // Summary: all seven items ready, step 7 of 7, then Finish enters the main window.
    await expect(title(page, "Summary")).toBeVisible();
    await expect(page.getByText(/step 7 of 7/i)).toBeVisible();
    await expect(page.getByRole("button", { name: /First project/ })).toHaveCount(0);
    const items = page.getByRole("list", { name: "Readiness" }).getByRole("listitem");
    await expect(items).toHaveCount(7);
    await expect(items.getByText("Ready", { exact: true })).toHaveCount(7);
    await expect(page.getByText("Everything needed is ready.")).toBeVisible();
    await page.getByRole("button", { name: "Finish", exact: true }).click();
    await expect(page.getByRole("heading", { name: "Projects", level: 2 })).toBeVisible();
    await expect(page.getByText(/Setup is incomplete/)).toHaveCount(0);
  });

  test("a missing vision model can be skipped, and the setup is ready then", async ({ page }) => {
    await page.goto(url("no-vision"));
    await goTo(page, /Screenshot analysis/);
    await expect(
      page.getByText(/The screenshot model is not downloaded\. Download it/),
    ).toBeVisible();
    await page.getByRole("button", { name: "Skip screenshot analysis" }).click();
    await expect(page.getByText("Screenshot analysis is off.")).toBeVisible();
    await next(page);
    await expect(page.getByText("Everything needed is ready.")).toBeVisible();
    await expect(
      page.getByRole("list", { name: "Readiness" }).getByText("Skipped", { exact: true }),
    ).toHaveCount(1);
    await page.getByRole("button", { name: "Finish", exact: true }).click();
    await expect(page.getByRole("heading", { name: "Projects", level: 2 })).toBeVisible();
    await expect(page.getByText(/Setup is incomplete/)).toHaveCount(0);
  });

  test("a missing llama-server is explained, and a wrong path is refused with the reason", async ({
    page,
  }) => {
    await page.goto(url("no-llama"));
    await goTo(page, /llama-server/);
    await expect(page.getByText("llama-server was not found on this computer.")).toBeVisible();
    await expect(page.getByText(/Install llama\.cpp, then detect it in the setup\./)).toBeVisible();
    await expect(page.getByText(/None found\./)).toBeVisible();

    const field = page.getByLabel("Path of llama-server.exe");
    const use = page.getByRole("button", { name: "Use this llama-server" });
    await field.fill("C:\\nowhere\\llama-server.exe");
    await use.click();
    await expect(page.getByRole("alert")).toContainText("No file exists at C:\\nowhere");
    await field.fill("C:\\Tools\\other.exe");
    await use.click();
    await expect(page.getByRole("alert")).toContainText("llama-server.exe is expected");

    // The summary still lists it, with a way back to the fix.
    await goTo(page, /Summary/);
    await expect(page.getByRole("button", { name: "Finish anyway" })).toBeVisible();
    await page.getByRole("button", { name: "Fix llama-server" }).click();
    await expect(title(page, "llama-server")).toBeVisible();
  });

  test("without a language model the user can skip reports and sees what that means", async ({
    page,
  }) => {
    await page.goto(url("fresh"));
    await goTo(page, /Language model/);
    await expect(page.getByText(/No language model was chosen/)).toBeVisible();
    await page.getByRole("button", { name: "Skip reports for now" }).click();
    await expect(
      page.getByText(/Meetings are transcribed, but no report is written\./),
    ).toBeVisible();
    await page.getByRole("button", { name: "Turn reports on" }).click();
    await expect(page.getByText(/no report is written/)).toHaveCount(0);
    // A model file that is not a .gguf is refused with the reason.
    await page.getByLabel("Path of the model file").fill("D:\\Models\\notes.txt");
    await page.getByRole("button", { name: "Use this model" }).click();
    await expect(page.getByRole("alert")).toContainText("A .gguf file is expected");
  });

  test("a failed download shows the reason and a retry that finishes it", async ({ page }) => {
    await page.goto(url("download-fails"));
    await goTo(page, /Speech models/);
    await page.getByRole("button", { name: /^Download Whisper turbo/ }).click();
    await expect(page.getByRole("alert")).toContainText("Download failed:");
    await page.getByRole("button", { name: /^Retry download of Whisper turbo/ }).click();
    await expect(
      page.getByRole("progressbar", { name: /^Download of Whisper turbo/ }),
    ).toBeVisible();
    await expect(page.getByText("Downloaded", { exact: true })).toBeVisible();
    await expect(page.getByText(/Download failed/)).toHaveCount(0);
  });

  test("the token field is masked, emptied after storing, and the token never shows", async ({
    page,
  }) => {
    const secret = "hf_masked_token_value_0123456789";
    await page.goto(url("fresh"));
    await goTo(page, /Speech models/);
    const field = page.getByLabel("Hugging Face token");
    await expect(field).toHaveAttribute("type", "password");
    await expect(field).toHaveAttribute("autocomplete", "off");
    await expect(field).toHaveValue("");
    await expect(page.getByRole("button", { name: "Store token" })).toBeDisabled();
    await field.fill(secret);
    await expect(field).toHaveAttribute("type", "password");
    await page.getByRole("button", { name: "Store token" }).click();
    await expect(page.getByText("A token is stored")).toBeVisible();
    await expect(field).toHaveValue("");
    await expect(page.getByText("Clear token")).toBeVisible();
    expect(await page.content()).not.toContain(secret);
    expect(await page.evaluate(() => document.body.innerText)).not.toContain(secret);
    // It is also kept out of the browser storage.
    expect(
      await page.evaluate(
        () => JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage }),
      ),
    ).not.toContain(secret);
  });

  test("processing with an incomplete setup opens the step that fixes it", async ({ page }) => {
    await page.goto(url("no-vision"));
    await leaveSetup(page);
    await expect(page.getByText(/Setup is incomplete: Screenshot analysis/)).toBeVisible();

    await page
      .getByRole("button", { name: "Process", exact: true })
      .and(page.locator(":enabled"))
      .first()
      .click();
    await expect(title(page, "Screenshot analysis")).toBeVisible();
    await expect(page.getByRole("alert").first()).toContainText(
      "Processing could not start: The screenshot model is not downloaded.",
    );
  });

  test("the banner opens the setup, and Settings can run it again", async ({ page }) => {
    await page.goto(url("no-llama"));
    await leaveSetup(page);
    await page.getByRole("button", { name: "Open setup" }).click();
    await expect(title(page, "llama-server")).toBeVisible();
    await leaveSetup(page);

    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("tab", { name: "Processing" }).click();
    await page.getByRole("button", { name: "Run setup again" }).click();
    await expect(title(page, "Welcome")).toBeVisible();
  });

  test("the keep the PC on time and disk space note is visible", async ({ page }) => {
    const note = "This takes 10-30 minutes and needs about 8 GB of free space. Keep the PC on.";
    await page.goto(url("fresh"));
    await expect(title(page, "Welcome")).toBeVisible();
    await expect(page.getByText(note)).toBeVisible();
    await next(page);
    await expect(title(page, "Processing environment")).toBeVisible();
    await expect(page.getByText(note)).toBeVisible();
  });

  test("setup progress rows appear and update for environment and llama-server", async ({
    page,
  }) => {
    await page.goto(url("fresh", 400));
    await goTo(page, /Processing environment/);
    // Record every progress text and bar value the environment task shows. Stages are on screen
    // for a few hundred milliseconds only, so polling the DOM could miss one.
    await page.evaluate(() => {
      const seen: string[] = [];
      (window as unknown as { __setupSeen: string[] }).__setupSeen = seen;
      const record = () => {
        const text = document.querySelector('[data-setup-task="uv-sync"] .setup-progress-text');
        const bar = document
          .querySelector('[data-setup-task="uv-sync"] [role="progressbar"]')
          ?.getAttribute("aria-valuenow");
        if (text?.textContent) {
          const entry = `${text.textContent}|${bar ?? "none"}`;
          if (seen[seen.length - 1] !== entry) seen.push(entry);
        }
      };
      new MutationObserver(record).observe(document.body, {
        subtree: true,
        childList: true,
        characterData: true,
        attributes: true,
      });
    });
    await page.getByRole("button", { name: "Prepare environment" }).click();
    const envBar = page.getByRole("progressbar", { name: "Preparing the environment" });
    await expect(envBar).toBeVisible();
    await expect(page.getByText("The processing environment is ready.")).toBeVisible();
    const seen = await page.evaluate(
      () => (window as unknown as { __setupSeen: string[] }).__setupSeen,
    );
    expect(seen).toContain("Downloading packages 25% (10/40): torch 2.4 GB · 4s|25");
    expect(seen).toContain("Installing packages 85% (30/40): torch · 12s|85");
    expect(seen.findIndex((e) => e.startsWith("Downloading packages"))).toBeLessThan(
      seen.findIndex((e) => e.startsWith("Installing packages")),
    );

    await goTo(page, /llama-server/);
    await page.getByRole("button", { name: "Download llama-server" }).click();
    const llamaBar = page.getByRole("progressbar", { name: "Downloading llama-server" });
    await expect(llamaBar).toBeVisible();
    await expect(page.getByText(/\d+% \(\d+ MB \/ 200 MB\)/)).toBeVisible();
    await expect(llamaBar).toHaveAttribute("aria-valuenow", /\d+/);
    await expect(page.getByText(/^In use:/)).toBeVisible();
  });

  test("cancelling a running setup task shows the cancelled state and Retry", async ({ page }) => {
    await page.goto(url("fresh", 1600));
    await goTo(page, /Processing environment/);
    await page.getByRole("button", { name: "Prepare environment" }).click();
    const cancel = page.getByRole("button", { name: "Cancel" });
    await expect(cancel).toBeVisible();
    await cancel.click();
    await expect(page.getByText(/Cancelled\./)).toBeVisible();
    await expect(page.getByRole("progressbar", { name: "Preparing the environment" })).toHaveCount(
      0,
    );
    const retry = page.getByRole("button", { name: "Retry" });
    await expect(retry).toBeVisible();
    await retry.click();
    await expect(
      page.getByRole("progressbar", { name: "Preparing the environment" }),
    ).toBeVisible();
  });

  test("offline failure shows the plain offline message and Retry finishes the task", async ({
    page,
  }) => {
    await page.goto(url("setup-offline", 40));
    await goTo(page, /Processing environment/);
    await page.getByRole("button", { name: "Prepare environment" }).click();
    await expect(page.getByRole("alert")).toContainText(
      "No internet connection. Connect and press Retry; the download continues where it stopped.",
    );
    const retry = page.getByRole("button", { name: "Retry" });
    await expect(retry).toBeVisible();
    await retry.click();
    await expect(page.getByText("The processing environment is ready.")).toBeVisible();
  });

  test("cancelling a speech model download shows one progress bar and Retry", async ({ page }) => {
    await page.goto(url("fresh", 1600));
    await goTo(page, /Speech models/);
    await page.getByRole("button", { name: /^Download Whisper turbo/ }).click();
    await expect(page.getByRole("progressbar")).toHaveCount(1);
    const cancel = page.getByRole("button", { name: /^Cancel download of Whisper turbo/ });
    await expect(cancel).toBeVisible();
    await cancel.click();
    await expect(page.getByText(/Cancelled\. Press Retry to continue/)).toBeVisible();
    await expect(page.getByRole("progressbar")).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: /^Retry download of Whisper turbo/ }),
    ).toBeVisible();
  });

  test("returning to the wizard mid-download keeps the running state", async ({ page }) => {
    await page.goto(url("fresh", 2400));
    await goTo(page, /llama-server/);
    await page.getByRole("button", { name: "Download llama-server" }).click();
    await expect(page.getByRole("progressbar", { name: "Downloading llama-server" })).toBeVisible();
    await leaveSetup(page);

    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("tab", { name: "Processing" }).click();
    await page.getByRole("button", { name: "Run setup again" }).click();
    await goTo(page, /llama-server/);
    await expect(page.getByRole("progressbar", { name: "Downloading llama-server" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Cancel" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Download llama-server" })).toHaveCount(0);
  });

  test("legacy venv notice is shown and can be dismissed", async ({ page }) => {
    await page.goto(url("legacy-venv"));
    const notice = page.getByText(
      "You can safely delete the old folder at C:\\Users\\demo\\AppData\\Roaming\\BlahBlahBot\\worker-venv to free disk space.",
    );
    await expect(notice).toBeVisible();
    await page.getByRole("button", { name: "Dismiss" }).click();
    await expect(notice).toHaveCount(0);
  });
});
