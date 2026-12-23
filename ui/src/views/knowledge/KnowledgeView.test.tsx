import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../../backend-context";
import type { Backend } from "../../ipc/backend";
import { createMockBackend } from "../../ipc/mock";
import { createMockKnowledge, type KnowledgeScenario } from "../../ipc/mock-knowledge";
import type { KnowledgeModelStatus } from "../../ipc/types";
import { KnowledgeView } from "./KnowledgeView";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
});

const STEP = 100;

function mockBackend(scenario: KnowledgeScenario = "ready"): Backend {
  return { ...createMockBackend(), ...createMockKnowledge({ scenario, stepMs: STEP }) };
}

async function advance(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

async function open(backend: Backend) {
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <KnowledgeView cycleId="NOMAD" />
      </BackendProvider>,
    );
  });
  await advance();
}

const text = () => host.textContent ?? "";

function findButton(name: string) {
  return Array.from(host.querySelectorAll("button")).find(
    (b) => (b.getAttribute("aria-label") ?? b.textContent) === name,
  );
}

async function click(name: string) {
  const button = findButton(name);
  if (!button) throw new Error(`no button "${name}"`);
  expect(button.disabled).toBe(false);
  await act(async () => button.click());
  await advance();
}

async function type(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = Object.getPrototypeOf(el) as object;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")!.set!;
  await act(async () => {
    setter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

const percent = (label: string) =>
  host.querySelector(`[role="progressbar"][aria-label="${label}"]`)?.getAttribute("aria-valuenow");

describe("the knowledge screen", () => {
  it("shows the sources, the index, the skipped files and the summary", async () => {
    await open(mockBackend());
    expect(text()).toContain("C:\\Mock\\NOMAD\\docs");
    expect(text()).toContain("1240 of 1240");
    expect(text()).toContain("Skipped files (2)");
    expect(text()).toContain("password protected");
    expect(text()).toContain("Goal: a rover");
    expect(text()).toContain("Search works by words and by meaning");
    expect(findButton("Scan again")).toBeDefined();
  });

  it("previews before the first scan and shows words and meaning separately", async () => {
    await open(mockBackend("empty"));
    expect(text()).toContain("No folders or files yet");
    expect(text()).toContain("No summary yet");
    expect(findButton("Preview scan")).toBeUndefined();
    expect(findButton("Delete knowledge base")).toBeUndefined();

    await click("Add folder…");
    expect(findButton("Start scan")).toBeUndefined();
    await click("Preview scan");
    expect(text()).toContain("24 files, 8.0 MB, 310 pages");
    expect(text()).toContain("may hold secrets");

    await click("Start scan");
    expect(percent("Words")).toBe("0");
    expect(percent("Meaning")).toBe("0");
    expect(findButton("Add folder…")!.disabled).toBe(true);
    await advance(STEP * 2);
    expect(percent("Words")).toBe("67");
    await advance(STEP * 3);
    expect(percent("Words")).toBe("100");
    expect(percent("Meaning")).toBe("33");
    await advance(STEP * 10);
    expect(text()).toContain("Scan finished.");
    expect(text()).toContain("1240 of 1240");
  });

  it("cancels a scan and offers to resume it", async () => {
    await open(mockBackend());
    await click("Scan again");
    await click("Cancel scan");
    expect(text()).toContain("Scan cancelled");
    expect(findButton("Resume scan")).toBeDefined();
  });

  it("changes and removes sources", async () => {
    const backend = mockBackend();
    const update = vi.spyOn(backend, "knowledgeUpdateSource");
    await open(backend);
    const row = host.querySelector('li[aria-label="C:\\\\Mock\\\\NOMAD\\\\docs"]')!;
    await act(async () => row.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click());
    await advance();
    expect(update).toHaveBeenLastCalledWith("NOMAD", "s1", true, []);

    await type(row.querySelector<HTMLInputElement>("input:not([type])")!, "old, drafts ,");
    await act(async () => row.querySelector("form")!.requestSubmit());
    await advance();
    expect(update).toHaveBeenLastCalledWith("NOMAD", "s1", true, ["old", "drafts"]);

    await click("Remove C:\\Mock\\NOMAD\\docs");
    expect(text()).not.toContain("C:\\Mock\\NOMAD\\docs");
  });

  it("downloads the search model, showing its size", async () => {
    await open(mockBackend("no-model"));
    expect(text()).toContain("0 of 1240");
    await click("Download search model (348 MB)");
    expect(percent("Search model download")).toBe("0");
    await advance(STEP);
    expect(percent("Search model download")).toBe("50");
    await advance(STEP);
    expect(text()).toContain("Search works by words and by meaning");
    expect(findButton("Resume scan")).toBeDefined();
  });

  it("cancels the download and reports a failed one", async () => {
    // This scenario reports the model as ready; only a missing one can be downloaded.
    const backend = mockBackend("env-not-ready");
    backend.knowledgeModelStatus = async () => ({
      status: "missing",
      downloading: false,
      sizeMb: 348,
    });
    await open(backend);
    await click("Download search model (348 MB)");
    await advance(STEP);
    expect(text()).toContain("Download failed: update the environment first");

    await act(async () => root.unmount());
    root = createRoot(host);
    await open(mockBackend("no-model"));
    await click("Download search model (348 MB)");
    await click("Cancel download");
    expect(text()).toContain("Download cancelled.");
  });

  it("says why an outdated summary is not shown, and who left a file out", async () => {
    const backend = mockBackend();
    backend.knowledgeBrief = async () => ({ generated: null, stale: true, corrections: "" });
    backend.knowledgeSkippedFiles = async () => [
      { sourceId: "s1", file: "node_modules/", reason: "ignored" },
    ];
    await open(backend);
    expect(text()).toContain("The summary is out of date");
    expect(text()).not.toContain("No summary yet");
    expect(text()).toContain("skipped automatically");
    expect(text()).not.toContain("excluded by you");
  });

  it("saves the corrections of the summary", async () => {
    const backend = mockBackend();
    const save = vi.spyOn(backend, "knowledgeSaveBrief");
    await open(backend);
    expect(findButton("Save corrections")!.disabled).toBe(true);
    await type(host.querySelector("textarea")!, "The budget is 6000.");
    await click("Save corrections");
    expect(save).toHaveBeenCalledWith("NOMAD", "The budget is 6000.");
    expect(host.querySelector("textarea")!.value).toBe("The budget is 6000.");
    expect(findButton("Save corrections")!.disabled).toBe(true);
  });

  it("deletes the knowledge base only after a confirmation", async () => {
    await open(mockBackend());
    await click("Delete knowledge base");
    expect(document.activeElement).toBe(findButton("Cancel"));
    await click("Cancel");
    expect(document.activeElement).toBe(findButton("Delete knowledge base"));
    expect(text()).toContain("C:\\Mock\\NOMAD\\docs");

    await click("Delete knowledge base");
    await click("Confirm delete");
    expect(text()).toContain("No folders or files yet");
    expect(text()).toContain("Nothing has been scanned yet");
  });

  it("offers deletion of a knowledge base made by a newer version", async () => {
    const backend = mockBackend();
    const overview = backend.knowledgeOverview.bind(backend);
    let newer = true;
    backend.knowledgeOverview = async (id) => {
      if (newer) throw { code: "newer_database", message: "newer" };
      return overview(id);
    };
    backend.knowledgeDelete = async () => {
      newer = false;
    };
    await open(backend);
    expect(text()).toContain("made by a newer version");
    await click("Delete knowledge base");
    await click("Confirm delete");
    expect(text()).toContain("Sources");
  });

  it("shows why it cannot load and why a scan failed", async () => {
    const backend = mockBackend();
    const listeners: Parameters<Backend["onKnowledgeProgress"]>[0][] = [];
    backend.onKnowledgeProgress = async (cb) => {
      listeners.push(cb);
      return () => {};
    };
    await open(backend);
    await act(async () =>
      listeners[0]({ cycleId: "NOMAD", state: "failed", scan: null, error: "gpu_busy" }),
    );
    await advance();
    expect(text()).toContain("Scan failed. The graphics card is busy");

    await act(async () => root.unmount());
    root = createRoot(host);
    backend.knowledgeOverview = async () => {
      throw { code: "not_implemented", message: "not available yet" };
    };
    await open(backend);
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("not available yet");
    expect(findButton("Try again")).toBeDefined();
  });

  it("scans after the last source is removed and says when the summary was not updated", async () => {
    const backend = mockBackend();
    const listeners: Parameters<Backend["onKnowledgeProgress"]>[0][] = [];
    backend.onKnowledgeProgress = async (cb) => {
      listeners.push(cb);
      return () => {};
    };
    await backend.knowledgeRemoveSource("NOMAD", "s1");
    await backend.knowledgeRemoveSource("NOMAD", "s2");
    const start = vi.spyOn(backend, "knowledgeStartScan");
    await open(backend);
    expect(findButton("Preview scan")).toBeUndefined();
    await click("Scan again");
    expect(start).toHaveBeenCalledWith("NOMAD");
    // The scan of the mock ends; its events do not reach the screen here.
    await advance(60_000);

    await act(async () =>
      listeners[0]({ cycleId: "NOMAD", state: "done", scan: null, error: "index_busy" }),
    );
    await advance();
    expect(text()).toContain("The summary was not updated. The knowledge base is busy.");
  });

  /** A screen whose scan events the test sends itself. */
  function withProgress() {
    const backend = mockBackend();
    const listeners: Parameters<Backend["onKnowledgeProgress"]>[0][] = [];
    backend.onKnowledgeProgress = async (cb) => {
      listeners.push(cb);
      return () => {};
    };
    const send = async (event: Parameters<(typeof listeners)[0]>[0]) => {
      await act(async () => listeners.at(-1)!(event));
      await advance();
    };
    return { backend, send };
  }

  const cancelled = { cycleId: "NOMAD", state: "cancelled", scan: null } as const;

  it("stays usable when the skipped files cannot be read", async () => {
    const backend = mockBackend();
    backend.knowledgeSkippedFiles = async () => {
      throw { code: "index_busy", message: "busy" };
    };
    await open(backend);
    await click("Scan again");
    expect(findButton("Cancel scan")).toBeDefined();
  });

  it("asks for the model only when a download starts and ends, and keeps the newest answer", async () => {
    const backend = mockBackend("no-model");
    const status = vi.spyOn(backend, "knowledgeModelStatus");
    const listeners: Parameters<Backend["onKnowledgeModelProgress"]>[0][] = [];
    backend.onKnowledgeModelProgress = async (cb) => {
      listeners.push(cb);
      return () => {};
    };
    await open(backend);
    status.mockClear();
    let answerFirst: (status: KnowledgeModelStatus) => void = () => {};
    status.mockImplementationOnce(() => new Promise((resolve) => (answerFirst = resolve)));
    status.mockResolvedValue({ status: "ready", downloading: false, sizeMb: 348 });
    for (const fraction of [0, 0.2, 0.4, 0.6]) {
      await act(async () => listeners[0]({ state: "running", fraction, message: "" }));
    }
    expect(status).toHaveBeenCalledTimes(1);
    await act(async () => listeners[0]({ state: "done", fraction: 1, message: "" }));
    await act(async () => answerFirst({ status: "missing", downloading: true, sizeMb: 348 }));
    await advance();
    expect(status).toHaveBeenCalledTimes(2);
    expect(text()).toContain("Search works by words and by meaning");
  });

  it("keeps the start button when a scan is refused", async () => {
    const backend = mockBackend("empty");
    backend.knowledgeStartScan = async () => {
      throw { code: "gpu_busy", message: "wait for the recording" };
    };
    await open(backend);
    await click("Add folder…");
    await click("Preview scan");
    await click("Start scan");
    expect(text()).toContain("wait for the recording");
    expect(findButton("Start scan")).toBeDefined();
  });

  it("keeps the typed exclusions when they are refused", async () => {
    const backend = mockBackend();
    backend.knowledgeUpdateSource = async () => {
      throw { code: "invalid", message: "not inside the folder" };
    };
    await open(backend);
    const input = () => host.querySelector<HTMLInputElement>("li input:not([type])")!;
    await type(input(), "../tmp");
    await act(async () => input().closest("form")!.requestSubmit());
    await advance();
    expect(text()).toContain("not inside the folder");
    expect(input().value).toBe("../tmp");
  });

  it("says why a scan was stopped, also for a code it does not know", async () => {
    const { backend, send } = withProgress();
    await open(backend);
    await send({ ...cancelled, error: "gpu_busy" });
    expect(text()).toContain("Scan cancelled. You can resume it. The graphics card is busy");
    await send({ ...cancelled, error: "not_implemented" as "internal" });
    expect(text()).toContain("Something went wrong inside the app.");
    expect(text()).not.toContain("undefined");
  });

  it("ignores the end of a scan that arrives after its knowledge base was deleted", async () => {
    const { backend, send } = withProgress();
    await open(backend);
    await click("Delete knowledge base");
    await click("Confirm delete");
    await send({ ...cancelled, error: null });
    expect(text()).not.toContain("Scan cancelled");
  });

  it("offers deletion of a damaged knowledge base and of one with only corrections", async () => {
    const backend = mockBackend();
    backend.knowledgeOverview = async () => {
      throw { code: "internal", message: "a file of the knowledge base is damaged" };
    };
    await open(backend);
    expect(findButton("Delete knowledge base")).toBeDefined();

    await act(async () => root.unmount());
    root = createRoot(host);
    const empty = mockBackend("empty");
    await empty.knowledgeSaveBrief("NOMAD", "The budget is 6000.");
    await open(empty);
    expect(findButton("Delete knowledge base")).toBeDefined();
  });
});
