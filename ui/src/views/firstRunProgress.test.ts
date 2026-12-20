import { describe, expect, it } from "vitest";
import type { SetupProgress } from "../ipc/types";
import {
  OFFLINE_MESSAGE,
  SETUP_TIME_NOTE,
  describeSetupProgress,
  formatCancelledMessage,
  formatElapsed,
  formatFailureMessage,
  formatMb,
  formatModelProgress,
  formatScanLimitNotice,
  formatScanProgress,
  formatSetupProgress,
  isBusyError,
  isNetworkFailure,
  isTaskActive,
  progressPercent,
  taskActionForPhase,
} from "./firstRunProgress";

const MB = 1024 * 1024;

function progress(overrides: Partial<SetupProgress> = {}): SetupProgress {
  return {
    task: "uv-sync",
    phase: "progress",
    downloadedBytes: null,
    totalBytes: null,
    elapsedSecs: 0,
    message: "",
    ...overrides,
  };
}

describe("progressPercent", () => {
  it("computes clamped integer percentages when totalBytes is positive", () => {
    expect(progressPercent(0, 200 * MB)).toBe(0);
    expect(progressPercent(80 * MB, 200 * MB)).toBe(40);
    expect(progressPercent(200 * MB, 200 * MB)).toBe(100);
    expect(progressPercent(250 * MB, 200 * MB)).toBe(100);
    expect(progressPercent(-10, 200 * MB)).toBe(0);
  });

  it("returns null when downloadedBytes or totalBytes is unknown or non-positive", () => {
    expect(progressPercent(null, 200 * MB)).toBeNull();
    expect(progressPercent(80 * MB, null)).toBeNull();
    expect(progressPercent(80 * MB, 0)).toBeNull();
    expect(progressPercent(80 * MB, -5)).toBeNull();
  });
});

describe("formatMb and formatElapsed", () => {
  it("formats byte counts in MB", () => {
    expect(formatMb(0)).toBe("0 MB");
    expect(formatMb(512 * 1024)).toBe("0.5 MB");
    expect(formatMb(120 * MB)).toBe("120 MB");
    expect(formatMb(2048 * MB)).toBe("2048 MB");
  });

  it("formats elapsed seconds as seconds or minutes and seconds", () => {
    expect(formatElapsed(0)).toBe("0s");
    expect(formatElapsed(12)).toBe("12s");
    expect(formatElapsed(65)).toBe("1m 05s");
    expect(formatElapsed(600)).toBe("10m 00s");
  });
});

