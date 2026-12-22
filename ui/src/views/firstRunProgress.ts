import type { ModelScanProgress, SetupPhase, SetupProgress, SetupStage } from "../ipc/types";

export const SETUP_TIME_NOTE =
  "This takes 10-30 minutes and needs about 8 GB of free space. Keep the PC on.";

export const OFFLINE_MESSAGE =
  "No internet connection. Connect and press Retry; the download continues where it stopped.";

export type TaskAction = "start" | "cancel" | "retry" | "none";

const NON_NETWORK_ERROR_RE =
  /no space left|disk full|not enough space on the disk|os error 112|permission denied|access is denied|failed to download and build|took longer than two hours|certificate|verify failed|unknown issuer|self-signed|401 unauthorized|403 forbidden|404 not found|client error \(40[134]|status(?: code)?:?\s*40[134]\b/i;

const NETWORK_ERROR_RE =
  /offline|no internet|no network|network error|connection refused|connection reset|connection aborted|connection closed|broken pipe|unexpected eof|early eof|incomplete message|\bdns\b|\btimed out\b|\b(?:operation|request|read|connect|connection|gateway)\s+timeout\b|network is unreachable|host is unreachable|failed to connect|could not resolve|could not reach|bad gateway|service unavailable|connection to .+ was interrupted|download from .+ was interrupted|secure connection to .+ failed|os error 1005[34]|os error 10060|os error 10051|os error 11001|os error 10061|forcibly closed|reset by peer|http2 error|h2 protocol error|error sending request|body write aborted|channel closed|unexpected end of file|incomplete chunked|stream error|error decoding response body|error reading a body|failed to lookup address|temporary failure in name resolution|no such host|request failed after|client error \(connect\)|too many requests|http status server error|\b50[0234] (?:internal server error|bad gateway|service unavailable|gateway timeout)/i;

/** Whether a setup task is currently running and can be cancelled. */
export function isTaskActive(phase: SetupPhase | null | undefined): boolean {
  return phase === "started" || phase === "progress" || phase === "verifying";
}

/** True when a backend error indicates that a setup task is already running. */
export function isBusyError(e: unknown): boolean {
  if (typeof e === "object" && e !== null && "code" in e) {
    return (e as { code: unknown }).code === "busy";
  }
  return false;
}

/** Which primary button to show for a setup task based on its phase and readiness. */
export function taskActionForPhase(
  phase: SetupPhase | null | undefined,
  ready: boolean,
): TaskAction {
  if (isTaskActive(phase)) return "cancel";
  if (ready) return "none";
  if (phase === "failed" || phase === "cancelled" || phase === "done") return "retry";
  return "start";
}

/** Ensures a cancelled status sentence ends with terminal punctuation. */
export function formatCancelledMessage(message: string | undefined): string {
  const trimmed = (message ?? "").trim();
  if (trimmed === "") return "Cancelled.";
  return /[.!?]$/.test(trimmed) ? trimmed : `${trimmed}.`;
}

/** Percentage (0..100) when both downloaded and total byte counts are known. */
export function progressPercent(
  downloadedBytes: number | null,
  totalBytes: number | null,
): number | null {
  if (downloadedBytes === null || totalBytes === null || totalBytes <= 0) return null;
  return Math.max(0, Math.min(100, Math.round((downloadedBytes / totalBytes) * 100)));
}

/** Formats a byte count in megabytes for setup progress lines. */
export function formatMb(bytes: number): string {
  const mb = Math.max(0, bytes) / (1024 * 1024);
  if (mb > 0 && mb < 1) return `${mb.toFixed(1)} MB`;
  return `${Math.round(mb)} MB`;
}

/** Formats elapsed seconds as `12s` or `2m 05s`. */
export function formatElapsed(elapsedSecs: number): string {
  const total = Math.max(0, Math.floor(elapsedSecs));
  const mins = Math.floor(total / 60);
  const secs = total % 60;
  if (mins === 0) return `${secs}s`;
  return `${mins}m ${String(secs).padStart(2, "0")}s`;
}

/** True when a failure message indicates a network or offline error. */
export function isNetworkFailure(message: string): boolean {
  if (NON_NETWORK_ERROR_RE.test(message)) return false;
  return NETWORK_ERROR_RE.test(message);
}

/** Plain user-facing failure text, replacing raw network errors with the offline message. */
export function formatFailureMessage(message: string): string {
  if (isNetworkFailure(message)) return OFFLINE_MESSAGE;
  const trimmed = message.trim();
  return trimmed !== "" ? trimmed : "The setup task failed.";
}

export interface SetupProgressDisplay {
  stage: string;
  detail: string | null;
  percent: number | null;
}

const RETRY_MESSAGE_RE = /\b(?:retrying|retry|attempt|try)\b/i;
const EXPLICIT_PERCENT_RE = /(?:^|[^\d.])(\d{1,3}(?:\.\d+)?)%/;
const COUNT_RATIO_RE = /(?:^|[\s(])(\d+)\s*\/\s*(\d+)(?:[\s):]|$)/;
const UV_RATIO_CONTEXT_RE =
  /^(?:Download(?:ing|ed)|Build(?:ing|t)|Prepar(?:ing|ed)|Install(?:ing|ed)|Resolv(?:ing|ed)|Audit(?:ing|ed)|Unpack(?:ing|ed))\b/i;
const GENERIC_UV_WORDS = new Set([
  "packages",
  "package",
  "wheel",
  "wheels",
  "distribution",
  "distributions",
  "source",
  "from",
  "in",
  "to",
  "at",
  "for",
  "of",
]);

function extractPackageDetail(raw: string): string | null {
  const token = raw.trim().replace(/^['"`]+|['"`,:;()]+$/g, "");
  if (token === "" || /^\d/.test(token)) return null;
  const name = token.split(/[=<>!~]/)[0]?.trim() ?? "";
  if (name === "" || GENERIC_UV_WORDS.has(name.toLowerCase())) return null;
  return name;
}

function parsePercentFromMessage(message: string, allowRatio: boolean): number | null {
  if (RETRY_MESSAGE_RE.test(message)) return null;
  const pctMatch = EXPLICIT_PERCENT_RE.exec(message);
  if (pctMatch) {
    const val = Number(pctMatch[1]);
    if (Number.isFinite(val) && val >= 0 && val <= 100) {
      return Math.round(val);
    }
  }
  if (allowRatio && UV_RATIO_CONTEXT_RE.test(message)) {
    const ratioMatch = COUNT_RATIO_RE.exec(message);
    if (ratioMatch) {
      const done = Number(ratioMatch[1]);
      const total = Number(ratioMatch[2]);
      if (
        Number.isFinite(done) &&
        Number.isFinite(total) &&
        total > 0 &&
        done >= 0 &&
        done <= total
      ) {
        return Math.max(0, Math.min(100, Math.round((done / total) * 100)));
      }
    }
  }
  return null;
}

function parseUvStage(message: string): { stage: string; detail: string | null } {
  const trimmed = message.trim();
  if (trimmed === "") return { stage: "Preparing environment", detail: null };
  if (RETRY_MESSAGE_RE.test(trimmed)) return { stage: trimmed, detail: null };
  if (/^Using\s+C?Python\b/i.test(trimmed)) {
    return { stage: "Preparing Python environment", detail: null };
  }
  if (/^Creating\s+virtual\s+environment\b/i.test(trimmed)) {
    return { stage: "Creating virtual environment", detail: null };
  }
  if (/^Resolv(?:ing|ed)\b/i.test(trimmed)) {
    return { stage: "Resolving packages", detail: null };
  }
  const plusPkg = /^\+\s+(\S+)/.exec(trimmed);
  if (plusPkg) {
    return { stage: "Installing packages", detail: extractPackageDetail(plusPkg[1]) };
  }
  const colonDetail = /:\s*([^\s(]+)\s*$/.exec(trimmed);
  const trailingPkg = colonDetail ? extractPackageDetail(colonDetail[1]) : null;
  const forDetail = /\bfor\s+([^\s(:]+)/i.exec(trimmed);
  const forPkg = forDetail ? extractPackageDetail(forDetail[1]) : null;

  const downloading = /^Downloading\s+(\S+)/i.exec(trimmed);
  if (downloading) {
    return {
      stage: "Downloading packages",
      detail: extractPackageDetail(downloading[1]) ?? forPkg ?? trailingPkg,
    };
  }
  if (/^Downloaded\b/i.test(trimmed)) {
    return { stage: "Downloading packages", detail: trailingPkg ?? forPkg };
  }
  const building = /^Build(?:ing|t)\s+(\S+)/i.exec(trimmed);
  if (building) {
    return {
      stage: "Building packages",
      detail: extractPackageDetail(building[1]) ?? forPkg ?? trailingPkg,
    };
  }
  if (/^Prepar(?:ing|ed)\s+the\s+processing\s+environment\b/i.test(trimmed)) {
    return { stage: "Preparing environment", detail: null };
  }
  if (/^Prepar(?:ing|ed)\b/i.test(trimmed)) {
    return { stage: "Preparing packages", detail: trailingPkg ?? forPkg };
  }
  const installing = /^Install(?:ing|ed)(?:\s+(\S+))?/i.exec(trimmed);
  if (installing) {
    const candidate = installing[1] ? extractPackageDetail(installing[1]) : null;
    return { stage: "Installing packages", detail: candidate ?? forPkg ?? trailingPkg };
  }
  if (/^(?:Audited|Checked|Verifying\s+environment)\b/i.test(trimmed)) {
    return { stage: "Verifying environment", detail: null };
  }
  return { stage: trimmed, detail: null };
}

function defaultStageForTask(task: SetupProgress["task"]): string {
  switch (task) {
    case "uv-sync":
      return "Preparing environment";
    case "llama-server":
      return "Downloading llama-server";
    case "language-model":
      return "Downloading language model";
    case "speech-models":
      return "Downloading models";
  }
}

const STAGE_LABELS: Record<Exclude<SetupStage, "retrying">, string> = {
  python: "Preparing Python",
  planning: "Checking what to install",
  downloading: "Downloading packages",
  installing: "Installing packages",
  verifying: "Verifying environment",
};

function structuredStage(p: SetupProgress): string | null {
  if (!p.stage) return null;
  if (p.stage === "retrying") return p.message.trim() || "Retrying...";
  return STAGE_LABELS[p.stage] ?? null;
}

function structuredPercent(p: SetupProgress): number | null {
  if (typeof p.percent !== "number" || !Number.isFinite(p.percent)) return null;
  return Math.max(0, Math.min(100, Math.round(p.percent)));
}

function structuredDetail(p: SetupProgress): string | null {
  const d = p.detail?.trim();
  return d ? d : null;
}

const GIB = 1024 * 1024 * 1024;

/** Formats a byte count cleanly in GB (>= 1 GiB) or MB for structured setup progress. */
export function formatSetupSize(bytes: number): string {
  const clamped = Math.max(0, bytes);
  if (clamped >= GIB) {
    return `${(clamped / GIB).toFixed(1)} GB`;
  }
  return formatMb(clamped);
}

function formatByteProgress(
  downloadedBytes: number | null,
  totalBytes: number | null,
): string | null {
  if (
    typeof downloadedBytes === "number" &&
    Number.isFinite(downloadedBytes) &&
    downloadedBytes >= 0 &&
    typeof totalBytes === "number" &&
    Number.isFinite(totalBytes) &&
    totalBytes > 0
  ) {
    return `${formatSetupSize(downloadedBytes)} / ${formatSetupSize(totalBytes)}`;
  }
  if (
    typeof downloadedBytes === "number" &&
    Number.isFinite(downloadedBytes) &&
    downloadedBytes > 0
  ) {
    return `${formatSetupSize(downloadedBytes)} downloaded`;
  }
  return null;
}

/** Item counter such as `(37/120)` or `(42 so far)`, or `null` when no count is known. */
function formatItems(p: SetupProgress): string | null {
  const done = p.itemsDone;
  const total = p.itemsTotal;
  if (typeof done !== "number" || !Number.isFinite(done) || done < 0) return null;
  if (typeof total === "number" && Number.isFinite(total) && total > 0) {
    return `(${Math.min(done, total)}/${total})`;
  }
  return done > 0 ? `(${done} so far)` : null;
}

/**
 * Extracts the current stage label, optional package/item detail, and real completion percentage
 * (or `null` when only indeterminate progress is known — never invents a fake percentage).
 * Structured fields from the backend win; the message text is parsed only for events without them.
 */
export function describeSetupProgress(p: SetupProgress): SetupProgressDisplay {
  const structured = structuredStage(p);
  if (structured !== null) {
    return { stage: structured, detail: structuredDetail(p), percent: structuredPercent(p) };
  }
  const bytePct = progressPercent(p.downloadedBytes, p.totalBytes);
  const msg = p.message.trim();
  if (p.task === "uv-sync") {
    const { stage, detail } = parseUvStage(msg);
    const percent = bytePct ?? parsePercentFromMessage(msg, true);
    return { stage, detail, percent };
  }
  const stage = msg !== "" ? msg : defaultStageForTask(p.task);
  const percent = bytePct ?? parsePercentFromMessage(msg, false);
  return { stage, detail: null, percent };
}

/**
 * Formats a `setup-progress` event for display:
 * - known percentage (from byte counts or uv package counts): stage, percentage, optional detail/MB
 * - unknown percentage with downloadedBytes: stage, MB downloaded and elapsed time
 * - unknown percentage without bytes: stage label and elapsed time (for use with an indeterminate bar)
 * - verifying/done/cancelled/failed: phase-appropriate status text
 */
export function formatSetupProgress(p: SetupProgress): string {
  if (p.phase === "verifying") return p.message.trim() || "Verifying download...";
  if (p.phase === "done") return p.message.trim() || "Done.";
  if (p.phase === "cancelled") return p.message.trim() || "Cancelled.";
  if (p.phase === "failed") return formatFailureMessage(p.message);

  if (structuredStage(p) !== null) {
    const { stage, detail, percent } = describeSetupProgress(p);
    if (p.stage === "retrying") {
      return p.elapsedSecs > 0 ? `${stage} · ${formatElapsed(p.elapsedSecs)}` : stage;
    }
    let head = stage;
    if (percent !== null) head += ` ${percent}%`;
    const items = formatItems(p);
    if (items) head += ` ${items}`;
    if (detail) head += `: ${detail}`;
    const bytes = formatByteProgress(p.downloadedBytes, p.totalBytes);
    if (bytes) head += ` · ${bytes}`;
    return p.elapsedSecs > 0 ? `${head} · ${formatElapsed(p.elapsedSecs)}` : head;
  }

  const { stage, detail, percent } = describeSetupProgress(p);
  if (percent !== null) {
    const stageWithPct = EXPLICIT_PERCENT_RE.test(stage) ? stage : `${stage} ${percent}%`;
    const head = detail ? `${stageWithPct}: ${detail}` : stageWithPct;
    if (p.downloadedBytes !== null && p.totalBytes !== null && p.totalBytes > 0) {
      return `${head} (${formatMb(p.downloadedBytes)} / ${formatMb(p.totalBytes)})`;
    }
    return p.elapsedSecs > 0 ? `${head} · ${formatElapsed(p.elapsedSecs)}` : head;
  }
  const label = detail ? `${stage}: ${detail}` : stage;
  if (p.downloadedBytes !== null) {
    return `${label} · ${formatMb(p.downloadedBytes)} downloaded · ${formatElapsed(p.elapsedSecs)}`;
  }
  return p.elapsedSecs > 0 ? `${label} · ${formatElapsed(p.elapsedSecs)}` : label;
}

/** Formats worker model-download progress, keeping indeterminate state when fraction <= 0. */
export function formatModelProgress(
  fraction: number | null | undefined,
  message: string | null | undefined,
): { percent: number | null; text: string } {
  const stage = (message ?? "").trim() || "Downloading...";
  if (typeof fraction === "number" && Number.isFinite(fraction) && fraction > 0) {
    const pct = Math.max(1, Math.min(100, Math.round(fraction * 100)));
    const text = EXPLICIT_PERCENT_RE.test(stage) ? stage : `${stage} ${pct}%`;
    return { percent: pct, text };
  }
  return { percent: null, text: stage };
}

/** Formats live progress from a model-file scan across local drives or a chosen folder. */
export function formatScanProgress(p: ModelScanProgress | null): string {
  if (!p) return "Scanning for model files...";
  const found = p.foundCount === 1 ? "1 model found" : `${p.foundCount} models found`;
  const dir = p.currentDir.trim();
  return dir !== "" ? `Scanning ${dir} · ${found}` : `Scanning for model files · ${found}`;
}

/** Formats a clear notice when a model-file scan stopped early due to a budget limit. */
export function formatScanLimitNotice(limitReached: string, foundCount: number): string {
  const reason = limitReached.trim() || "budget limit";
  if (foundCount > 0) {
    return `Scan stopped by limit (${reason}). Showing partial results — choose a more specific folder to search deeper.`;
  }
  return `No .gguf model files found before the scan stopped by limit (${reason}). Choose a more specific folder to scan.`;
}
