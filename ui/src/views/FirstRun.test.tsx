import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend, type MockOptions } from "../ipc/mock";
import type { GgufFile, ModelScanProgress, SetupProgress } from "../ipc/types";
import type { StepId } from "../first-run";
import { FirstRun } from "./FirstRun";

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

async function flush(ticks = 6) {
  for (let i = 0; i < ticks; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

function button(label: string): HTMLButtonElement {
  const el = Array.from(host.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent?.trim() === label,
  );
  if (!el) throw new Error(`Button not found: ${label}`);
  return el;
}

async function mountWizard(initialStep: StepId, opts: MockOptions = {}) {
  const backend = createMockBackend({ clockRate: 0, setup: "fresh", ...opts });
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <FirstRun onClose={() => undefined} initialStep={initialStep} />
      </BackendProvider>,
    );
  });
  await flush();
  return backend;
}

describe("FirstRun wizard: env retry status and folder scan", () => {
  it("shows retrying (2/3) status during uv-sync retry and keeps manual Retry on failure", async () => {
    let emitSetup: ((p: SetupProgress) => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onSetupProgress").mockImplementation(async (cb) => {
      emitSetup = cb;
      return () => {
        emitSetup = undefined;
      };
    });
    vi.spyOn(backend, "prepareWorkerEnv").mockResolvedValue(undefined);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="env" />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      button("Prepare environment").click();
    });
    await flush();

    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "progress",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 14,
        message: "Network error, retrying (2/3)...",
      });
    });
    await flush();

    expect(host.querySelector(".setup-progress-text")?.textContent).toContain(
      "Network error, retrying (2/3)...",
    );
    expect(button("Cancel")).not.toBeNull();

    // When all attempts fail, manual Retry is still offered.
    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "failed",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 45,
        message: "creating the environment failed: request timed out",
      });
    });
    await flush();

    expect(host.querySelector('[role="alert"]')?.textContent).toContain("No internet connection");
    expect(button("Retry")).not.toBeNull();
  });

  it("Choose folder to scan picks a folder, scans it, shows progress, and lets the user pick a model", async () => {
    let emitScan: ((p: ModelScanProgress) => void) | undefined;
    let resolveScan: ((files: GgufFile[]) => void) | undefined;

    const backend = createMockBackend({
      clockRate: 0,
      setup: "fresh",
      pick: { folder: "E:\\ExternalModels" },
    });
    vi.spyOn(backend, "onModelScanProgress").mockImplementation(async (cb) => {
      emitScan = cb;
      return () => {
        emitScan = undefined;
      };
    });
    const scanSpy = vi.spyOn(backend, "findGgufModels").mockImplementation(
      () =>
        new Promise<GgufFile[]>((resolve) => {
          resolveScan = resolve;
        }),
    );

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="llm" />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      button("Choose folder to scan").click();
    });
    await flush();

    expect(scanSpy).toHaveBeenCalledWith("E:\\ExternalModels");
    expect(
      host.querySelector('[role="progressbar"][aria-label="Scanning for model files"]'),
    ).not.toBeNull();

    await act(async () => {
      emitScan?.({ currentDir: "E:\\ExternalModels", foundCount: 1, scannedCount: 5 });
    });
    await flush();
    expect(host.querySelector(".setup-progress-text")?.textContent).toContain(
      "Scanning E:\\ExternalModels · 1 model found",
    );

    await act(async () => {
      resolveScan?.([
        { path: "E:\\ExternalModels\\gemma-4-12b-q4_k_m.gguf", size: 7_000_000_000, kind: "llm" },
      ]);
    });
    await flush();

    const radio = host.querySelector<HTMLInputElement>('input[type="radio"][name="llm-file"]');
    expect(radio).not.toBeNull();
    expect(host.textContent).toContain("gemma-4-12b-q4_k_m.gguf");
  });

  it("Cancel scan calls cancelModelScan and shows cancelled status", async () => {
    let resolveScan: ((files: GgufFile[]) => void) | undefined;
    // A configured-nothing machine: the automatic search finds no model, so no list is shown yet.
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    const none = await backend.autoDetectModels();
    vi.spyOn(backend, "autoDetectModels").mockResolvedValue({ ...none, llmModels: [] });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="llm" />
        </BackendProvider>,
      );
    });
    await flush();
    vi.spyOn(backend, "findGgufModels").mockImplementation(
      () =>
        new Promise<GgufFile[]>((resolve) => {
          resolveScan = resolve;
        }),
    );
    const cancelSpy = vi.spyOn(backend, "cancelModelScan").mockResolvedValue(undefined);

    await act(async () => {
      button("Find model files").click();
    });
    await flush();

    await act(async () => {
      button("Cancel scan").click();
    });
    await flush();

    expect(cancelSpy).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveScan?.([]);
    });
    await flush();

    expect(host.textContent).toContain("Scan cancelled.");
    expect(host.textContent).not.toContain("Model files found");
  });

  it("Choose folder to scan does nothing when folder picker is cancelled (null)", async () => {
    const backend = await mountWizard("llm", { pick: { folder: null } });
    const scanSpy = vi.spyOn(backend, "findGgufModels");

    await act(async () => {
      button("Choose folder to scan").click();
    });
    await flush();

    expect(scanSpy).not.toHaveBeenCalled();
    expect(button("Find model files").disabled).toBe(false);
    expect(button("Choose folder to scan").disabled).toBe(false);
  });

  it("recovers cleanly when findGgufModels rejects", async () => {
    const backend = await mountWizard("llm");
    vi.spyOn(backend, "findGgufModels").mockRejectedValue(new Error("Access denied"));

    await act(async () => {
      button("Find model files").click();
    });
    await flush();

    expect(
      host.querySelector('[role="progressbar"][aria-label="Scanning for model files"]'),
    ).toBeNull();
    expect(button("Find model files").disabled).toBe(false);
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("Access denied");
  });

  it("cancels an active model scan when LlmStep unmounts", async () => {
    const backend = await mountWizard("llm");
    vi.spyOn(backend, "findGgufModels").mockImplementation(
      () => new Promise<GgufFile[]>(() => undefined),
    );
    const cancelSpy = vi.spyOn(backend, "cancelModelScan").mockResolvedValue(undefined);

    await act(async () => {
      button("Find model files").click();
    });
    await flush();

    await act(async () => {
      root.unmount();
    });
    await flush();

    expect(cancelSpy).toHaveBeenCalledTimes(1);
  });

  it("drives the environment bar from structured progress events", async () => {
    let emitSetup: ((p: SetupProgress) => void) | undefined;
    let resolvePrepare: (() => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onSetupProgress").mockImplementation(async (cb) => {
      emitSetup = cb;
      return () => {
        emitSetup = undefined;
      };
    });
    vi.spyOn(backend, "prepareWorkerEnv").mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          resolvePrepare = resolve;
        }),
    );

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="env" />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      button("Prepare environment").click();
    });
    await flush();

    const send = async (p: Partial<SetupProgress>) => {
      await act(async () => {
        emitSetup?.({
          task: "uv-sync",
          phase: "progress",
          downloadedBytes: null,
          totalBytes: null,
          elapsedSecs: 0,
          message: "ignored free text 99%",
          ...p,
        });
      });
      await flush();
    };
    const bar = () =>
      host.querySelector('[role="progressbar"][aria-label="Preparing the environment"]');

    await send({ stage: "planning", percent: null, elapsedSecs: 1 });
    expect(bar()?.getAttribute("aria-valuenow")).toBeNull();
    expect(host.querySelector(".setup-progress-text")?.textContent).toBe(
      "Checking what to install · 1s",
    );

    await send({
      stage: "downloading",
      percent: 25,
      itemsDone: 10,
      itemsTotal: 40,
      detail: "torch 2.4 GB",
      elapsedSecs: 5,
    });
    expect(bar()?.getAttribute("aria-valuenow")).toBe("25");
    expect(host.querySelector(".setup-progress-text")?.textContent).toBe(
      "Downloading packages 25% (10/40): torch 2.4 GB · 5s",
    );
    // Structured progress events must not duplicate the status line in the log list.
    expect(host.querySelector(".setup-log")).toBeNull();

    await send({
      stage: "downloading",
      percent: 40,
      itemsDone: 20,
      itemsTotal: 40,
      downloadedBytes: 1024 * 1024 * 1024,
      totalBytes: 2 * 1024 * 1024 * 1024,
      elapsedSecs: 7,
    });
    expect(host.querySelector(".setup-progress-text")?.textContent).toBe(
      "Downloading packages 40% (20/40) · 1.0 GB / 2.0 GB · 7s",
    );
    expect(host.querySelector(".setup-log")).toBeNull();

    await send({ stage: "installing", percent: 85, itemsDone: 34, itemsTotal: 40, elapsedSecs: 9 });
    expect(bar()?.getAttribute("aria-valuenow")).toBe("85");

    await send({ stage: "installing", percent: null, itemsDone: 42, itemsTotal: null });
    expect(bar()?.getAttribute("aria-valuenow")).toBeNull();
    expect(host.querySelector(".setup-progress-text")?.textContent).toBe(
      "Installing packages (42 so far)",
    );

    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "done",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 30,
        message: "Environment ready.",
      });
      resolvePrepare?.();
    });
    await flush();
  });

  it("shows stage + real percentage on determinate bar and clears old percent on determinate-to-indeterminate transition", async () => {
    let emitSetup: ((p: SetupProgress) => void) | undefined;
    let resolvePrepare: (() => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onSetupProgress").mockImplementation(async (cb) => {
      emitSetup = cb;
      return () => {
        emitSetup = undefined;
      };
    });
    vi.spyOn(backend, "prepareWorkerEnv").mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          resolvePrepare = resolve;
        }),
    );

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="env" />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      button("Prepare environment").click();
    });
    await flush();

    // Stage without real percentage -> indeterminate bar (no aria-valuenow) + stage label.
    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "progress",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 7,
        message: "Resolved 120 packages in 1.2s",
      });
    });
    await flush();

    const bar = host.querySelector('[role="progressbar"][aria-label="Preparing the environment"]');
    expect(bar?.getAttribute("aria-valuenow")).toBeNull();
    expect(bar?.querySelector(".progress-busy")).not.toBeNull();
    expect(host.querySelector(".setup-progress-text")?.textContent).toBe("Resolving packages · 7s");

    // Stage with real package ratio -> determinate bar + "Installing packages 42%: torch".
    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "progress",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 0,
        message: "Installing packages (42/100): torch",
      });
    });
    await flush();

    expect(bar?.getAttribute("aria-valuenow")).toBe("42");
    expect(bar?.querySelector(".progress-busy")).toBeNull();
    expect(host.querySelector(".setup-progress-text")?.textContent).toBe(
      "Installing packages 42%: torch",
    );

    // Determinate -> indeterminate transition clears the old percent and restores busy bar.
    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "progress",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 25,
        message: "Building wheel for torch",
      });
    });
    await flush();

    expect(bar?.getAttribute("aria-valuenow")).toBeNull();
    expect(bar?.querySelector(".progress-busy")).not.toBeNull();
    expect(host.querySelector(".setup-progress-text")?.textContent).toBe(
      "Building packages: torch · 25s",
    );

    // Resolve the deferred prepareWorkerEnv promise at the end.
    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "done",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 30,
        message: "Environment ready.",
      });
      resolvePrepare?.();
    });
    await flush();
  });

  it("shows a clear scan-stopped-by-limit notice instead of a silent empty result", async () => {
    let emitScan: ((p: ModelScanProgress) => void) | undefined;
    let resolveScan: ((files: GgufFile[]) => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onModelScanProgress").mockImplementation(async (cb) => {
      emitScan = cb;
      return () => {
        emitScan = undefined;
      };
    });
    vi.spyOn(backend, "findGgufModels").mockImplementation(
      () =>
        new Promise<GgufFile[]>((resolve) => {
          resolveScan = resolve;
        }),
    );

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="llm" />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      button("Find model files").click();
    });
    await flush();

    await act(async () => {
      emitScan?.({
        currentDir: "C:\\",
        foundCount: 0,
        scannedCount: 25_000,
        limitReached: "time limit",
      });
      resolveScan?.([]);
    });
    await flush();

    expect(host.textContent).toContain("stopped by limit (time limit)");
  });

  it("ignores stale out-of-order setupStatus responses after uv-sync finishes", async () => {
    let emitSetup: ((p: SetupProgress) => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onSetupProgress").mockImplementation(async (cb) => {
      emitSetup = cb;
      return () => {
        emitSetup = undefined;
      };
    });
    vi.spyOn(backend, "prepareWorkerEnv").mockResolvedValue(undefined);

    const freshMissing = await backend.setupStatus();
    const freshReady = {
      ...freshMissing,
      items: freshMissing.items.map((i) =>
        i.key === "workerEnv"
          ? {
              key: "workerEnv",
              state: "ok" as const,
              message: "The processing environment is ready.",
            }
          : i,
      ),
    };

    let resolveFirstStatus: ((s: typeof freshMissing) => void) | undefined;
    let statusCalls = 0;
    vi.spyOn(backend, "setupStatus").mockImplementation(() => {
      statusCalls += 1;
      if (statusCalls === 1) {
        return new Promise((resolve) => {
          resolveFirstStatus = resolve;
        });
      }
      return Promise.resolve(freshReady);
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="env" />
        </BackendProvider>,
      );
    });
    await flush();

    // Task finishes and triggers a second reload that resolves immediately with "ok".
    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "done",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 10,
        message: "The processing environment is ready",
      });
    });
    await flush();

    expect(host.textContent).toContain("The processing environment is ready.");

    // Now the stale first setupStatus() resolves with MISSING — it must NOT overwrite "ok".
    await act(async () => {
      resolveFirstStatus?.(freshMissing);
    });
    await flush();

    expect(host.textContent).toContain("The processing environment is ready.");
    expect(host.textContent).not.toContain("has not been created yet");
  });
  it("keeps a checking state while the report reloads after uv-sync finishes", async () => {
    let emitSetup: ((p: SetupProgress) => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onSetupProgress").mockImplementation(async (cb) => {
      emitSetup = cb;
      return () => {
        emitSetup = undefined;
      };
    });
    const missing = await backend.setupStatus();
    let resolveReload: ((s: typeof missing) => void) | undefined;
    let calls = 0;
    vi.spyOn(backend, "setupStatus").mockImplementation(() => {
      calls += 1;
      if (calls === 1) return Promise.resolve(missing);
      return new Promise((resolve) => {
        resolveReload = resolve;
      });
    });

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="env" />
        </BackendProvider>,
      );
    });
    await flush();

    await act(async () => {
      emitSetup?.({
        task: "uv-sync",
        phase: "done",
        downloadedBytes: null,
        totalBytes: null,
        elapsedSecs: 10,
        message: "The processing environment is ready",
      });
    });
    await flush();

    const labels = Array.from(host.querySelectorAll("button")).map((b) => b.textContent);
    expect(labels).not.toContain("Retry");
    expect(host.querySelector(".setup-run")).not.toBeNull();

    await act(async () => {
      resolveReload?.(missing);
    });
    await flush();
    expect(host.querySelector(".setup-run")).toBeNull();
  });

  it("does not leave an unhandled rejection when the reload after uv-sync fails", async () => {
    let emitSetup: ((p: SetupProgress) => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onSetupProgress").mockImplementation(async (cb) => {
      emitSetup = cb;
      return () => {
        emitSetup = undefined;
      };
    });
    const missing = await backend.setupStatus();
    let calls = 0;
    vi.spyOn(backend, "setupStatus").mockImplementation(() => {
      calls += 1;
      return calls === 1 ? Promise.resolve(missing) : Promise.reject(new Error("boom"));
    });
    const unhandled = vi.fn();
    process.on("unhandledRejection", unhandled);
    try {
      await act(async () => {
        root.render(
          <BackendProvider value={backend}>
            <FirstRun onClose={() => undefined} initialStep="env" />
          </BackendProvider>,
        );
      });
      await flush();
      await act(async () => {
        emitSetup?.({
          task: "uv-sync",
          phase: "done",
          downloadedBytes: null,
          totalBytes: null,
          elapsedSecs: 10,
          message: "The processing environment is ready",
        });
      });
      await flush();
      await new Promise((r) => setTimeout(r, 10));
      expect(unhandled).not.toHaveBeenCalled();
      expect(host.querySelector(".setup-run")).toBeNull();
    } finally {
      process.off("unhandledRejection", unhandled);
    }
  });

  it("ignores a limit event that arrives after the scan was cancelled", async () => {
    let emitScan: ((p: ModelScanProgress) => void) | undefined;
    let resolveScan: ((files: GgufFile[]) => void) | undefined;
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "onModelScanProgress").mockImplementation(async (cb) => {
      emitScan = cb;
      return () => {
        emitScan = undefined;
      };
    });
    vi.spyOn(backend, "findGgufModels").mockImplementation(
      () =>
        new Promise<GgufFile[]>((resolve) => {
          resolveScan = resolve;
        }),
    );
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="llm" />
        </BackendProvider>,
      );
    });
    await flush();
    await act(async () => {
      button("Find model files").click();
    });
    await flush();
    await act(async () => {
      button("Cancel scan").click();
    });
    await act(async () => {
      emitScan?.({
        currentDir: "C:\\",
        foundCount: 0,
        scannedCount: 10,
        limitReached: "time limit",
      });
      resolveScan?.([]);
    });
    await flush();
    expect(host.textContent).not.toContain("stopped by limit");
  });
});