describe("formatSetupProgress and describeSetupProgress", () => {
  it("shows stage, percent and MB when totalBytes is known", () => {
    expect(
      formatSetupProgress(
        progress({
          task: "llama-server",
          downloadedBytes: 80 * MB,
          totalBytes: 200 * MB,
          elapsedSecs: 5,
          message: "Downloading llama-server",
        }),
      ),
    ).toBe("Downloading llama-server 40% (80 MB / 200 MB)");
  });

  it("extracts uv-sync stage, package detail, and real percentage from byte counts or package counts", () => {
    expect(
      formatSetupProgress(
        progress({
          task: "uv-sync",
          downloadedBytes: 100 * MB,
          totalBytes: 200 * MB,
          elapsedSecs: 9,
          message: "Downloading torch 100 MiB / 200 MiB",
        }),
      ),
    ).toBe("Downloading packages 50%: torch (100 MB / 200 MB)");

    expect(
      formatSetupProgress(
        progress({
          task: "uv-sync",
          downloadedBytes: null,
          totalBytes: null,
          elapsedSecs: 0,
          message: "Installing packages (42/100): torch",
        }),
      ),
    ).toBe("Installing packages 42%: torch");

    expect(
      describeSetupProgress(
        progress({
          task: "uv-sync",
          downloadedBytes: null,
          totalBytes: null,
          elapsedSecs: 12,
          message: "Installing packages (42/100): torch",
        }),
      ),
    ).toEqual({ stage: "Installing packages", detail: "torch", percent: 42 });
  });

  it("keeps indeterminate progress (null percent) when uv-sync has no real percentage", () => {
    const resolved = describeSetupProgress(
      progress({
        task: "uv-sync",
        elapsedSecs: 6,
        message: "Resolved 120 packages in 1.2s",
      }),
    );
    expect(resolved).toEqual({ stage: "Resolving packages", detail: null, percent: null });
    expect(
      formatSetupProgress(
        progress({
          task: "uv-sync",
          elapsedSecs: 6,
          message: "Resolved 120 packages in 1.2s",
        }),
      ),
    ).toBe("Resolving packages · 6s");

    const installedPkg = describeSetupProgress(
      progress({
        task: "uv-sync",
        elapsedSecs: 18,
        message: "+ torch==2.5.1",
      }),
    );
    expect(installedPkg).toEqual({ stage: "Installing packages", detail: "torch", percent: null });
    expect(
      formatSetupProgress(
        progress({
          task: "uv-sync",
          elapsedSecs: 18,
          message: "+ torch==2.5.1",
        }),
      ),
    ).toBe("Installing packages: torch · 18s");
  });

  it("shows stage, MB downloaded and elapsed time when totalBytes is unknown", () => {
    expect(
      formatSetupProgress(
        progress({
          task: "uv-sync",
          downloadedBytes: 120 * MB,
          totalBytes: null,
          elapsedSecs: 74,
          message: "Downloading packages",
        }),
      ),
    ).toBe("Downloading packages · 120 MB downloaded · 1m 14s");
  });

  it("formats verifying, done, cancelled and failed phases and never treats retry count as percent", () => {
    expect(formatSetupProgress(progress({ phase: "verifying", message: "Checking SHA256" }))).toBe(
      "Checking SHA256",
    );
    expect(formatSetupProgress(progress({ phase: "done", message: "Ready" }))).toBe("Ready");
    expect(formatSetupProgress(progress({ phase: "cancelled", message: "Cancelled." }))).toBe(
      "Cancelled.",
    );
    expect(
      formatSetupProgress(
        progress({ phase: "failed", message: "Network error: no internet connection." }),
      ),
    ).toBe(OFFLINE_MESSAGE);
    expect(formatSetupProgress(progress({ phase: "failed", message: "Disk full" }))).toBe(
      "Disk full",
    );
    const retryProgress = progress({
      task: "uv-sync",
      phase: "progress",
      downloadedBytes: null,
      totalBytes: null,
      elapsedSecs: 15,
      message: "Network error, retrying (2/3)...",
    });
    expect(describeSetupProgress(retryProgress).percent).toBeNull();
    expect(formatSetupProgress(retryProgress)).toBe("Network error, retrying (2/3)... · 15s");
  });

  it("handles fractional percents, ignores >100%, invalid ratios, retry/date text, and does not duplicate explicit percent", () => {
    // Fractional percent is rounded rather than turning "42.5%" into 5%.
    const frac = progress({
      task: "speech-models",
      message: "Downloading Whisper 42.5%",
      elapsedSecs: 0,
    });
    expect(describeSetupProgress(frac)).toEqual({
      stage: "Downloading Whisper 42.5%",
      detail: null,
      percent: 43,
    });
    expect(formatSetupProgress(frac)).toBe("Downloading Whisper 42.5%");

    // Explicit percent in non-uv message is not appended twice.
    const explicitNonUv = progress({
      task: "speech-models",
      message: "Downloading Whisper 42%",
      elapsedSecs: 5,
    });
    expect(describeSetupProgress(explicitNonUv).percent).toBe(42);
    expect(formatSetupProgress(explicitNonUv)).toBe("Downloading Whisper 42% · 5s");

    // >100% is ignored.
    expect(
      describeSetupProgress(progress({ task: "speech-models", message: "Downloading 150%" }))
        .percent,
    ).toBeNull();

    // Invalid ratios (0/0, 5/3) are ignored.
    expect(
      describeSetupProgress(progress({ task: "uv-sync", message: "Installing packages (0/0)" }))
        .percent,
    ).toBeNull();
    expect(
      describeSetupProgress(progress({ task: "uv-sync", message: "Installing packages (5/3)" }))
        .percent,
    ).toBeNull();

    // Retry/attempt/try variants, dates, and non-uv ratios must never fake a percentage.
    for (const msg of ["Retry 2/3", "Attempt 1/3", "Try 2/5", "Updated 04/12"]) {
      expect(
        describeSetupProgress(progress({ task: "uv-sync", message: msg })).percent,
        msg,
      ).toBeNull();
    }
    expect(
      describeSetupProgress(
        progress({ task: "language-model", message: "Downloading model (2/5)" }),
      ).percent,
    ).toBeNull();
  });

  it("extracts package name from 'Building wheel for <pkg>' and ignores generic wheel/distribution words", () => {
    expect(
      describeSetupProgress(progress({ task: "uv-sync", message: "Building wheel for torch" })),
    ).toEqual({ stage: "Building packages", detail: "torch", percent: null });

    expect(
      describeSetupProgress(
        progress({ task: "uv-sync", message: "Building source distribution for numpy==1.26.4" }),
      ),
    ).toEqual({ stage: "Building packages", detail: "numpy", percent: null });

    expect(
      describeSetupProgress(progress({ task: "uv-sync", message: "Building wheels (2/5)" })),
    ).toEqual({ stage: "Building packages", detail: null, percent: 40 });
  });
});

