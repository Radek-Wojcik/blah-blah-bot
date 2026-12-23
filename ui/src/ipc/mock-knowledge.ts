// The knowledge base of the mock backend: fictional files, a simulated scan and answers, with
// every state the knowledge and ask screens have to show.

import type { Backend, Unsubscribe } from "./backend";
import { fail } from "./mock-util";
import type {
  KnowledgeAnswer,
  KnowledgeAskEvent,
  KnowledgeBrief,
  KnowledgeIndex,
  KnowledgeModelProgress,
  KnowledgeModelStatus,
  KnowledgeOverview,
  KnowledgePassage,
  KnowledgeProgress,
  KnowledgeScan,
  KnowledgeSource,
} from "./types";

/**
 * `ready`: a scanned project. `empty`: no sources yet. `no-model`: the search model is not
 * downloaded. `gpu-busy`: passages are found but the card is taken. `env-not-ready`: the
 * environment has to be updated first. `timeout`: passages are found but no answer comes in time.
 */
export type KnowledgeScenario =
  "ready" | "empty" | "no-model" | "gpu-busy" | "env-not-ready" | "timeout";

const SCENARIOS: readonly KnowledgeScenario[] = [
  "ready",
  "empty",
  "no-model",
  "gpu-busy",
  "env-not-ready",
  "timeout",
];

export function parseKnowledgeScenario(value: string | null): KnowledgeScenario | undefined {
  return SCENARIOS.find((s) => s === value);
}

type KnowledgeMethods = Pick<Backend, Extract<keyof Backend, `${string}nowledge${string}`>>;

const SOURCES: KnowledgeSource[] = [
  {
    id: "s1",
    path: "C:\\Mock\\NOMAD\\docs",
    kind: "folder",
    indexOnly: false,
    exclude: [],
    available: true,
  },
  {
    id: "s2",
    path: "C:\\Mock\\NOMAD\\datasheets",
    kind: "folder",
    indexOnly: true,
    exclude: ["old"],
    available: true,
  },
];

const PASSAGES: KnowledgePassage[] = [
  {
    kind: "document",
    file: "budget.xlsx",
    location: "Drive, row 14",
    date: "2026-11-02",
    text: "Item: motor. Quantity: 2. Unit price: 1450.",
  },
  {
    kind: "meeting",
    file: "Weekly sync",
    location: "12:40",
    date: "2026-12-12",
    text: "We agreed on 6000 for the drive.",
  },
];

const ANSWERS: Record<KnowledgeAnswer["mark"], KnowledgeAnswer> = {
  project: {
    mark: "project",
    text: "The drive has a budget of 6000, agreed on 12 December.",
    facts: [{ text: "2 motors at 1450 each", passage: 0 }],
    note: "The spreadsheet still says 5000.",
  },
  general: {
    mark: "general",
    text: "A Jetson Nano is a small computer with a graphics processor.",
    facts: [],
    note: null,
  },
  not_in_files: {
    mark: "not_in_files",
    text: "Your files do not say. You could offer to confirm it after the meeting.",
    facts: [],
    note: null,
  },
};

