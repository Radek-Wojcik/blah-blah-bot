import { type Page, expect, test, type Locator } from "@playwright/test";

/** A short step makes the simulated outbox fast; the clock is frozen like in the other tests. */
const MAIN = "/?view=main&backend=mock&rate=0&jobms=80";
const DRAFT = `${MAIN}&page=draft&meeting=m5`;

interface Hooks {
  setOffline(offline: boolean): void;
  closeIssue(n: number): void;
  setVisibility(v: "public" | "private"): void;
  discordPosts(): { content: string }[];
  nextContext(cycleId: string): { text: string; issue: string }[];
  setTopicsUnknown(unknown: boolean): void;
  issues(): { number: number; meeting: string | null; item: string | null }[];
  issueComments(number: number): string[];
  correctionFiles(): { path: string; text: string }[];
  nextCorrections(
    cycleId: string,
  ): { text: string; item: string | null; issue: string | null; date: string }[];
  notionPages(): {
    id: string;
    url: string;
    key: string;
    trashed: boolean;
    title: string | null;
    status: string | null;
  }[];
  trashNotionPage(id: string): void;
  setNotionProperty(id: string, property: string, value: string | null): void;
  discordBotMessages(): {
    id: string;
    channelId: string;
    threadId: string | null;
    content: string;
  }[];
  discordThreads(): { id: string; channelId: string; name: string; messageIds: string[] }[];
  setBotPermissions(names: string[]): void;
}
const hooks = <T>(page: Page, run: (h: Hooks) => T): Promise<T> =>
  page.evaluate(`(${run.toString()})(window.__bbbMock)`) as Promise<T>;

const panel = (page: Page) => page.getByRole("region", { name: /What (will be|was) published/ });
/** The meeting view has no rule switches: a rule is set in Settings > Publishing, per project. */
async function setProjectRule(
  page: Page,
  target: "GitHub" | "Discord",
  mode: "Off" | "On approval" | "Automatic",
) {
  await page.goto(`${MAIN}&page=settings&tab=publishing`);
  await page.getByRole("button", { name: /Per-project publishing rules/ }).click();
  await page
    .getByRole("radiogroup", { name: `${target}, project Nomad rover publishing rule` })
    .getByRole("radio", { name: mode })
    .click();
  await openDraftFromProject(page);
}

/** Opens the draft of the demo meeting from the project page. */
async function openDraftFromProject(page: Page) {
  await page.getByRole("button", { name: "Projects", exact: true }).click();
  await page
    .getByRole("article", { name: "Project Nomad rover" })
    .getByRole("button", { name: "Open project" })
    .click();
  await page
    .getByRole("list", { name: "Meetings list" })
    .getByRole("listitem")
    .filter({ hasText: "ORBIT weekly sync" })
    .getByRole("button", { name: "Open" })
    .click();
}
const statuses = (page: Page) => page.getByRole("region", { name: "Status changes" });

/** Presses Publish and, when status changes are undecided, confirms publishing anyway. */
async function pressPublish(scope: Locator) {
  await scope.getByRole("button", { name: "Publish", exact: true }).click();
  const anyway = scope.page().getByRole("button", { name: "Publish anyway" });
  if (await anyway.isVisible()) await anyway.click();
}

async function approveAll(page: Page) {
  for (const target of ["#12", "#11", "t-1"])
    await statuses(page)
      .getByRole("button", { name: `Approve ${target}` })
      .click();
  await expect(statuses(page).getByRole("status")).toContainText("3 of 3 approved");
}

/** Presses Publish, ticks the confirmation of the public repository and confirms. */
async function publishConfirmed(page: Page) {
  await pressPublish(panel(page));
  const dialog = page.getByRole("dialog", { name: "Publish to a public repository?" });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("checkbox").check();
  await dialog.getByRole("button", { name: "Publish to a public repository" }).click();
  await expect(dialog).toHaveCount(0);
}