describe("structured uv-sync progress", () => {
  it("uses the stage label and percent fields, not the message text", () => {
    const p = progress({
      message: "Downloading packages 37/120 (42%) · torch 2.4 GB",
      stage: "downloading",
      percent: 61,
      itemsDone: 37,
      itemsTotal: 120,
      detail: "torch 2.4 GB",
      elapsedSecs: 185,
    });
    expect(describeSetupProgress(p)).toEqual({
      stage: "Downloading packages",
      detail: "torch 2.4 GB",
      percent: 61,
    });
    expect(formatSetupProgress(p)).toBe("Downloading packages 61% (37/120): torch 2.4 GB · 3m 05s");
  });

  it("shows downloaded/total bytes in structured progress when present", () => {
    const GB = 1024 * 1024 * 1024;
    const withTotal = progress({
      stage: "downloading",
      percent: 25,
      itemsDone: 10,
      itemsTotal: 113,
      downloadedBytes: 720 * MB,
      totalBytes: Math.round(2.8 * GB),
      elapsedSecs: 45,
      message: "Downloading packages 10/113 (25%)",
    });
    expect(formatSetupProgress(withTotal)).toBe(
      "Downloading packages 25% (10/113) · 720 MB / 2.8 GB · 45s",
    );

    const gbDownloaded = progress({
      stage: "downloading",
      percent: 50,
      itemsDone: 40,
      itemsTotal: 113,
      downloadedBytes: Math.round(1.4 * GB),
      totalBytes: Math.round(2.8 * GB),
      elapsedSecs: 0,
      message: "Downloading packages",
    });
    expect(formatSetupProgress(gbDownloaded)).toBe(
      "Downloading packages 50% (40/113) · 1.4 GB / 2.8 GB",
    );

    const unknownTotal = progress({
      stage: "python",
      percent: 1,
      downloadedBytes: 18 * MB,
      totalBytes: null,
      elapsedSecs: 4,
      message: "Preparing Python",
    });
    expect(formatSetupProgress(unknownTotal)).toBe("Preparing Python 1% · 18 MB downloaded · 4s");
  });

  it("keeps the bar indeterminate when the stage is known but the percent is not", () => {
    const p = progress({
      stage: "installing",
      percent: null,
      itemsDone: 42,
      itemsTotal: null,
      message: "Installing packages (42 so far)",
      elapsedSecs: 12,
    });
    expect(describeSetupProgress(p)).toEqual({
      stage: "Installing packages",
      detail: null,
      percent: null,
    });
    expect(formatSetupProgress(p)).toBe("Installing packages (42 so far) · 12s");
  });

  it("labels every stage and shows the retry message as it is", () => {
    const labels: Array<[NonNullable<SetupProgress["stage"]>, string]> = [
      ["python", "Preparing Python"],
      ["planning", "Checking what to install"],
      ["downloading", "Downloading packages"],
      ["installing", "Installing packages"],
      ["verifying", "Verifying environment"],
    ];
    for (const [stage, label] of labels) {
      expect(describeSetupProgress(progress({ stage, message: "x" })).stage).toBe(label);
    }
    const retry = progress({
      stage: "retrying",
      percent: 40,
      message: "Network error, retrying (2/4)...",
      elapsedSecs: 70,
    });
    expect(formatSetupProgress(retry)).toBe("Network error, retrying (2/4)... · 1m 10s");
    expect(describeSetupProgress(retry).percent).toBe(40);
  });

  it("clamps out-of-range percent and ignores non-numeric values", () => {
    expect(describeSetupProgress(progress({ stage: "installing", percent: 140 })).percent).toBe(
      100,
    );
    expect(describeSetupProgress(progress({ stage: "installing", percent: -3 })).percent).toBe(0);
    expect(describeSetupProgress(progress({ stage: "installing", percent: null })).percent).toBe(
      null,
    );
  });

  it("never shows a negative item counter", () => {
    const p = progress({ stage: "installing", itemsDone: -1, itemsTotal: 10 });
    expect(formatSetupProgress(p)).toBe("Installing packages");
  });

  it("keeps the message parsing for events without a stage", () => {
    expect(
      describeSetupProgress(
        progress({ message: "Installing packages (42/100): torch", stage: null }),
      ),
    ).toEqual({ stage: "Installing packages", detail: "torch", percent: 42 });
    const llama = progress({
      task: "llama-server",
      message: "Downloading llama-server",
      downloadedBytes: 80 * MB,
      totalBytes: 200 * MB,
    });
    expect(describeSetupProgress(llama).percent).toBe(40);
    const model = progress({ task: "language-model", message: "Downloading language model" });
    expect(describeSetupProgress(model)).toEqual({
      stage: "Downloading language model",
      detail: null,
      percent: null,
    });
  });
});