export function createMockKnowledge(
  opts: { scenario?: KnowledgeScenario; stepMs?: number } = {},
): KnowledgeMethods {
  const scenario = opts.scenario ?? "ready";
  const stepMs = opts.stepMs ?? 50;
  const empty = scenario === "empty";
  const fullIndex = (): KnowledgeIndex => ({
    files: 48,
    chunks: 1240,
    embeddedChunks: scenario === "no-model" ? 0 : 1240,
    lastScanUnixMs: Date.UTC(2026, 11, 20, 9, 30),
  });
  const projects = new Map<
    string,
    { sources: KnowledgeSource[]; index: KnowledgeIndex | null; brief: KnowledgeBrief }
  >();
  const project = (cycleId: string) => {
    let found = projects.get(cycleId);
    if (!found) {
      found = {
        sources: empty ? [] : SOURCES.map((s) => ({ ...s })),
        index: empty ? null : fullIndex(),
        brief: {
          generated: empty ? null : "Goal: a rover for the spring competition (budget.xlsx).",
          stale: false,
          corrections: "",
        },
      };
      projects.set(cycleId, found);
    }
    return found;
  };
  let nextSource = SOURCES.length + 1;
  const scans = new Map<string, { scan: KnowledgeScan; timer: ReturnType<typeof setTimeout> }>();
  const asks = new Map<string, ReturnType<typeof setTimeout>>();
  let model: KnowledgeModelStatus = {
    status: scenario === "no-model" ? "missing" : "ready",
    downloading: false,
    sizeMb: 348,
  };
  let modelTimer: ReturnType<typeof setTimeout> | null = null;

  const progressListeners = new Set<{ cb: (p: KnowledgeProgress) => void }>();
  const modelListeners = new Set<{ cb: (p: KnowledgeModelProgress) => void }>();
  const askListeners = new Set<{ cb: (e: KnowledgeAskEvent) => void }>();
  const subscribe = <T>(set: Set<{ cb: T }>, cb: T): Promise<Unsubscribe> => {
    const entry = { cb };
    set.add(entry);
    return Promise.resolve(() => void set.delete(entry));
  };
  const emitProgress = (p: KnowledgeProgress) => progressListeners.forEach((l) => l.cb(p));
  const emitModel = (p: KnowledgeModelProgress) => modelListeners.forEach((l) => l.cb(p));
  const emitAsk = (e: KnowledgeAskEvent) => askListeners.forEach((l) => l.cb(e));

  const overview = (cycleId: string): KnowledgeOverview => {
    const p = project(cycleId);
    return {
      cycleId,
      sources: p.sources.map((s) => ({ ...s, exclude: [...s.exclude] })),
      index: p.index && { ...p.index },
      scan: scans.get(cycleId)?.scan ?? null,
    };
  };

  const scanStep = (cycleId: string, scan: KnowledgeScan) => {
    const timer = setTimeout(() => {
      const p = project(cycleId);
      if (scan.done < scan.total) {
        scanStep(cycleId, { ...scan, done: scan.done + 1 });
      } else if (scan.phase === "words") {
        // Words are searchable before the meaning of the passages is computed.
        p.index = { ...fullIndex(), embeddedChunks: 0, lastScanUnixMs: Date.now() };
        if (model.status === "ready") {
          scanStep(cycleId, { phase: "meaning", done: 0, total: 3 });
        } else {
          scans.delete(cycleId);
          emitProgress({ cycleId, state: "done", scan: null, error: null });
        }
      } else {
        p.index = { ...fullIndex(), lastScanUnixMs: Date.now() };
        scans.delete(cycleId);
        emitProgress({ cycleId, state: "done", scan: null, error: null });
      }
    }, stepMs);
    scans.set(cycleId, { scan, timer });
    emitProgress({ cycleId, state: "running", scan, error: null });
  };

  const cancelScan = (cycleId: string) => {
    const running = scans.get(cycleId);
    if (!running) return;
    clearTimeout(running.timer);
    scans.delete(cycleId);
    emitProgress({ cycleId, state: "cancelled", scan: null, error: null });
  };

  const stopModelDownload = () => {
    if (modelTimer) clearTimeout(modelTimer);
    modelTimer = null;
    model = { ...model, downloading: false };
  };

  return {
    knowledgeOverview: async (cycleId) => overview(cycleId),
    knowledgeAddSource: async (cycleId, path, kind) => {
      const p = project(cycleId);
      if (path.trim() === "") fail("invalid", "choose a folder or a file");
      if (p.sources.some((s) => s.path === path)) fail("duplicate", "this source is already added");
      p.sources.push({
        id: `s${nextSource++}`,
        path,
        kind,
        indexOnly: false,
        exclude: [],
        available: true,
      });
      return overview(cycleId);
    },
    knowledgeRemoveSource: async (cycleId, sourceId) => {
      const p = project(cycleId);
      p.sources = p.sources.filter((s) => s.id !== sourceId);
      return overview(cycleId);
    },
    knowledgeUpdateSource: async (cycleId, sourceId, indexOnly, exclude) => {
      const source = project(cycleId).sources.find((s) => s.id === sourceId);
      if (!source) fail("not_found", "no such source");
      Object.assign(source, { indexOnly, exclude: [...exclude] });
      return overview(cycleId);
    },
    knowledgePreview: async (cycleId) => {
      const count = project(cycleId).sources.length;
      return {
        files: count * 24,
        bytes: count * 8_000_000,
        pages: count * 310,
        estimatedSeconds: count ? count * 90 : null,
        skipped: count
          ? [
              { reason: "secret", count: 1 },
              { reason: "corrupt", count: 1 },
            ]
          : [],
        warnings: count > 2 ? ["many_files"] : [],
      };
    },
    knowledgeStartScan: async (cycleId) => {
      const p = project(cycleId);
      // A project whose last source was removed is scanned to empty its index.
      if (p.sources.length === 0 && !p.index) fail("invalid", "add a folder or a file first");
      if (scans.has(cycleId)) fail("busy", "a scan is already running");
      scanStep(cycleId, { phase: "words", done: 0, total: 3 });
    },
    knowledgeCancelScan: async (cycleId) => cancelScan(cycleId),
    knowledgeSkippedFiles: async (cycleId) =>
      project(cycleId).index
        ? [
            { sourceId: "s1", file: "scan-of-contract.pdf", reason: "encrypted" },
            { sourceId: "s1", file: ".env", reason: "secret" },
          ]
        : [],
    knowledgeBrief: async (cycleId) => ({ ...project(cycleId).brief }),
    knowledgeSaveBrief: async (cycleId, corrections) => {
      const p = project(cycleId);
      p.brief = { ...p.brief, corrections };
      return { ...p.brief };
    },
    knowledgeDelete: async (cycleId) => {
      cancelScan(cycleId);
      projects.set(cycleId, {
        sources: [],
        index: null,
        brief: { generated: null, stale: false, corrections: "" },
      });
    },
    knowledgeModelStatus: async () => ({ ...model }),
    knowledgeDownloadModel: async () => {
      if (model.downloading) fail("busy", "a download is already running");
      model = { ...model, downloading: true };
      emitModel({ state: "running", fraction: 0, message: "" });
      if (scenario === "env-not-ready") {
        modelTimer = setTimeout(() => {
          stopModelDownload();
          emitModel({ state: "failed", fraction: 0, message: "update the environment first" });
        }, stepMs);
        return;
      }
      modelTimer = setTimeout(() => {
        emitModel({ state: "running", fraction: 0.5, message: "" });
        modelTimer = setTimeout(() => {
          stopModelDownload();
          model = { ...model, status: "ready" };
          emitModel({ state: "done", fraction: 1, message: "" });
        }, stepMs);
      }, stepMs);
    },
    knowledgeCancelModelDownload: async () => {
      if (!model.downloading) return;
      stopModelDownload();
      emitModel({ state: "cancelled", fraction: 0, message: "" });
    },
    knowledgeAsk: async (cycleId, askId, question) => {
      if (question.trim() === "") fail("invalid", "type a question");
      const base = { askId, cycleId };
      const later = (run: () => void) => asks.set(askId, setTimeout(run, stepMs));
      // Words in the question choose the answer, so that a test can ask for each mark.
      const lower = question.toLowerCase();
      const mark = lower.includes("jetson")
        ? "general"
        : lower.includes("unknown")
          ? "not_in_files"
          : "project";
      emitAsk({ ...base, stage: "searching" });
      later(() => {
        if (scenario === "env-not-ready") {
          emitAsk({ ...base, stage: "failed", error: "environment_not_ready" });
        } else if (!project(cycleId).index) {
          emitAsk({ ...base, stage: "failed", error: "no_knowledge_base" });
        } else if (model.status !== "ready") {
          emitAsk({ ...base, stage: "failed", error: "model_missing" });
        } else {
          emitAsk({ ...base, stage: "passages", passages: PASSAGES });
          later(() =>
            emitAsk(
              scenario === "gpu-busy"
                ? { ...base, stage: "failed", error: "gpu_busy" }
                : scenario === "timeout"
                  ? { ...base, stage: "failed", error: "timeout" }
                  : { ...base, stage: "answer", answer: ANSWERS[mark] },
            ),
          );
        }
      });
    },
    knowledgeCancelAsk: async (askId) => clearTimeout(asks.get(askId)),
    onKnowledgeProgress: (cb) => subscribe(progressListeners, cb),
    onKnowledgeModelProgress: (cb) => subscribe(modelListeners, cb),
    onKnowledgeAsk: (cb) => subscribe(askListeners, cb),
  };
}
