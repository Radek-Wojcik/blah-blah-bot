// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { ProjectSettingsModal } from "./ProjectSettingsModal";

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

function findButton(text: string): HTMLButtonElement {
  const btn = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent?.trim() === text,
  );
  if (!btn) throw new Error(`Button not found: ${text}`);
  return btn;
}

function hasButton(text: string): boolean {
  return Array.from(document.body.querySelectorAll("button")).some(
    (b) => b.textContent?.trim() === text,
  );
}

async function click(el: HTMLElement) {
  await act(async () => {
    el.click();
  });
  await flush();
}

/** Opens the Integrations tab of a project. SANDBOX is local-only, NOMAD is a linked clone. */
async function openIntegrations(
  backend: ReturnType<typeof createMockBackend>,
  cycleId: string,
  expandGithub = true,
) {
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <ProjectSettingsModal cycleId={cycleId} onClose={() => {}} />
      </BackendProvider>,
    );
  });
  await flush();
  await click(findButton("Integrations"));
  if (expandGithub) {
    const ghDetails = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="GitHub details"]',
    )!;
    await click(ghDetails);
  }
}

const section = () =>
  document.body.querySelector<HTMLElement>('[role="group"][aria-label="Project repository"]')!;

describe("B-17 & BUG-11: project repository section", () => {
  it("BUG-11: starts collapsed for a local-only project without a repo and toggles via Details/Hide", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await openIntegrations(backend, "SANDBOX", false);

    const ghBtn = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="GitHub details"]',
    )!;
    expect(ghBtn.getAttribute("aria-expanded")).toBe("false");
    expect(ghBtn.textContent?.trim()).toBe("Details");
    expect(
      document.body.querySelector('[role="group"][aria-label="Project repository"]'),
    ).toBeNull();
    expect(document.body.textContent).not.toContain("Folder for meeting reports");

    await click(ghBtn);
    expect(ghBtn.getAttribute("aria-expanded")).toBe("true");
    expect(ghBtn.textContent?.trim()).toBe("Hide");
    expect(section()).not.toBeNull();
    expect(document.body.textContent).toContain("Folder for meeting reports");

    await click(ghBtn);
    expect(ghBtn.getAttribute("aria-expanded")).toBe("false");
    expect(
      document.body.querySelector('[role="group"][aria-label="Project repository"]'),
    ).toBeNull();
  });

  it("replaces the do-nothing checkbox and shows the local folder and Local only", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await openIntegrations(backend, "SANDBOX");

    expect(document.body.textContent).not.toContain("Commit meeting reports to the repository");
    expect(document.body.querySelector('input[type="checkbox"][aria-label*="Commit"]')).toBeNull();
    const text = section().textContent ?? "";
    expect(text).toContain("Project repository");
    expect(text).toContain("Local folder:");
    expect(text).toContain("Local only (no GitHub)");
    expect(hasButton("Create a new private GitHub repository")).toBe(true);
    expect(hasButton("Use another existing repository")).toBe(true);
    // Not linked: nothing to disconnect.
    expect(hasButton("Disconnect")).toBe(false);
    // Folder, issues and the rule are visible inside Details.
    expect(document.body.textContent).toContain("Folder for meeting reports");
    expect(document.body.textContent).toContain("When to publish");
  });

  it("a cloned project shows its link read-only: no create, no disconnect", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await openIntegrations(backend, "NOMAD");
    expect(section().textContent).toContain("demo-org/nomad-cycles");
    expect(hasButton("Create a new private GitHub repository")).toBe(false);
    expect(hasButton("Disconnect")).toBe(false);
  });

  it("creates nothing before the confirm step and then reports the outcome", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const create = vi.spyOn(backend, "createProjectGithubRepo");
    await openIntegrations(backend, "SANDBOX");

    await click(findButton("Create a new private GitHub repository"));
    expect(create).not.toHaveBeenCalled();
    const input = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="New repository name"]',
    )!;
    expect(input.value).toBe("sandbox");
    expect(document.body.textContent).toContain("Nothing is created until you confirm");
    // A fresh link has no old repository, so no data warning.
    expect(document.body.textContent).not.toContain("are not moved");

    await click(findButton("Cancel"));
    expect(create).not.toHaveBeenCalled();

    await click(findButton("Create a new private GitHub repository"));
    await click(findButton("Create repository"));
    expect(create).toHaveBeenCalledWith("SANDBOX", {
      name: "sandbox",
      owner: null,
      confirmed: true,
    });
    expect(document.body.textContent).toContain("Created the private GitHub repository");
    expect(section().textContent).toContain("demo-user/sandbox");
    expect(hasButton("Disconnect")).toBe(true);
  });

  it("an invalid name blocks the confirm button", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const create = vi.spyOn(backend, "createProjectGithubRepo");
    await openIntegrations(backend, "SANDBOX");
    await click(findButton("Create a new private GitHub repository"));
    const input = document.body.querySelector<HTMLInputElement>(
      'input[aria-label="New repository name"]',
    )!;
    await setInputValue(input, "not a name");
    expect(findButton("Create repository").disabled).toBe(true);
    await setInputValue(input, "my-org/notes");
    expect(findButton("Create repository").disabled).toBe(false);
    await click(findButton("Create repository"));
    expect(create).toHaveBeenCalledWith("SANDBOX", {
      name: "notes",
      owner: "my-org",
      confirmed: true,
    });
  });

  it("a refused creation is shown as an error and the link stays", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    // The name is taken once a repository of that name exists.
    await backend.createProjectGithubRepo("SANDBOX", { name: "sandbox", confirmed: true });
    await backend.setGithubRepo("local", "", "");
    await openIntegrations(backend, "SANDBOX");
    await click(findButton("Create a new private GitHub repository"));
    await click(findButton("Create repository"));
    expect(document.body.textContent).toContain("The project was not changed");
    expect(section().textContent).toContain("Local only (no GitHub)");
  });

  it("warns that old meetings stay and the new repository starts empty when replacing a link", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await openIntegrations(backend, "SANDBOX");
    // First link: no warning, no confirm.
    await click(findButton("Use another existing repository"));
    const setLink = vi.spyOn(backend, "setGithubRepo");
    const repoInput = document.body.querySelector<HTMLInputElement>(
      '[role="form"] input[placeholder="owner/name"]',
    )!;
    await setInputValue(repoInput, "me/first");
    await click(findButton("Save link"));
    expect(setLink).toHaveBeenCalledWith("local", "me/first", "");
    expect(document.body.querySelector('[aria-label="Switch the repository"]')).toBeNull();

    // A to B: the confirm step names what happens and nothing is saved before it.
    setLink.mockClear();
    const input2 = document.body.querySelector<HTMLInputElement>(
      '[role="form"] input[placeholder="owner/name"]',
    )!;
    await setInputValue(input2, "me/second");
    await click(findButton("Save link"));
    expect(setLink).not.toHaveBeenCalled();
    const panel = document.body.querySelector<HTMLElement>('[aria-label="Switch the repository"]')!;
    expect(panel.textContent).toContain("stay in me/first");
    expect(panel.textContent).toContain("new repository starts empty");
    expect(panel.textContent).toContain("forgotten");

    await click(findButton("Cancel"));
    expect(setLink).not.toHaveBeenCalled();
    await click(findButton("Save link"));
    await click(findButton("Switch repository"));
    expect(setLink).toHaveBeenCalledWith("local", "me/second", "");
    expect(section().textContent).toContain("me/second");
  });

  it("Disconnect asks for confirmation, clears the link, and reports if a remote stays", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await backend.setGithubRepo("local", "me/first", "");
    await backend.setTaskDone("SANDBOX", "#12", true);
    const setLink = vi.spyOn(backend, "setGithubRepo");
    await openIntegrations(backend, "SANDBOX");
    expect(section().textContent).toContain("me/first");

    const disconnectBtn = findButton("Disconnect");
    await click(disconnectBtn);
    expect(setLink).not.toHaveBeenCalled();
    const panel = document.body.querySelector<HTMLElement>(
      '[aria-label="Disconnect from GitHub"]',
    )!;
    expect(panel.textContent).toContain("1 local tick will be forgotten");
    const confirmBtn = findButton("Confirm disconnect");
    expect(document.activeElement).toBe(confirmBtn);

    await click(findButton("Cancel"));
    expect(setLink).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(disconnectBtn);

    await click(disconnectBtn);
    await click(findButton("Confirm disconnect"));
    expect(setLink).toHaveBeenCalledWith("local", "", "");
    expect(section().textContent).toContain("Local only (no GitHub)");
    expect(document.body.textContent).toContain("Disconnected from GitHub");

    // When a non-GitHub remote stays on the folder, the message says so instead of "local only".
    await backend.setGithubRepo("local", "me/second", "");
    const setLinkWithRemote = vi.spyOn(backend, "setGithubRepo").mockResolvedValueOnce({
      id: "local",
      path: "C:\\Users\\demo\\AppData\\Roaming\\BlahBlahBot\\cycles",
      remote: "https://gitlab.example.com/team/repo.git",
      kind: "local",
      githubRepo: null,
      githubApi: null,
      available: true,
      stateAsOf: null,
      offline: false,
      lastError: null,
    });
    act(() => root.unmount());
    root = createRoot(host);
    await openIntegrations(backend, "SANDBOX");
    await click(findButton("Disconnect"));
    await click(findButton("Confirm disconnect"));
    expect(setLinkWithRemote).toHaveBeenCalledWith("local", "", "");
    expect(document.body.textContent).toContain(
      "The Git remote https://gitlab.example.com/team/repo.git stays on the project folder.",
    );
  });

  it("shows a created-but-not-linked outcome as a warning alert, not success", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "createProjectGithubRepo").mockResolvedValueOnce({
      status: "created",
      reason: null,
      message:
        'Created the private GitHub repository demo-user/sandbox (https://github.com/demo-user/sandbox), not linked to the project because busy. Use "Use another existing repository" to link it.',
      repo: "demo-user/sandbox",
      url: "https://github.com/demo-user/sandbox",
      linked: false,
    });
    await openIntegrations(backend, "SANDBOX");
    await click(findButton("Create a new private GitHub repository"));
    await click(findButton("Create repository"));
    const alert = section().querySelector<HTMLElement>('[role="alert"]');
    expect(alert).not.toBeNull();
    expect(alert!.className).toContain("notice-warn");
    expect(alert!.textContent).toContain("not linked to the project");
  });

  it("the mock backend enforces clone refusal, owner validation, and clears ticks on switch", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await expect(
      backend.createProjectGithubRepo("NOMAD", { name: "x", confirmed: true }),
    ).rejects.toMatchObject({ code: "invalid" });
    const notConfirmed = await backend.createProjectGithubRepo("SANDBOX", {
      name: "x",
      confirmed: false,
    });
    expect(notConfirmed.status).toBe("local_only");
    expect(notConfirmed.reason).toBe("not_confirmed");

    const badOwner = await backend.createProjectGithubRepo("SANDBOX", {
      name: "ok",
      owner: "bad owner!",
      confirmed: true,
    });
    expect(badOwner.status).toBe("local_only");
    expect(badOwner.reason).toBe("invalid_name");

    await backend.setGithubRepo("local", "me/first", "");
    await backend.setTaskDone("SANDBOX", "#12", true);
    const preview = await backend.previewGithubRepoChange("local", "me/second", "");
    expect(preview).toEqual({ clears: true, forgottenTicks: 1 });
    await backend.setGithubRepo("local", "me/second", "");
    const after = await backend.previewGithubRepoChange("local", "me/third", "");
    expect(after).toEqual({ clears: true, forgottenTicks: 0 });
  });
});