describe("formatModelProgress", () => {
  it("uses indeterminate progress when fraction is 0 or missing and shows percent when real", () => {
    expect(formatModelProgress(0, "Starting")).toEqual({ percent: null, text: "Starting" });
    expect(formatModelProgress(null, "")).toEqual({ percent: null, text: "Downloading..." });
    expect(formatModelProgress(-0.2, "Starting")).toEqual({ percent: null, text: "Starting" });
    expect(formatModelProgress(Number.NaN, "Starting")).toEqual({
      percent: null,
      text: "Starting",
    });
    expect(formatModelProgress(1.5, "Downloading Whisper")).toEqual({
      percent: 100,
      text: "Downloading Whisper 100%",
    });
    expect(formatModelProgress(0.001, "Downloading Whisper")).toEqual({
      percent: 1,
      text: "Downloading Whisper 1%",
    });
    expect(formatModelProgress(0.42, "Downloading Whisper")).toEqual({
      percent: 42,
      text: "Downloading Whisper 42%",
    });
    expect(formatModelProgress(0.42, "Downloading Whisper (42%)")).toEqual({
      percent: 42,
      text: "Downloading Whisper (42%)",
    });
  });
});

describe("formatScanProgress", () => {
  it("formats null, single-model, and multi-model scan progress", () => {
    expect(formatScanProgress(null)).toBe("Scanning for model files...");
    expect(formatScanProgress({ currentDir: "D:\\Models", foundCount: 1, scannedCount: 12 })).toBe(
      "Scanning D:\\Models · 1 model found",
    );
    expect(formatScanProgress({ currentDir: "E:\\AI", foundCount: 3, scannedCount: 40 })).toBe(
      "Scanning E:\\AI · 3 models found",
    );
    expect(formatScanProgress({ currentDir: "   ", foundCount: 0, scannedCount: 5 })).toBe(
      "Scanning for model files · 0 models found",
    );
  });

  it("formats clear scan-stopped-by-limit notices for both empty and partial results", () => {
    expect(formatScanLimitNotice("time limit", 0)).toBe(
      "No .gguf model files found before the scan stopped by limit (time limit). Choose a more specific folder to scan.",
    );
    expect(formatScanLimitNotice("entry limit", 2)).toBe(
      "Scan stopped by limit (entry limit). Showing partial results — choose a more specific folder to search deeper.",
    );
  });

  it("maps Preparing the processing environment and Verifying environment 100% cleanly", () => {
    expect(
      describeSetupProgress(
        progress({ task: "uv-sync", message: "Preparing the processing environment" }),
      ),
    ).toEqual({ stage: "Preparing environment", detail: null, percent: null });
    expect(
      describeSetupProgress(progress({ task: "uv-sync", message: "Verifying environment 100%" })),
    ).toEqual({ stage: "Verifying environment", detail: null, percent: 100 });
  });
});