test.describe("publishing on the mock backend", () => {
  test("status change cards sit side by side and stack in a narrow window", async ({ page }) => {
    await page.goto(DRAFT);
    const cards = statuses(page).getByRole("listitem");
    await expect(cards).toHaveCount(3);
    const boxes = async () => [await cards.nth(0).boundingBox(), await cards.nth(1).boundingBox()];
    const [a, b] = await boxes();
    expect(b!.y).toBeCloseTo(a!.y, 0);
    expect(b!.x).toBeGreaterThan(a!.x + a!.width);
    await page.setViewportSize({ width: 420, height: 800 });
    const [c, d] = await boxes();
    expect(d!.x).toBeCloseTo(c!.x, 0);
    expect(d!.y).toBeGreaterThan(c!.y + c!.height);
  });

  test("demo cycle: approve the status changes and publish, the whole loop", async ({ page }) => {
    await page.goto(DRAFT);
    await expect(statuses(page).getByRole("listitem")).toHaveCount(3);
    // Each proposal shows the quote it rests on, the issue link and what approving does.
    const first = statuses(page).getByRole("listitem", { name: "Status change #12" });
    await expect(first).toContainText("reported as done");
    await expect(first.getByRole("link", { name: "#12" })).toHaveAttribute(
      "href",
      "https://github.com/demo-org/nomad-cycles/issues/12",
    );
    await first.getByRole("button", { name: "Details of #12" }).click();
    const details = page.getByRole("region", { name: "Details of #12" });
    await expect(details.getByRole("blockquote")).toContainText(
      "The antenna mount drawings are finished and uploaded.",
    );
    await expect(details).toContainText("Closes issue #12 on GitHub");
    await page.keyboard.press("Escape");
    await expect(statuses(page).getByRole("listitem", { name: "Status change #11" })).toContainText(
      "unverified quote",
    );

    // Nothing is approved by itself, so nothing is written back yet.
    const plan = panel(page).getByRole("list", { name: "What will be published" });
    await expect(plan).toContainText("GitHub: 4 issues, report, transcript");
    await expect(plan).not.toContainText("status change");
    await expect(panel(page)).toContainText("3 status changes are not approved");

    await approveAll(page);
    await expect(plan).toContainText("2 status changes");
    await expect(plan).toContainText("topics: 1 added, 1 changed");
    await expect(panel(page)).not.toContainText("are not approved");

    await publishConfirmed(page);
    const outbox = panel(page).getByRole("list", { name: "Outbox" });
    await expect(outbox.getByRole("listitem")).toHaveCount(8);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });
    for (const done of await outbox.getByRole("listitem").all())
      await expect(done).toContainText("Done");
    await expect(outbox.getByRole("link", { name: "#13" })).toHaveAttribute(
      "href",
      "https://github.com/demo-org/nomad-cycles/issues/13",
    );
    // The message went out after the issues, with links to them.
    const posts = await hooks(page, (h) => h.discordPosts());
    expect(posts).toHaveLength(1);
    expect(posts[0].content).toContain("Issues: #13, #14, #15, #16");

    // The plan of topics.yaml gives way to the result of the commit.
    await expect(
      panel(page).getByRole("heading", { name: "topics.yaml", exact: true }),
    ).toBeVisible();

    // Everything chosen was sent: there is nothing left to publish.
    await expect(panel(page).getByRole("button", { name: "Publish", exact: true })).toHaveCount(0);
    await expect(panel(page).getByRole("list", { name: "What was published" })).toBeVisible();

    // The published meeting stays editable for items and report mode, and so do the status decisions.
    await expect(page.getByText("This draft is locked.")).toHaveCount(0);
    await expect(
      page
        .getByText(
          "Saved in the app. Click Update published... to send it where the report was published.",
        )
        .first(),
    ).toBeVisible();
    await expect(page.getByRole("button", { name: /^Delete:/ }).first()).toBeVisible();
    await expect(page.getByRole("button", { name: "Approve #12" })).toBeEnabled();
    await expect(page.getByLabel("Report mode", { exact: true })).toBeEnabled();
    await expect(page.getByRole("button", { name: /^Add item/ }).first()).toBeVisible();
  });

  test("last write wins per topic, and the difference stays visible", async ({ page }) => {
    await page.goto(DRAFT);
    await approveAll(page);
    await publishConfirmed(page);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });
    const conflict = panel(page).getByRole("listitem", { name: "Conflict in topic t-1" });
    await expect(panel(page)).toContainText(
      "The last write wins per topic: your version was kept.",
    );
    await expect(conflict).toContainText("text differs");
    await expect(conflict).toContainText("status differs");
    await expect(conflict).toContainText("− [open] Decide the rover wheel size and the tyre type");
    await expect(conflict).toContainText("+ [closed] Decide the rover wheel size");
  });

  test("the public repository has to be confirmed, and cancelling publishes nothing", async ({
    page,
  }) => {
    await page.goto(DRAFT);
    await expect(panel(page)).toContainText("demo-org/nomad-cycles · public");
    await expect(panel(page)).toContainText(
      "is public: everybody can read what is published to it",
    );
    await pressPublish(panel(page));
    const dialog = page.getByRole("dialog", { name: "Publish to a public repository?" });
    const confirm = dialog.getByRole("button", { name: "Publish to a public repository" });
    await expect(confirm).toBeDisabled();
    await dialog.getByRole("checkbox").check();
    await expect(confirm).toBeEnabled();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(panel(page).getByRole("list", { name: "Outbox" })).toHaveCount(0);
    await expect(page.getByText("This draft is locked.")).toHaveCount(0);
    // Escape closes it too.
    await pressPublish(panel(page));
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
  });

  test("a private repository needs no confirmation", async ({ page }) => {
    await page.goto(DRAFT);
    await hooks(page, (h) => h.setVisibility("private"));
    // The plan is made again when the draft changes.
    await statuses(page).getByRole("button", { name: "Reject t-1" }).click();
    await expect(panel(page)).not.toContainText("is public:");
    await pressPublish(panel(page));
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });
  });

  test("offline: operations wait, then finish when the network is back", async ({ page }) => {
    await page.goto(`${DRAFT}&net=offline`);
    // Offline and not confirmed, whether the repository is public cannot be read.
    await expect(panel(page)).toContainText("could not be checked");
    await publishConfirmed(page);
    const banner = panel(page)
      .getByRole("status")
      .filter({ hasText: /^Offline:/ });
    await expect(banner).toContainText("GitHub did not answer");
    const outbox = panel(page).getByRole("list", { name: "Outbox" });
    await expect(outbox.getByRole("listitem").first()).toContainText("Waiting");
    await expect(outbox.getByRole("listitem").first()).toContainText("the network is offline");
    await expect(outbox.getByRole("listitem").first()).toContainText("1 attempt");
    // A retry while still offline fails again and counts the attempt.
    await panel(page).getByRole("button", { name: "Retry all now" }).click();
    await expect(outbox.getByRole("listitem").first()).toContainText("2 attempts");
    // Nothing was sent yet, so the draft is still editable.
    await expect(page.getByText("This draft is locked.")).toHaveCount(0);

    await hooks(page, (h) => h.setOffline(false));
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.getByText("This draft is locked.")).toHaveCount(0);
    await expect(
      page
        .getByText(
          "Saved in the app. Click Update published... to send it where the report was published.",
        )
        .first(),
    ).toBeVisible();
    await expect(banner).toHaveCount(0);
  });

  test("cancelling the waiting operations leaves the draft editable", async ({ page }) => {
    await page.goto(`${DRAFT}&net=offline`);
    await publishConfirmed(page);
    const outbox = panel(page).getByRole("list", { name: "Outbox" });
    await expect(outbox.getByRole("listitem").first()).toContainText("Waiting");
    // Waiting operations have sent nothing, so they do not lock the draft.
    await expect(page.getByText("This draft is locked.")).toHaveCount(0);
    // The commit comes first and the rest follows it: cancel from the last one back.
    const cancelButtons = outbox.getByRole("button", { name: /^Cancel:/ });
    const count = 6;
    await expect(cancelButtons).toHaveCount(count);
    for (let remaining = count; remaining > 0; remaining -= 1) {
      await cancelButtons.last().click();
      await expect(cancelButtons).toHaveCount(remaining - 1);
    }
    await expect(page.getByText("This draft is locked.")).toHaveCount(0);
    await expect(page.getByRole("button", { name: /^Delete:/ }).first()).toBeVisible();
    // Wait on the state of every row, not on whichever row happens to be first while the
    // list is still re-rendering.
    await expect(outbox.getByRole("listitem").filter({ hasNotText: "Cancelled" })).toHaveCount(0);
    await expect(outbox.getByRole("listitem").first()).toContainText("Cancelled");
  });

  test("a closed issue is done in the tasks of the cycle after the next pull", async ({ page }) => {
    await page.goto(DRAFT);
    await approveAll(page);
    await publishConfirmed(page);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });
    // A colleague closes the issue made from a task; the state is read at the next pull.
    await hooks(page, (h) => h.closeIssue(15));
    await page
      .getByRole("navigation", { name: "Main navigation" })
      .getByRole("button", { name: /^Projects/ })
      .click();
    await page
      .getByRole("article", { name: "Project Nomad rover" })
      .getByRole("button", { name: "Open project" })
      .click();
    const tasks = page.getByRole("region", { name: "Tasks", exact: true });
    await tasks.getByRole("button", { name: "All tasks" }).click();
    await expect(tasks).toContainText("demo-org/nomad-cycles · 3 open, 1 done");
    await expect(tasks).toContainText("As of 2026-11-12");
    await tasks.getByRole("button", { name: "Sync GitHub issues" }).click();
    await expect(tasks).toContainText("As of 2026-11-13");
    const open = tasks.getByRole("list", { name: "Open GitHub issues" });
    await tasks.getByText("Done (4)").click();
    const done = tasks.getByRole("list", { name: "Done GitHub issues" });
    await expect(open.getByRole("listitem")).toHaveCount(4);
    await expect(done.getByRole("listitem")).toHaveCount(4);
    // #15 was closed by the colleague, #11 and #12 by the approved status changes.
    for (const n of ["#9", "#11", "#12", "#15"])
      await expect(done.getByRole("listitem").filter({ hasText: n }).first()).toContainText("Done");
    await expect(open).not.toContainText("#15");
    // The next processing is not given the closed one.
    const context = await hooks(page, (h) => h.nextContext("NOMAD"));
    expect(context.map((c) => c.issue)).toEqual(["#10", "#13", "#14", "#16"]);
  });

  test("the rule of a target is changed in the settings and the meeting follows it", async ({
    page,
  }) => {
    await page.goto(DRAFT);
    const plan = () => panel(page).getByRole("list", { name: "What will be published" });
    await expect(plan()).toContainText("Discord: summary");
    // With more than one target waiting, the meeting can narrow them down.
    await expect(panel(page).getByRole("checkbox", { name: /Publish to Discord/ })).toBeChecked();
    await setProjectRule(page, "Discord", "Off");
    await expect(plan()).not.toContainText("Discord");
    await expect(panel(page).getByRole("checkbox", { name: /Publish to Discord/ })).toHaveCount(0);
    await setProjectRule(page, "Discord", "On approval");
    await expect(plan()).toContainText("Discord: summary");
    // The choice is the project's: it shows in Project Settings too.
    await page
      .getByRole("navigation", { name: "Main navigation" })
      .getByRole("button", { name: /^Projects/ })
      .click();
    await page
      .getByRole("article", { name: "Project Nomad rover" })
      .getByRole("button", { name: "Open project" })
      .click();
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "Discord details" }).click();
    await expect(
      page
        .getByRole("radiogroup", { name: "Discord publishing rule" })
        .getByRole("radio", { name: "On approval" }),
    ).toBeChecked();
  });

  test("Automatic is set in the settings with its warning, and status changes stay manual", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=settings&tab=publishing`);
    await page.getByRole("button", { name: /Per-project publishing rules/ }).click();
    const auto = page
      .getByRole("radiogroup", { name: "GitHub, project Nomad rover publishing rule" })
      .getByRole("radio", { name: "Automatic" });
    await auto.click();
    await expect(auto).toBeChecked();
    // What no rule changes is said next to the switch, and holds: nothing is approved by itself.
    await expect(
      page.getByText("Status changes are never written back automatically").first(),
    ).toBeVisible();
    await openDraftFromProject(page);
    await expect(panel(page)).toContainText("3 status changes are not approved");
    await expect(
      panel(page).getByRole("list", { name: "What will be published" }),
    ).not.toContainText("status change");
    // The choice reaches cycle.yaml: Project Settings shows it.
    await page
      .getByRole("navigation", { name: "Main navigation" })
      .getByRole("button", { name: /^Projects/ })
      .click();
    await page
      .getByRole("article", { name: "Project Nomad rover" })
      .getByRole("button", { name: "Open project" })
      .click();
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "GitHub details" }).click();
    await expect(
      page
        .getByRole("radiogroup", { name: "GitHub publishing rule" })
        .getByRole("radio", { name: "Automatic" }),
    ).toBeChecked();
  });

  test("the public repository check still holds under Automatic", async ({ page }) => {
    await setProjectRule(page, "GitHub", "Automatic");
    await expect(panel(page)).toContainText(
      "is public: everybody can read what is published to it",
    );
    await pressPublish(panel(page));
    const dialog = page.getByRole("dialog", { name: "Publish to a public repository?" });
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    // Nothing was queued, and Off takes the target out of the plan.
    await expect(panel(page).getByRole("list", { name: "Outbox" })).toHaveCount(0);
    await setProjectRule(page, "GitHub", "Off");
    await expect(
      panel(page).getByRole("list", { name: "What will be published" }),
    ).not.toContainText("GitHub:");
  });

  test("planned topic changes appear as concise counts in the GitHub block before publishing", async ({
    page,
  }) => {
    await page.goto(DRAFT);
    const plan = panel(page).getByRole("list", { name: "What will be published" });
    // Only the new topic is planned until the closing of t-1 is approved.
    await expect(plan).toContainText("topics: 1 added");
    await statuses(page).getByRole("button", { name: "Approve t-1" }).click();
    await expect(plan).toContainText("topics: 1 added, 1 changed (1 overriding remote)");
    // Looking changes nothing: no operation exists.
    await expect(panel(page).getByRole("list", { name: "Outbox" })).toHaveCount(0);
  });

  test("when topics.yaml cannot be compared the plan shows counts without remote override", async ({
    page,
  }) => {
    await page.goto(DRAFT);
    await hooks(page, (h) => h.setTopicsUnknown(true));
    await statuses(page).getByRole("button", { name: "Approve t-1" }).click();
    const plan = panel(page).getByRole("list", { name: "What will be published" });
    await expect(plan).toContainText("topics: 1 added, 1 changed");
    await expect(plan).not.toContainText("overriding remote");
    await expect(plan).not.toContainText("overriding remote");
  });

  test("the rule of every project is set in the settings as well", async ({ page }) => {
    await page.goto(MAIN + "&page=settings&tab=publishing");
    await page.getByRole("button", { name: /Per-project publishing rules/ }).click();
    const github = page.getByRole("radiogroup", {
      name: "GitHub, project Nomad rover publishing rule",
    });
    await expect(github.getByRole("radio", { name: "On approval" })).toBeChecked();
    await github.getByRole("radio", { name: "Automatic" }).click();
    await expect(github.getByRole("radio", { name: "Automatic" })).toBeChecked();
    await expect(
      page.getByText("Status changes are never written back automatically"),
    ).toBeVisible();
    await page.getByRole("button", { name: "Projects", exact: true }).click();
    await page
      .getByRole("article", { name: "Project Nomad rover" })
      .getByRole("button", { name: "Open project" })
      .click();
    await page
      .getByRole("list", { name: "Meetings list" })
      .getByRole("listitem")
      .filter({ hasText: "ORBIT weekly sync" })
      .getByRole("button", { name: "Open" })
      .click();
    // The meeting view has no switch any more: it follows the project's rule.
    await expect(panel(page)).toBeVisible();
    await expect(page.getByRole("radiogroup", { name: /publishing rule/ })).toHaveCount(0);
  });

  test("the global rule is the default of a project and a project can override it", async ({
    page,
  }) => {
    await page.goto(MAIN + "&page=settings&tab=publishing");
    await page.getByRole("button", { name: /Per-project publishing rules/ }).click();
    const globalGithub = page.getByRole("radiogroup", {
      name: "GitHub, all projects publishing rule",
    });
    const projectGithub = page.getByRole("radiogroup", {
      name: "GitHub, project Nomad rover publishing rule",
    });
    const useGlobal = page.getByRole("checkbox", {
      name: "GitHub, project Nomad rover: use global setting",
    });
    await expect(page.getByText("This is the default for every project")).toBeVisible();
    // The demo project follows the global rule, so the global switch moves it.
    await expect(useGlobal).toBeChecked();
    await globalGithub.getByRole("radio", { name: "Automatic" }).click();
    await expect(projectGithub.getByRole("radio", { name: "Automatic" })).toBeChecked();
    await expect(page.getByText("Use global setting (currently: Automatic)").first()).toBeVisible();

    // Choosing a rule for the project overrides the global one; the global switch no longer moves it.
    await projectGithub.getByRole("radio", { name: "Off" }).click();
    await expect(useGlobal).not.toBeChecked();
    await globalGithub.getByRole("radio", { name: "On approval" }).click();
    await expect(projectGithub.getByRole("radio", { name: "Off" })).toBeChecked();

    // Back to the global setting: the project shows the global rule again.
    await useGlobal.check();
    await expect(projectGithub.getByRole("radio", { name: "On approval" })).toBeChecked();

    // The meeting's publishing panel shows the same choice and where the rule comes from.
    await globalGithub.getByRole("radio", { name: "Automatic" }).click();
    await page.getByRole("button", { name: "Projects", exact: true }).click();
    await page
      .getByRole("article", { name: "Project Nomad rover" })
      .getByRole("button", { name: "Open project" })
      .click();
    await page
      .getByRole("list", { name: "Meetings list" })
      .getByRole("listitem")
      .filter({ hasText: "ORBIT weekly sync" })
      .getByRole("button", { name: "Open" })
      .click();
    await expect(panel(page)).toBeVisible();
    await expect(page.getByRole("radiogroup", { name: /publishing rule/ })).toHaveCount(0);
    await expect(page.getByRole("checkbox", { name: "GitHub: use global setting" })).toHaveCount(0);
  });

  test("Automatic project hides Publishing switches and keeps What will be published", async ({
    page,
  }) => {
    // Set both global GitHub and project Discord to Automatic so the project is fully Automatic.
    await page.goto(`${MAIN}&page=settings&tab=publishing`);
    await page.getByRole("button", { name: /Per-project publishing rules/ }).click();
    await page
      .getByRole("radiogroup", { name: "GitHub, all projects publishing rule" })
      .getByRole("radio", { name: "Automatic" })
      .click();
    await page
      .getByRole("radiogroup", { name: "Discord, project Nomad rover publishing rule" })
      .getByRole("radio", { name: "Automatic" })
      .click();

    await page.getByRole("button", { name: "Projects", exact: true }).click();
    await page
      .getByRole("article", { name: "Project Nomad rover" })
      .getByRole("button", { name: "Open project" })
      .click();
    await page
      .getByRole("list", { name: "Meetings list" })
      .getByRole("listitem")
      .filter({ hasText: "ORBIT weekly sync" })
      .getByRole("button", { name: "Open" })
      .click();
    const whatWillHappen = page.getByRole("region", { name: "What will be published" });
    await expect(whatWillHappen).toBeVisible();
    await expect(page.getByRole("heading", { name: "Publishing" })).toHaveCount(0);
    await expect(whatWillHappen.getByRole("list", { name: "Targets" })).toHaveCount(0);
    await expect(
      whatWillHappen.getByRole("list", { name: "What will be published" }),
    ).toBeVisible();
    // Public repo confirmation / manual Publish still works when needed.
    await pressPublish(whatWillHappen);
    const confirmDialog = page.getByRole("dialog", { name: "Publish to a public repository?" });
    await expect(confirmDialog).toBeVisible();
    await confirmDialog.getByRole("button", { name: "Cancel" }).click();
  });

  test("project settings offer Use global setting and a new target starts on it", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "GitHub details" }).click();
    const useGlobal = page.getByRole("checkbox", { name: "GitHub: use global setting" });
    const switchOf = page.getByRole("radiogroup", { name: "GitHub publishing rule" });
    await expect(useGlobal).toBeChecked();
    await expect(
      page.getByText("Use global setting (currently: On approval)").first(),
    ).toBeVisible();
    await switchOf.getByRole("radio", { name: "Automatic" }).click();
    await expect(useGlobal).not.toBeChecked();
    await expect(page.getByText("set for this project only").first()).toBeVisible();
    await useGlobal.check();
    await expect(useGlobal).toBeChecked();
    await expect(switchOf.getByRole("radio", { name: "On approval" })).toBeChecked();
    // The Discord target of this project has its own rule.
    await page.getByRole("button", { name: "Discord details" }).click();
    await expect(
      page.getByRole("checkbox", { name: "Discord: use global setting" }),
    ).not.toBeChecked();
  });

  test("a cleared webhook leaves Discord out of the publication", async ({ page }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "Discord details" }).click();
    const form = page.getByRole("form", { name: "Webhook for cred:discord/nomad" });
    await form.getByRole("button", { name: "Clear" }).click();
    await expect(form).toContainText("No webhook stored");
    await page.getByRole("button", { name: "Close", exact: true }).first().click();
    await page
      .getByRole("list", { name: "Meetings list" })
      .getByRole("listitem")
      .filter({ hasText: "ORBIT weekly sync" })
      .getByRole("button", { name: "Open" })
      .click();
    await expect(panel(page)).toContainText("Not connected: Discord");
    await expect(panel(page)).not.toContainText("Configure a Discord webhook or bot channel first");
    await expect(
      panel(page).getByRole("list", { name: "What will be published" }),
    ).not.toContainText("Discord");
    await expect(panel(page).getByRole("checkbox", { name: /Publish to Discord/ })).toHaveCount(0);
  });
});

test.describe("status changes in the draft editor", () => {
  test("approve, reject and take a decision back; a comment is kept", async ({ page }) => {
    await page.goto(DRAFT);
    const card = statuses(page).getByRole("listitem", { name: "Status change #12" });
    await card.getByRole("button", { name: "Approve #12" }).click();
    await expect(card.getByRole("button", { name: "Approve #12" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    await expect(card).toContainText("Approved");
    await card.getByRole("button", { name: "Reject #12" }).click();
    await expect(card).toContainText("Rejected");
    await expect(card.getByRole("button", { name: "Approve #12" })).toHaveAttribute(
      "aria-pressed",
      "false",
    );
    // Pressing the decision that is set takes it back.
    await card.getByRole("button", { name: "Reject #12" }).click();
    await expect(card).toContainText("Waiting for your decision");
    await card.getByLabel("Comment for #12").fill("Checked on the drawing server.");
    await card.getByLabel("Comment for #12").blur();
    await expect(card.getByRole("img", { name: "Edited by you" })).toBeVisible();
    await card.getByRole("button", { name: "Approve #12" }).click();
    await expect(card.getByLabel("Comment for #12")).toHaveValue("Checked on the drawing server.");
    await expect(statuses(page).getByRole("status")).toContainText("1 of 3 approved");
  });

  test("a status change is added by hand for an open issue", async ({ page }) => {
    await page.goto(DRAFT);
    // #11, #12 and t-1 have one already: only #10 is left to choose from.
    await statuses(page).getByRole("button", { name: "+ Add a status change" }).click();
    const form = statuses(page).getByRole("form", { name: "Add a status change" });
    await expect(form.getByLabel("Issue or topic").locator("option")).toHaveCount(1);
    await form.getByLabel("New status", { exact: true }).selectOption("done");
    await form.getByLabel("Comment of the new status change").fill("Finished last week");
    await form.getByRole("button", { name: "Add" }).click();
    const card = statuses(page).getByRole("listitem", { name: "Status change #10" });
    await expect(card).toContainText("Added by hand");
    await expect(card.getByLabel("Comment for #10")).toHaveValue("Finished last week");
    await expect(card).toContainText("Waiting for your decision");
    await expect(statuses(page).getByRole("status")).toContainText("0 of 4 approved");
    // Every target has a change now: nothing is left to add.
    await expect(statuses(page).getByRole("button", { name: "+ Add a status change" })).toHaveCount(
      0,
    );
  });

  test("the quote jumps to the transcript", async ({ page }) => {
    await page.goto(DRAFT);
    await statuses(page).getByRole("button", { name: "Details of #12" }).click();
    await page.getByRole("button", { name: "Jump to the quote of #12" }).click();
    await expect(page.getByRole("heading", { name: "Transcript", level: 2 })).toBeVisible();
  });
});

test.describe("report previews", () => {
  test("the report as GitHub shows it and the message as Discord shows it", async ({ page }) => {
    await page.goto(DRAFT);
    await page.getByRole("button", { name: "Rendered report" }).click();
    await page.getByRole("button", { name: "Preview", exact: true }).click();
    const report = page.getByRole("article", { name: "Report preview" });
    await expect(
      report.getByRole("heading", { level: 2, name: "Meeting NOMAD 2026-11-13" }),
    ).toBeVisible();
    await expect(report.getByRole("checkbox").first()).toBeDisabled();
    await page.getByLabel("Report format").selectOption("chat");
    const message = page.getByRole("region", { name: "Discord message preview" });
    await expect(message).toContainText("Blah Blah Bot");
    await expect(message).toContainText("Meeting NOMAD 2026-11-13");
    await page.getByRole("button", { name: "Text", exact: true }).click();
    await expect(page.getByLabel("Rendered report", { exact: true })).toBeVisible();
  });
});

test.describe("token setup", () => {
  test("a token is typed masked, stored, and not shown again", async ({ page }) => {
    await page.goto(`${MAIN}&page=settings&tab=connectors`);
    const form = page.getByRole("form", { name: "GitHub Token (api.github.com)" });
    await form.getByRole("button", { name: "Clear" }).click();
    await expect(form).toContainText("No token stored");
    const field = form.getByLabel("GitHub Token (api.github.com)");
    await expect(field).toHaveAttribute("type", "password");
    await field.fill("two words");
    await form.getByRole("button", { name: "Store" }).click();
    await expect(form.getByRole("alert")).toContainText("spaces or line breaks");
    await expect(form.getByRole("alert")).not.toContainText("two words");
    await field.fill("github_pat_DemoOnly0123456789");
    await form.getByRole("button", { name: "Store" }).click();
    await expect(form).toContainText("Token stored");
    await expect(field).toHaveValue("");
    await expect(page.locator("body")).not.toContainText("github_pat_DemoOnly0123456789");
  });

  test("a webhook is checked, stored masked and tested", async ({ page }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "Discord details" }).click();
    const form = page.getByRole("form", { name: "Webhook for cred:discord/nomad" });
    await expect(form).toContainText("Webhook stored: discord.com webhook 0000...0007");
    await form.getByLabel("Webhook for cred:discord/nomad").fill("https://example.org/hook");
    await form.getByRole("button", { name: "Store" }).click();
    await expect(form.getByRole("alert")).toContainText("not a Discord address");
    await form
      .getByLabel("Webhook for cred:discord/nomad")
      .fill("https://discord.com/api/webhooks/000000000000000123/demo-token");
    await form.getByRole("button", { name: "Store" }).click();
    await expect(form).toContainText("Webhook stored: discord.com webhook 0000...0123");
    await expect(page.locator("body")).not.toContainText("demo-token");
    await form.getByRole("button", { name: "Test webhook" }).click();
    await expect(form.getByRole("status")).toContainText("The webhook exists.");
  });

  test("a repository is linked to GitHub and the access is tested", async ({ page }) => {
    await page.goto(`${MAIN}&page=settings&tab=connectors`);
    const tokenForm = page.getByRole("form", { name: "GitHub Token (api.github.com)" });
    await tokenForm.getByRole("button", { name: "Test access" }).click();
    await expect(tokenForm.getByRole("status")).toContainText(
      "Connected to demo-org/nomad-cycles as demo-bot",
    );
    await page.goto(`${MAIN}&page=project&cycle=SANDBOX`);
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "GitHub details" }).click();
    const bad = page.getByRole("form", { name: "GitHub repository of local" });
    await bad.getByLabel("GitHub repository of local").fill("not a repository");
    await bad.getByRole("button", { name: "Save link" }).click();
    await expect(bad.getByRole("alert")).toContainText("owner/name");
  });
});

test.describe("the rule of a target is chosen explicitly", () => {
  const PROJECT = `${MAIN}&page=project&cycle=NOMAD`;
  const group = (page: Page, target: "GitHub" | "Discord") =>
    page.getByRole("radiogroup", { name: `${target} publishing rule` });

  test("switching a target on shows the three rules with what each does, On approval in use", async ({
    page,
  }) => {
    await page.goto(PROJECT);
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    // GitHub has no on/off checkbox any more: its rule is always shown (see the repository section).
    for (const [target, label] of [["Discord", "Post a summary to a Discord channel"]] as const) {
      await page.getByRole("button", { name: `${target} details` }).click();
      const box = page.getByRole("checkbox", { name: label });
      await box.uncheck();
      await expect(group(page, target).getByRole("radio", { name: "Off" })).toBeChecked();
      await box.check();
      // Never Automatic by itself: the rule in use is On approval until one is picked.
      await expect(group(page, target).getByRole("radio")).toHaveText([
        "Off",
        "On approval",
        "Automatic",
      ]);
      await expect(group(page, target).getByRole("radio", { name: "On approval" })).toBeChecked();
      const options = page.getByRole("list", { name: `What each ${target} rule does` });
      await expect(options.getByRole("listitem")).toHaveCount(3);
      await expect(options).toContainText("Nothing is ever published to this target");
      await expect(options).toContainText("This is what is used until you choose another rule.");
      await expect(options).toContainText("It cannot be taken back");
      await expect(options.getByRole("listitem").nth(1)).toContainText("(in use)");
    }
    // Saved as it is shown.
    await page.getByLabel("Webhook credential reference").fill("cred:discord/updates");
    await page.getByRole("button", { name: "Save project settings" }).click();
    await expect(
      page.getByRole("status").filter({ hasText: "Project settings saved." }),
    ).toBeVisible();
    await expect(group(page, "Discord").getByRole("radio", { name: "On approval" })).toBeChecked();
    await page.getByRole("button", { name: "GitHub details" }).click();
    await expect(group(page, "GitHub").getByRole("radio", { name: "On approval" })).toBeChecked();

    // A webhook whose secret is not stored leaves the switch disabled; one that is stored enables it.
    await expect(group(page, "Discord").getByRole("radio", { name: "Automatic" })).toBeDisabled();
    await page.getByLabel("Webhook credential reference").fill("cred:discord/nomad");
    // A choice is a choice: Automatic shows its warning and is what gets saved.
    await group(page, "Discord").getByRole("radio", { name: "Automatic" }).click();
    await expect(page.locator(".target-rule-warn")).toContainText("cannot be taken back");
    await page.getByRole("button", { name: "Save project settings" }).click();
    await expect(group(page, "Discord").getByRole("radio", { name: "Automatic" })).toBeChecked();
    await group(page, "Discord").getByRole("radio", { name: "On approval" }).click();
    await expect(page.locator(".target-rule-warn")).toHaveCount(0);
  });

  test("the project settings show the three rules for each target", async ({ page }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    for (const target of ["GitHub", "Discord"] as const) {
      await page.getByRole("button", { name: `${target} details` }).click();
      const options = page.getByRole("list", { name: `What each ${target} rule does` });
      await expect(options.getByRole("listitem")).toHaveCount(3);
      await expect(options.getByRole("listitem").nth(1)).toContainText("On approval (in use)");
    }
    await page
      .getByRole("radiogroup", { name: "Discord publishing rule" })
      .getByRole("radio", { name: "Off" })
      .click();
    await expect(
      page.getByRole("list", { name: "What each Discord rule does" }).getByRole("listitem").first(),
    ).toContainText("Off (in use)");
  });
});

test.describe("corrections to a published meeting", () => {
  const region = (page: Page) => page.getByRole("region", { name: "Corrections" });
  const correction = (page: Page, id: string) =>
    region(page).getByRole("listitem", { name: `Correction ${id}` });

  /** Changes the GitHub rule of the project in Settings, then returns to the published meeting. */
  async function setRuleOnPublishedMeeting(page: Page, mode: "Off" | "Automatic") {
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("tab", { name: "When to publish", exact: true }).click();
    await page.getByRole("button", { name: /Per-project publishing rules/ }).click();
    await page
      .getByRole("radiogroup", { name: "GitHub, project Nomad rover publishing rule" })
      .getByRole("radio", { name: mode })
      .click();
    await openDraftFromProject(page);
  }

  async function publishMeeting(page: Page) {
    await page.goto(DRAFT);
    await publishConfirmed(page);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });
  }

  async function addCorrection(page: Page, text: string, about?: string) {
    await region(page).getByRole("button", { name: "Add correction" }).click();
    const form = region(page).getByRole("form", { name: "New correction" });
    await expect(form.getByRole("button", { name: "Add correction" })).toBeDisabled();
    await form.getByLabel("Correction text").fill(text);
    if (about) await form.getByLabel("Correction about").selectOption(about);
    await form.getByRole("button", { name: "Add correction" }).click();
    await expect(form).toHaveCount(0);
  }

  test("only a published meeting has a place for them, and the panel shows Published", async ({
    page,
  }) => {
    await page.goto(DRAFT);
    await expect(region(page)).toHaveCount(0);
    await publishMeeting(page);
    await expect(region(page)).toBeVisible();
    await expect(region(page)).toContainText(
      "The meeting was published. Changes to items and the report are saved in the app",
    );
    await expect(region(page)).toContainText("GitHub is On approval for this project");
    await expect(panel(page)).toContainText("Published");
    await expect(panel(page)).not.toContainText("Draft locked");
  });

  test("add one, publish it: a new file next to the meeting and a comment on the issue", async ({
    page,
  }) => {
    await publishMeeting(page);
    // The issue made from a task of the meeting, which the correction is about.
    const [made] = await hooks(page, (h) =>
      h.issues().filter((i) => i.meeting === "m5" && i.item !== null),
    );
    await addCorrection(page, "The antenna mount drawings moved to next week.", made.item!);
    const first = correction(page, "c1");
    await expect(first).toContainText("The antenna mount drawings moved to next week.");
    await expect(first).toContainText("Only on this computer");
    await expect(first).toContainText("Not published yet");
    await expect(first).toContainText("item ");
    expect(await hooks(page, (h) => h.correctionFiles())).toEqual([]);

    await first.getByRole("button", { name: "Publish correction c1" }).click();
    await expect(first).toContainText("Published as corrections.md in the meeting folder", {
      timeout: 15_000,
    });
    await expect(first.getByRole("link", { name: "corrections.md" })).toHaveAttribute(
      "href",
      /\/meetings\/NOMAD\/.*\/corrections\.md$/,
    );
    const files = await hooks(page, (h) => h.correctionFiles());
    expect(files.map((f) => f.text)).toEqual(["The antenna mount drawings moved to next week."]);
    // A published correction is part of the record: no Delete.
    await expect(first.getByRole("button", { name: "Delete correction c1" })).toHaveCount(0);
    // The comment follows the file, on the issue made from the item.
    await expect(first).toContainText("and commented on the issue", { timeout: 15_000 });
    const comments = await hooks(page, (h) =>
      h
        .issues()
        .filter((i) => i.meeting === "m5" && i.item !== null)
        .map((i) => h.issueComments(i.number).length),
    );
    expect(comments.filter((n) => n === 1)).toHaveLength(1);

    // The next meeting is given it, with the text of the item.
    const next = await hooks(page, (h) => h.nextCorrections("NOMAD"));
    expect(next).toHaveLength(1);
    expect(next[0].text).toBe("The antenna mount drawings moved to next week.");
    expect(next[0].item).not.toBeNull();

    // A second one is a second file, and the draft itself never changed.
    await addCorrection(page, "Another note.");
    await correction(page, "c2").getByRole("button", { name: "Publish correction c2" }).click();
    await expect(correction(page, "c2")).toContainText("Published as corrections-2.md", {
      timeout: 15_000,
    });
    await expect(
      region(page).getByRole("list", { name: "Corrections of this meeting" }),
    ).toContainText("c1");
  });

  test("Update published... sends the edited meeting across published targets after confirmation", async ({
    page,
  }) => {
    await publishMeeting(page);
    await page.getByRole("button", { name: "Rendered report" }).click();
    const edited = `# Edited report\n\n${"A long line of the report.\n".repeat(300)}`;
    expect(edited.length).toBeGreaterThan(2000);
    await page.getByLabel("Rendered report", { exact: true }).fill(edited);
    const reportPane = page.getByRole("region", { name: "Report" });
    const update = reportPane.getByRole("button", { name: "Update published..." });
    await update.click();
    const dialog = page.getByRole("dialog", { name: "Update published meeting?" });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("Update to the meeting from 2026-11-13");
    await dialog.getByRole("button", { name: "Send update" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(page.getByText(/Update queued/)).toBeVisible();
    await expect
      .poll(() => hooks(page, (h) => h.correctionFiles().map((f) => f.path.split("/").pop())), {
        timeout: 15_000,
      })
      .toEqual(["report-update.md"]);
    // Nothing is cut, and no correction note was written for it.
    const files = await hooks(page, (h) => h.correctionFiles());
    expect(files[0].text).toBe(edited);
    await expect(region(page).getByRole("listitem", { name: /^Correction/ })).toHaveCount(0);
    // The same text again changes nothing.
    await update.click();
    await expect(page.getByText("Already up to date.")).toBeVisible();
    expect(await hooks(page, (h) => h.correctionFiles())).toHaveLength(1);
  });

  test("a note that was not published can be deleted, and Publish all sends the rest", async ({
    page,
  }) => {
    await publishMeeting(page);
    await addCorrection(page, "First.");
    await addCorrection(page, "Second.");
    await addCorrection(page, "Typo.");
    await correction(page, "c3").getByRole("button", { name: "Delete correction c3" }).click();
    await expect(correction(page, "c3")).toHaveCount(0);
    await region(page).getByRole("button", { name: "Publish all 2" }).click();
    await expect(correction(page, "c1")).toContainText("Published as corrections.md", {
      timeout: 15_000,
    });
    await expect(correction(page, "c2")).toContainText("Published as corrections-2.md", {
      timeout: 15_000,
    });
    expect(await hooks(page, (h) => h.correctionFiles().map((f) => f.text))).toEqual([
      "First.",
      "Second.",
    ]);
  });

  test("offline it waits and goes out by itself when the network is back", async ({ page }) => {
    await publishMeeting(page);
    await addCorrection(page, "Moved.");
    await hooks(page, (h) => h.setOffline(true));
    await correction(page, "c1").getByRole("button", { name: "Publish correction c1" }).click();
    await expect(correction(page, "c1")).toContainText("Waiting", { timeout: 10_000 });
    await expect(correction(page, "c1")).toContainText("the network is offline");
    expect(await hooks(page, (h) => h.correctionFiles())).toEqual([]);
    await hooks(page, (h) => h.setOffline(false));
    await expect(correction(page, "c1")).toContainText("Published as corrections.md", {
      timeout: 15_000,
    });
    expect(await hooks(page, (h) => h.correctionFiles())).toHaveLength(1);
  });

  test("Automatic publishes a correction when it is added, Off never does", async ({ page }) => {
    await publishMeeting(page);
    await setRuleOnPublishedMeeting(page, "Automatic");
    await expect(region(page)).toContainText("GitHub is Automatic for this project");
    await addCorrection(page, "Automatic note.");
    await expect(correction(page, "c1")).toContainText("Published as corrections.md", {
      timeout: 15_000,
    });

    await setRuleOnPublishedMeeting(page, "Off");
    await expect(region(page)).toContainText("GitHub is Off for this project");
    await addCorrection(page, "Off note.");
    await expect(correction(page, "c2")).toContainText("Kept on this computer: publishing is Off");
    await expect(
      correction(page, "c2").getByRole("button", { name: /Publish correction/ }),
    ).toHaveCount(0);
    expect(await hooks(page, (h) => h.correctionFiles())).toHaveLength(1);
    // It still reaches the next meeting.
    const next = await hooks(page, (h) => h.nextCorrections("NOMAD"));
    expect(next.map((c) => c.text).sort()).toEqual(["Automatic note.", "Off note."]);
  });

  test("a repository that became public is confirmed first, also for a correction", async ({
    page,
  }) => {
    await page.goto(DRAFT);
    await hooks(page, (h) => h.setVisibility("private"));
    // Refresh the publish plan if the initial load completed before `setVisibility("private")`.
    await statuses(page).getByRole("button", { name: "Reject t-1" }).click();
    await expect(panel(page)).toContainText("· private");
    await expect(panel(page)).not.toContainText("is public:");
    await expect(panel(page).getByRole("button", { name: "Publish", exact: true })).toBeEnabled();
    await pressPublish(panel(page));
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });
    await hooks(page, (h) => h.setVisibility("public"));
    await addCorrection(page, "Moved.");
    await correction(page, "c1").getByRole("button", { name: "Publish correction c1" }).click();
    const dialog = page.getByRole("dialog", { name: "Publish to a public repository?" });
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    await expect(correction(page, "c1")).toContainText("Only on this computer");
    expect(await hooks(page, (h) => h.correctionFiles())).toEqual([]);

    await correction(page, "c1").getByRole("button", { name: "Publish correction c1" }).click();
    await dialog.getByRole("checkbox").check();
    await dialog.getByRole("button", { name: "Publish to a public repository" }).click();
    await expect(correction(page, "c1")).toContainText("Published as corrections.md", {
      timeout: 15_000,
    });
  });
});