describe("FirstRun wizard: automatic model search", () => {
  const FOUND = ["D:\\Models\\first.gguf", "D:\\Models\\second.gguf"];

  async function setupAuto(opts: MockOptions = {}, strict = false) {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh", ...opts });
    const base = await backend.autoDetectModels();
    let resolve: (() => void) | undefined;
    const spy = vi.spyOn(backend, "autoDetectModels").mockImplementation(
      () =>
        new Promise((done) => {
          resolve = () => done({ ...base, llmModels: FOUND });
        }),
    );
    const scanSpy = vi.spyOn(backend, "findGgufModels");
    const wizard = (
      <BackendProvider value={backend}>
        <FirstRun onClose={() => undefined} initialStep="llm" />
      </BackendProvider>
    );
    await act(async () => {
      root.render(strict ? <StrictMode>{wizard}</StrictMode> : wizard);
    });
    await flush();
    const finish = async () => {
      await act(async () => {
        resolve?.();
      });
      await flush();
    };
    return { backend, spy, scanSpy, finish };
  }

  function pathInput(): HTMLInputElement {
    const label = Array.from(host.querySelectorAll("label")).find((l) =>
      l.textContent?.startsWith("Path of the model file"),
    );
    return label!.querySelector("input")!;
  }

  async function type(value: string) {
    await act(async () => {
      const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      set.call(pathInput(), value);
      pathInput().dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  it("searches once, preselects the first model and saves nothing", async () => {
    const { backend, spy, scanSpy, finish } = await setupAuto();
    const save = vi.spyOn(backend, "saveProcessingSettings");
    expect(host.querySelector('[aria-label="Looking for installed models"]')).not.toBeNull();
    await finish();
    expect(spy).toHaveBeenCalledTimes(1);
    expect(scanSpy).not.toHaveBeenCalled();
    expect(pathInput().value).toBe(FOUND[0]);
    expect(host.querySelectorAll("input[name=llm-file]")).toHaveLength(2);
    expect(save).not.toHaveBeenCalled();
    expect(host.querySelector('[aria-label="Looking for installed models"]')).toBeNull();
  });

  it("works under StrictMode and searches only once", async () => {
    const { spy, finish } = await setupAuto({}, true);
    await finish();
    expect(spy).toHaveBeenCalledTimes(1);
    expect(pathInput().value).toBe(FOUND[0]);
  });

  it("does not replace a path the user typed", async () => {
    const { finish } = await setupAuto();
    await type("E:\\mine.gguf");
    await type("");
    await finish();
    expect(pathInput().value).toBe("");
  });

  it.each(["Find model files", "Choose folder to scan"])(
    "ignores a late result after %s",
    async (label) => {
      const { scanSpy, finish } = await setupAuto({ pick: { folder: null } });
      scanSpy.mockResolvedValue([]);
      expect(button(label).disabled).toBe(false);
      await act(async () => {
        button(label).click();
      });
      await flush();
      await finish();
      expect(pathInput().value).toBe("");
      expect(host.querySelectorAll("input[name=llm-file]")).toHaveLength(0);
      expect(host.querySelector('[aria-label="Looking for installed models"]')).toBeNull();
    },
  );

  it("does not search when reports are skipped", async () => {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    const settings = await backend.getProcessingSettings();
    await backend.saveProcessingSettings({ ...settings, skipReports: true });
    const spy = vi.spyOn(backend, "autoDetectModels");
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <FirstRun onClose={() => undefined} initialStep="llm" />
        </BackendProvider>,
      );
    });
    await flush();
    expect(spy).not.toHaveBeenCalled();
  });

  async function click(label: string) {
    await act(async () => {
      button(label).click();
    });
    await flush();
  }

  async function goToStep(title: string) {
    await act(async () => {
      Array.from(host.querySelectorAll<HTMLButtonElement>(".setup-steps button"))
        .find((b) => b.textContent?.includes(title))!
        .click();
    });
    await flush();
  }

  const listed = () => host.querySelectorAll("input[name=llm-file]").length;

  async function render(
    backend: ReturnType<typeof createMockBackend>,
    step: StepId,
    strict = false,
  ) {
    const wizard = (
      <BackendProvider value={backend}>
        <FirstRun onClose={() => undefined} initialStep={step} />
      </BackendProvider>
    );
    await act(async () => {
      root.render(strict ? <StrictMode>{wizard}</StrictMode> : wizard);
    });
    await flush();
  }

  it.each(["Find model files", "Choose folder to scan", "Skip reports for now"])(
    "does not start the search when %s is used before the report is loaded",
    async (label) => {
      const backend = createMockBackend({ clockRate: 0, setup: "fresh", pick: { folder: null } });
      const status = await backend.setupStatus();
      let release: (() => void) | undefined;
      vi.spyOn(backend, "setupStatus").mockImplementationOnce(
        () =>
          new Promise((done) => {
            release = () => done(status);
          }),
      );
      vi.spyOn(backend, "findGgufModels").mockResolvedValue([]);
      const spy = vi.spyOn(backend, "autoDetectModels");
      await render(backend, "llm");
      await click(label);
      await act(async () => {
        release?.();
      });
      await flush();
      expect(spy).not.toHaveBeenCalled();
    },
  );

  it.each(["Skip reports for now", "Download default model", "Use this model"])(
    "ignores a late result after %s",
    async (label) => {
      const { backend, finish } = await setupAuto();
      vi.spyOn(backend, "downloadLanguageModel").mockResolvedValue(undefined);
      if (label === "Use this model") await type("E:\\mine.txt");
      await click(label);
      await finish();
      expect(listed()).toBe(0);
      expect(host.querySelector('[aria-label="Looking for installed models"]')).toBeNull();
    },
  );

  it("does not search when the step is opened during a model download", async () => {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    let emit: ((p: SetupProgress) => void) | undefined;
    vi.spyOn(backend, "onSetupProgress").mockImplementation(async (cb) => {
      emit = cb;
      return () => undefined;
    });
    const spy = vi.spyOn(backend, "autoDetectModels");
    await render(backend, "welcome");
    await act(async () => {
      emit?.({
        task: "language-model",
        phase: "progress",
        downloadedBytes: 1,
        totalBytes: 10,
        elapsedSecs: 1,
        message: "Downloading",
      });
    });
    await goToStep("Language model");
    expect(spy).not.toHaveBeenCalled();
  });

  it("drops the result of a search whose step was left", async () => {
    const { spy, finish } = await setupAuto();
    await goToStep("Welcome");
    spy.mockImplementation(() => new Promise(() => undefined));
    await goToStep("Language model");
    await finish();
    expect(listed()).toBe(0);
    expect(pathInput().value).toBe("");
  });

  it("searches once under StrictMode when the report is already loaded", async () => {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    const spy = vi.spyOn(backend, "autoDetectModels");
    await render(backend, "welcome", true);
    await goToStep("Language model");
    expect(spy).toHaveBeenCalledTimes(1);
    expect(listed()).toBe(2);
    expect(pathInput().value).not.toBe("");
  });

  async function withModelPath(modelPath: string) {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    const settings = await backend.getProcessingSettings();
    await backend.saveProcessingSettings({
      ...settings,
      llm: settings.llm && {
        ...settings.llm,
        managed: { ...settings.llm.managed, modelPath },
      },
    });
    return backend;
  }

  it("does not search when a model path is set", async () => {
    const backend = await withModelPath("E:\\chosen.gguf");
    const spy = vi.spyOn(backend, "autoDetectModels");
    await render(backend, "llm");
    expect(spy).not.toHaveBeenCalled();
  });

  it("treats a whitespace-only model path as empty", async () => {
    const backend = await withModelPath("   ");
    // The application reports a blank path as missing; the mock backend does not.
    const fresh = createMockBackend({ clockRate: 0, setup: "fresh" });
    vi.spyOn(backend, "setupStatus").mockResolvedValue(await fresh.setupStatus());
    const spy = vi.spyOn(backend, "autoDetectModels");
    await render(backend, "llm");
    expect(spy).toHaveBeenCalledTimes(1);
    expect(host.textContent).not.toContain("In use:");
  });

  it.each(["ok", "working"] as const)("does not search when the item is %s", async (state) => {
    const backend = createMockBackend({ clockRate: 0, setup: "fresh" });
    const status = await backend.setupStatus();
    vi.spyOn(backend, "setupStatus").mockResolvedValue({
      ...status,
      items: status.items.map((i) => (i.key === "llmModel" ? { ...i, state } : i)),
    });
    const spy = vi.spyOn(backend, "autoDetectModels");
    await render(backend, "llm");
    expect(spy).not.toHaveBeenCalled();
  });
});