describe("network failure detection and setup note", () => {
  it("maps network errors to the plain offline message and keeps other errors", () => {
    expect(isNetworkFailure("DNS lookup failed: could not resolve host")).toBe(true);
    expect(isNetworkFailure("Request timed out")).toBe(true);
    expect(isNetworkFailure("Checksum mismatch")).toBe(false);
    expect(formatFailureMessage("Offline: failed to connect")).toBe(OFFLINE_MESSAGE);
    expect(formatFailureMessage("Checksum mismatch")).toBe("Checksum mismatch");
    expect(formatFailureMessage("   ")).toBe("The setup task failed.");
    expect(SETUP_TIME_NOTE).toContain("Keep the PC on.");

    for (const nonNetwork of [
      "Failed to download `foo==1.0` | HTTP status client error (404 Not Found)",
      "Failed to fetch package: 403 Forbidden",
      "Failed to download `torch`: There is not enough space on the disk. (os error 112)",
      "certificate verify failed: self-signed certificate",
      "Failed to download and build `native-ext==1.0`",
      "failed building wheel for dnspython",
      "openssl headers missing",
      "wheel for async-timeout corrupted",
      "creating the environment took longer than two hours and was stopped; run it again to continue",
    ]) {
      expect(isNetworkFailure(nonNetwork), nonNetwork).toBe(false);
    }
  });

  it("matches exact network failure strings from Rust downloads.rs", () => {
    const messages = [
      "could not reach github.com; check your internet connection and retry",
      "connection to github.com was interrupted; you can retry to resume",
      "secure connection to huggingface.co failed; check your network or system clock",
      "download from huggingface.co was interrupted; you can retry to resume",
      "download from github.com timed out; you can retry",
    ];
    for (const msg of messages) {
      expect(isNetworkFailure(msg)).toBe(true);
      expect(formatFailureMessage(msg)).toBe(OFFLINE_MESSAGE);
    }
  });
  it("recognises the Windows and HTTP transport errors that the backend retries", () => {
    const messages = [
      "error sending request for url (https://pypi.org/): os error 10054",
      "connection was forcibly closed by the remote host",
      "http2 error: stream error received",
      "request failed: body write aborted",
      "unexpected end of file",
      "failed to lookup address information",
      "429 Too Many Requests",
      "503 Service Unavailable",
    ];
    for (const msg of messages) {
      expect(isNetworkFailure(msg), msg).toBe(true);
    }
    expect(isNetworkFailure("failed (os error 32): file in use")).toBe(false);
  });
});

describe("phase-to-button logic", () => {
  it("identifies active phases", () => {
    expect(isTaskActive("started")).toBe(true);
    expect(isTaskActive("progress")).toBe(true);
    expect(isTaskActive("verifying")).toBe(true);
    expect(isTaskActive("done")).toBe(false);
    expect(isTaskActive("failed")).toBe(false);
    expect(isTaskActive("cancelled")).toBe(false);
    expect(isTaskActive(null)).toBe(false);
  });

  it("maps every phase and readiness state to the right button action", () => {
    expect(taskActionForPhase(null, false)).toBe("start");
    expect(taskActionForPhase(null, true)).toBe("none");
    expect(taskActionForPhase("started", false)).toBe("cancel");
    expect(taskActionForPhase("progress", false)).toBe("cancel");
    expect(taskActionForPhase("verifying", false)).toBe("cancel");
    expect(taskActionForPhase("failed", false)).toBe("retry");
    expect(taskActionForPhase("failed", true)).toBe("none");
    expect(taskActionForPhase("cancelled", false)).toBe("retry");
    expect(taskActionForPhase("cancelled", true)).toBe("none");
    expect(taskActionForPhase("done", false)).toBe("retry");
    expect(taskActionForPhase("done", true)).toBe("none");
  });

  it("detects busy IPC errors and ensures cancelled text ends with a period", () => {
    expect(isBusyError({ code: "busy", message: "already running" })).toBe(true);
    expect(isBusyError({ code: "internal", message: "busy" })).toBe(false);
    expect(isBusyError(new Error("busy"))).toBe(false);
    expect(isBusyError(null)).toBe(false);
    expect(formatCancelledMessage(undefined)).toBe("Cancelled.");
    expect(formatCancelledMessage("Cancelled.")).toBe("Cancelled.");
    expect(
      formatCancelledMessage("Environment preparation was cancelled; you can resume later"),
    ).toBe("Environment preparation was cancelled; you can resume later.");
  });
});