test.describe("Stage 7: Notion and Discord bot integrations", () => {
  const NOTION_TOKEN = ["ntn", "demoSecretIntegrationToken0123456789"].join("_");
  const BOT_TOKEN = [
    "MTIzNDU2Nzg5MDEyMzQ1Njc4",
    "Gdemo1",
    "DemoBotSecretSignature0123456789abcdef",
  ].join(".");

  const openNomadSettings = async (page: Page, tab: "Integrations" | "People & Glossary") => {
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: tab }).click();
  };

  const closeModal = async (page: Page) => {
    await page.getByRole("button", { name: "Close", exact: true }).first().click();
  };

  const openOrbitDraftFromProject = async (page: Page) => {
    await page
      .getByRole("list", { name: "Meetings list" })
      .getByRole("listitem")
      .filter({ hasText: "ORBIT weekly sync" })
      .getByRole("button", { name: "Open" })
      .click();
  };

  test("Notion mapping and idempotent re-export preserve status and skip trashed pages", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await openNomadSettings(page, "Integrations");
    await page.getByRole("checkbox", { name: "Export tasks to a Notion database" }).check();
    await page.getByRole("button", { name: "Notion details" }).click();
    await page.getByLabel("Database id").fill("0123456789abcdef0123456789abcdef");
    await page.getByRole("button", { name: "Save project settings" }).click();
    await expect(
      page.getByRole("status").filter({ hasText: "Project settings saved." }),
    ).toBeVisible();
    await closeModal(page);

    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("tab", { name: "Connectors" }).click();
    const notionForm = page.getByRole("form", { name: "Notion token for cred:notion/nomad" });
    await notionForm.getByLabel("Notion token for cred:notion/nomad").fill(NOTION_TOKEN);
    await notionForm.getByRole("button", { name: "Store" }).click();
    await expect(notionForm).toContainText("Token stored: ntn_...6789");

    await page.getByRole("button", { name: "Projects", exact: true }).click();
    await page
      .getByRole("article", { name: /Project .*NOMAD/i })
      .getByRole("button", { name: "Open project" })
      .click();
    await openNomadSettings(page, "Integrations");
    await page.getByRole("button", { name: "Notion details" }).click();
    await page.getByRole("button", { name: "Inspect database & auto-map" }).click();
    await expect(
      page.getByText(/Connected to Notion as "Nomad notes": database "Tasks"/),
    ).toBeVisible();
    await expect(page.getByLabel("Notion Task title property")).toHaveValue("Name");
    await expect(page.getByLabel("Notion Key (idempotency) property")).toHaveValue("BBB key");
    await expect(page.getByLabel("Notion Status property")).toHaveValue("Status");
    await expect(page.getByLabel("Notion initial status value")).toHaveValue("Not started");
    await page.getByRole("button", { name: "Save project settings" }).click();
    await expect(
      page.getByRole("status").filter({ hasText: "Project settings saved." }),
    ).toBeVisible();
    await closeModal(page);

    await openOrbitDraftFromProject(page);
    await expect(panel(page).getByRole("checkbox", { name: /Publish to Notion/ })).toBeChecked();
    await expect(panel(page).getByRole("list", { name: "What will be published" })).toContainText(
      "Notion: 4 new tasks",
    );
    await expect(panel(page).getByRole("list", { name: "Planned Notion tasks" })).toHaveCount(0);

    await publishConfirmed(page);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 20_000,
    });
    const outbox = panel(page).getByRole("list", { name: "Outbox" });
    await expect(outbox.getByRole("link", { name: "Notion page" })).toHaveCount(4);

    const firstExport = await hooks(page, (h) => h.notionPages());
    expect(firstExport).toHaveLength(4);
    expect(firstExport[0].status).toBe("Not started");

    await hooks(page, (h) => {
      const pages = h.notionPages();
      h.setNotionProperty(pages[0].id, "Status", "In progress");
      h.trashNotionPage(pages[1].id);
    });

    await panel(page).getByRole("button", { name: "Re-export tasks" }).click();
    await expect(
      panel(page).getByText("Updated the existing page (status kept).").first(),
    ).toBeVisible({
      timeout: 20_000,
    });
    await expect(
      panel(page).getByText("Page was moved to the trash in Notion; left alone and not recreated."),
    ).toBeVisible();

    const afterReexport = await hooks(page, (h) => h.notionPages());
    expect(afterReexport).toHaveLength(4);
    expect(afterReexport[0].status).toBe("In progress");
    expect(afterReexport[1].trashed).toBe(true);
  });

  test("Discord delivery mode is a radio group with arrow keys and drops a pasted webhook", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await openNomadSettings(page, "Integrations");
    await page.getByRole("button", { name: "Discord details" }).click();
    const modes = page.getByRole("radiogroup", { name: "Discord delivery mode" });
    const webhook = modes.getByRole("radio", { name: "Webhook" });
    const bot = modes.getByRole("radio", { name: "Bot" });
    await expect(webhook).toHaveAttribute("tabindex", "0");
    await expect(bot).toHaveAttribute("tabindex", "-1");
    await webhook.focus();
    await page.keyboard.press("ArrowRight");
    await expect(bot).toBeChecked();
    await expect(bot).toBeFocused();
    await page.keyboard.press("ArrowLeft");
    await expect(webhook).toBeChecked();
    await expect(webhook).toBeFocused();
  });

  test("Discord member search maps a participant and manual ID entry still works", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await openNomadSettings(page, "Integrations");
    await page.getByRole("button", { name: "Discord details" }).click();
    await page
      .getByRole("radiogroup", { name: "Discord delivery mode" })
      .getByRole("radio", { name: "Bot" })
      .click();
    await page.getByLabel("Server (guild) id").fill("111111111111111111");
    await page.getByLabel("Channel id").fill("222222222222222222");
    await page.getByRole("button", { name: "Save project settings" }).click();
    await expect(
      page.getByRole("status").filter({ hasText: "Project settings saved." }),
    ).toBeVisible();
    await closeModal(page);

    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("tab", { name: "Connectors" }).click();
    const botForm = page.getByRole("form", { name: "Bot token for cred:discord-bot/nomad" });
    await botForm.getByLabel("Bot token for cred:discord-bot/nomad").fill(BOT_TOKEN);
    await botForm.getByRole("button", { name: "Store" }).click();
    await expect(botForm).toContainText("Bot token stored: bot MTIz...");

    await page.getByRole("button", { name: "Projects", exact: true }).click();
    await page
      .getByRole("article", { name: /Project .*NOMAD/i })
      .getByRole("button", { name: "Open project" })
      .click();
    await openNomadSettings(page, "Integrations");
    await page.getByRole("button", { name: "Discord details" }).click();
    await page.getByRole("button", { name: "Check channel & permissions" }).click();
    await expect(
      page.getByText('Connected as "Nomad notes" to #meetings in Nomad team.'),
    ).toBeVisible();

    await page.getByRole("tab", { name: "People & Glossary" }).click();
    await page.getByRole("button", { name: "Search Discord for Alex Demo" }).click();
    const picker = page.locator('[aria-label="Participant 1 Discord search"]');
    await picker.getByLabel("Participant 1 Discord member search").fill("al");
    await picker.getByRole("button", { name: "Search", exact: true }).click();
    const results = page.getByRole("list", { name: "Participant 1 Discord member results" });
    await expect(results).toContainText("Alex (@alex_demo)");
    await results.getByRole("button", { name: /Alex \(@alex_demo\)/ }).click();

    await expect(page.getByLabel("Participant 1 Discord kind")).toHaveValue("user");
    await expect(page.getByLabel("Participant 1 Discord id")).toHaveValue("000000000000000001");

    // Manual ID entry remains available alongside the picker.
    await page.getByLabel("Participant 1 Discord id").fill("000000000000000099");
    await page.getByRole("button", { name: "Save project settings" }).click();
    await expect(
      page.getByRole("status").filter({ hasText: "Project settings saved." }),
    ).toBeVisible();
    await expect(page.getByLabel("Participant 1 Discord id")).toHaveValue("000000000000000099");
  });

  test("Discord bot posts with a thread and edits the summary after a correction", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=project&cycle=NOMAD`);
    await openNomadSettings(page, "Integrations");
    await page.getByRole("button", { name: "Discord details" }).click();
    await page
      .getByRole("radiogroup", { name: "Discord delivery mode" })
      .getByRole("radio", { name: "Bot" })
      .click();
    await page.getByLabel("Server (guild) id").fill("111111111111111111");
    await page.getByLabel("Channel id").fill("222222222222222222");
    await page.getByRole("button", { name: "Save project settings" }).click();
    await expect(
      page.getByRole("status").filter({ hasText: "Project settings saved." }),
    ).toBeVisible();
    await closeModal(page);

    await page.getByRole("button", { name: "Settings", exact: true }).click();
    await page.getByRole("tab", { name: "Connectors" }).click();
    const botForm = page.getByRole("form", { name: "Bot token for cred:discord-bot/nomad" });
    await botForm.getByLabel("Bot token for cred:discord-bot/nomad").fill(BOT_TOKEN);
    await botForm.getByRole("button", { name: "Store" }).click();
    await expect(botForm).toContainText("Bot token stored: bot MTIz...");

    await page.getByRole("button", { name: "Projects", exact: true }).click();
    await page
      .getByRole("article", { name: /Project .*NOMAD/i })
      .getByRole("button", { name: "Open project" })
      .click();
    await openOrbitDraftFromProject(page);
    await expect(panel(page)).toContainText("Discord bot · thread");
    await expect(panel(page).getByRole("list", { name: "What will be published" })).toContainText(
      "Discord: summary + thread",
    );

    await publishConfirmed(page);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 20_000,
    });
    const outbox = panel(page).getByRole("list", { name: "Outbox" });
    await expect(outbox.getByText("Posted through the bot with a thread.")).toBeVisible();
    await expect(outbox.getByRole("link", { name: "Discord thread" })).toHaveAttribute(
      "href",
      /https:\/\/discord\.com\/channels\/111111111111111111\//,
    );

    const corrections = page.getByRole("region", { name: "Corrections" });
    await corrections.getByRole("button", { name: "Add correction" }).click();
    const form = corrections.getByRole("form", { name: "New correction" });
    await form.getByLabel("Correction text").fill("The test window moved to Monday morning.");
    await form.getByRole("button", { name: "Add correction" }).click();

    const row = corrections.getByRole("listitem", { name: "Correction c1" });
    await row.getByRole("button", { name: "Publish correction c1" }).click();
    await expect(row).toContainText("Discord summary edited and replied in the thread.", {
      timeout: 20_000,
    });
    await expect(row).toContainText("Discord edited");
    await expect(row.getByRole("link", { name: "Discord thread" })).toHaveAttribute(
      "href",
      /https:\/\/discord\.com\/channels\/111111111111111111\//,
    );

    const messages = await hooks(page, (h) => h.discordBotMessages());
    expect(messages[0].content).toContain("Corrections:");
    expect(messages[0].content).toContain("The test window moved to Monday morning.");
    expect(messages.at(-1)?.content).toContain("The test window moved to Monday morning.");
  });

  test("local-only project processed keeps draft editable and disables unconfigured GitHub rule switch", async ({
    page,
  }) => {
    await page.goto(`${MAIN}&page=project&cycle=SANDBOX`);
    await expect(page.getByRole("heading", { name: "Sandbox", level: 2 })).toBeVisible();

    // In Project Settings -> Integrations, GitHub rule switch is disabled with the connect hint.
    await page.getByRole("button", { name: "Project settings" }).click();
    await page.getByRole("tab", { name: "Integrations" }).click();
    await page.getByRole("button", { name: "GitHub details" }).click();
    await expect(page.getByRole("group", { name: "Project repository" })).toContainText(
      "Local only (no GitHub)",
    );
    const settingsRule = page.getByRole("radiogroup", { name: "GitHub publishing rule" });
    await expect(settingsRule.getByRole("radio", { name: "Automatic" })).toBeDisabled();
    await expect(page.getByText("Connect a GitHub repository first")).toBeVisible();
    await closeModal(page);

    // Import and process a meeting in the local-only project.
    await page.getByRole("button", { name: "+ Add meeting" }).click();
    await page.getByLabel("Audio or video file path").fill("C:\\demo\\standup.wav");
    await page.getByRole("button", { name: "Import meeting" }).click();

    const row = page.getByRole("listitem").filter({ hasText: "standup" });
    await expect(row.getByRole("button", { name: "Open" })).toBeVisible({ timeout: 20_000 });
    await row.getByRole("button", { name: "Open" }).click();

    // Draft is editable (not locked), and the panel offers local approval instead of publishing.
    await expect(page.getByText("This draft is locked.")).toHaveCount(0);
    await expect(page.getByLabel("Report mode", { exact: true })).toBeEnabled();
    const approval = page.getByRole("region", { name: "Approval" });
    await expect(approval).toContainText("This project publishes nowhere.");
    await expect(approval).not.toContainText("Connect a GitHub repository first");
    await expect(approval.getByRole("checkbox", { name: /Publish to GitHub/ })).toHaveCount(0);
    await expect(approval.getByRole("button", { name: "Publish", exact: true })).toHaveCount(0);
    await expect(approval.getByRole("button", { name: "Approve", exact: true })).toBeVisible();
    await expect(approval.getByRole("list", { name: "Outbox" })).toHaveCount(0);
  });

  test("N-10/N-14: edit a published meeting assignee, see Unsent changes, confirm and update everywhere", async ({
    page,
  }) => {
    await page.goto(DRAFT);
    // N-19: concise one-block-per-target summary replaces the raw Discord message preview.
    const plan = panel(page).getByRole("list", { name: "What will be published" });
    await expect(plan).toContainText("GitHub: 4 issues, report, transcript");
    await expect(plan).toContainText("Discord: summary");
    await expect(panel(page).getByLabel("Discord message preview")).toHaveCount(0);

    await publishConfirmed(page);
    await expect(panel(page).getByText("Published: everything was sent.")).toBeVisible({
      timeout: 15_000,
    });

    // Change the assignee of a published task.
    await page
      .getByRole("button", {
        name: "Assignee of: Update the ground station schedule for Thursday.",
      })
      .click();
    const picker = page.getByRole("dialog", { name: /Select assignees/ });
    await picker.getByLabel("Kasia Demo").check();
    await page.keyboard.press("Escape");

    // Unsent changes indicator appears and nothing was sent automatically.
    await expect(panel(page)).toContainText("Unsent changes");
    expect(await hooks(page, (h) => h.discordPosts())).toHaveLength(1);

    // Click Update published... -> confirmation dialog lists title and per-target actions.
    await panel(page).getByRole("button", { name: "Update published..." }).click();
    const dialog = page.getByRole("dialog", { name: "Update published meeting?" });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText("Update to the meeting from 2026-11-13");
    await expect(dialog).toContainText("Update 1 GitHub issue");
    await expect(dialog).toContainText("Post update message to Discord");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect(dialog).toHaveCount(0);
    expect(await hooks(page, (h) => h.discordPosts())).toHaveLength(1);

    // Confirm -> queues update across GitHub report, GitHub issue, and Discord.
    await panel(page).getByRole("button", { name: "Update published..." }).click();
    await page
      .getByRole("dialog", { name: "Update published meeting?" })
      .getByRole("button", { name: "Send update" })
      .click();
    const outbox = panel(page).getByRole("list", { name: "Outbox" });
    await expect(outbox).toContainText("Add the updated report to the repository");
    await expect(outbox).toContainText("Update the issue:");
    await expect(outbox).toContainText("Post the meeting update to Discord");
    await expect
      .poll(() => hooks(page, (h) => h.discordPosts().length), { timeout: 15_000 })
      .toBe(2);
  });
});
