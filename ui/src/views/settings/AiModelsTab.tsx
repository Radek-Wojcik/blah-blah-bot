import { LLAMA_SERVER_EXAMPLE } from "../../platform";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useBackend } from "../../backend-context";
import { BrowseButton } from "../../components/BrowseButton";
import { HelpPopover } from "../../components/HelpPopover";
import { errorMessage } from "../../hooks";
import type { DetectedModels, LlmKind, ModelStatus, ProcessingSettings } from "../../ipc/types";
import { backendDetail, validateLlmSettings } from "../../llm";
import { DRAFT_MODEL_KEY, isDraftDownloadEnd, keepDraftProgress, percent } from "../../processing";
import { isBusyError } from "../firstRunProgress";
import type { EditableTabProps } from "../Settings";

function isModelsDirty(
  saved: ProcessingSettings | null,
  draft: ProcessingSettings | null,
): boolean {
  if (!saved || !draft) return false;
  if (saved.llamaServerPath !== draft.llamaServerPath) return true;
  if (saved.modelsDir !== draft.modelsDir) return true;
  if (
    (saved.visionModelPath ?? "") !== (draft.visionModelPath ?? "") ||
    Boolean(saved.skipScreenshotAnalysis) !== Boolean(draft.skipScreenshotAnalysis)
  ) {
    return true;
  }
  const a = saved.llm;
  const b = draft.llm;
  if (!a || !b) return a !== b;
  return (
    a.defaultKind !== b.defaultKind ||
    a.managed.modelPath !== b.managed.modelPath ||
    a.managed.ctx !== b.managed.ctx ||
    a.external.baseUrl !== b.external.baseUrl ||
    a.external.model !== b.external.model ||
    a.cloud.baseUrl !== b.cloud.baseUrl ||
    a.cloud.model !== b.cloud.model
  );
}

function normalizeModelSettings(s: ProcessingSettings): ProcessingSettings {
  return {
    ...s,
    visionModelPath: s.visionModelPath ?? "",
    skipScreenshotAnalysis: Boolean(s.skipScreenshotAnalysis),
  };
}

/** The current path when detection found it (Windows paths ignore case and slash direction). */
function keepOrFirst(current: string, found: string[]): string | undefined {
  const key = (p: string) => p.trim().replace(/\\/g, "/").toLowerCase();
  if (current.trim() !== "" && found.some((p) => key(p) === key(current))) return current;
  return found[0];
}

/**
 * AI Models settings tab: auto-detection of local binaries/GGUFs, default LLM backend,
 * vision model configuration, and model download/cache status.
 */
export function AiModelsTab({ onDirtyChange, registerHandle }: EditableTabProps) {
  const backend = useBackend();
  const [saved, setSaved] = useState<ProcessingSettings | null>(null);
  const [draft, setDraft] = useState<ProcessingSettings | null>(null);
  const [detected, setDetected] = useState<DetectedModels | null>(null);
  const [detecting, setDetecting] = useState(false);
  const [detectMessage, setDetectMessage] = useState<string | null>(null);
  const [message, setMessage] = useState<{ text: string; kind: "status" | "error" } | null>(null);

  const [models, setModels] = useState<ModelStatus[]>([]);
  const [progress, setProgress] = useState<Record<string, { fraction: number; message: string }>>(
    {},
  );
  const [downloadError, setDownloadError] = useState<string | null>(null);

  const defaultLlmId = useId();
  const ctxSizeId = useId();
  const visionPathId = useId();

  const loadSettings = useCallback(() => {
    void backend
      .getProcessingSettings()
      .then((raw) => {
        const s = normalizeModelSettings(raw);
        setSaved(structuredClone(s));
        setDraft(structuredClone(s));
      })
      .catch((err) => setMessage({ text: errorMessage(err), kind: "error" }));
  }, [backend]);

  // Status checks are slow and may answer out of order: only the newest one counts.
  const statusGeneration = useRef(0);
  const loadModelStatus = useCallback(() => {
    const generation = ++statusGeneration.current;
    return backend.modelStatus().then(
      (list) => {
        if (generation === statusGeneration.current) setModels(list);
      },
      (err) => {
        if (generation === statusGeneration.current) setDownloadError(errorMessage(err));
      },
    );
  }, [backend]);

  useEffect(() => {
    loadSettings();
    void loadModelStatus();
    let cancelled = false;
    const offs: Array<() => void> = [];
    const keep = (p: Promise<() => void>) =>
      void p.then((u) => {
        if (cancelled) u();
        else offs.push(u);
      });
    keep(
      backend.onModelsProgress((p) => {
        if (p.key === DRAFT_MODEL_KEY && isDraftDownloadEnd(p.message)) {
          if (/^failed\b/i.test(p.message)) setDownloadError(p.message);
          setProgress((cur) => {
            const next = { ...cur };
            delete next[p.key];
            return next;
          });
          // The last known status is out of date now, also when the new check fails.
          const finished = /^finished\b/i.test(p.message);
          setModels((cur) =>
            cur.map((m) =>
              m.key !== p.key
                ? m
                : {
                    ...m,
                    downloading: false,
                    ...(finished ? { cached: true, status: "ready" as const } : {}),
                  },
            ),
          );
          void loadModelStatus();
          return;
        }
        setProgress((cur) => ({ ...cur, [p.key]: { fraction: p.fraction, message: p.message } }));
      }),
    );
    keep(
      backend.onModelsChanged(() => {
        void loadModelStatus();
        setProgress(keepDraftProgress);
      }),
    );
    return () => {
      cancelled = true;
      offs.forEach((u) => u());
    };
  }, [backend, loadSettings, loadModelStatus]);

  const dirty = useMemo(() => isModelsDirty(saved, draft), [saved, draft]);

  useEffect(() => {
    onDirtyChange(dirty);
  }, [dirty, onDirtyChange]);

  useEffect(() => () => onDirtyChange(false), [onDirtyChange]);

  const llmProblem = draft?.llm ? validateLlmSettings(draft.llm) : null;

  const save = useCallback(async (): Promise<boolean> => {
    if (!draft) return false;
    if (draft.llm) {
      const problem = validateLlmSettings(draft.llm);
      if (problem) {
        setMessage({ text: problem, kind: "error" });
        return false;
      }
    }
    setMessage(null);
    try {
      const latest = await backend.getProcessingSettings();
      const merged: ProcessingSettings = normalizeModelSettings({
        ...latest,
        llamaServerPath: draft.llamaServerPath,
        modelsDir: draft.modelsDir,
        visionModelPath: draft.visionModelPath ?? "",
        skipScreenshotAnalysis: Boolean(draft.skipScreenshotAnalysis),
        describeScreenshots: !draft.skipScreenshotAnalysis,
        llm: draft.llm
          ? {
              ...draft.llm,
              externalKeySet: latest.llm?.externalKeySet ?? draft.llm.externalKeySet,
              cloudKeySet: latest.llm?.cloudKeySet ?? draft.llm.cloudKeySet,
            }
          : latest.llm,
      });
      await backend.saveProcessingSettings(merged);
      setSaved(structuredClone(merged));
      setDraft(structuredClone(merged));
      setMessage({ text: "AI model settings saved.", kind: "status" });
      return true;
    } catch (err) {
      setMessage({ text: errorMessage(err), kind: "error" });
      return false;
    }
  }, [backend, draft]);

  const discard = useCallback(() => {
    if (saved) setDraft(structuredClone(saved));
    setMessage(null);
  }, [saved]);

  useEffect(() => {
    registerHandle({ save, discard });
    return () => registerHandle(null);
  }, [registerHandle, save, discard]);

  const handleAutoDetect = async () => {
    setDetecting(true);
    setDetectMessage(null);
    setMessage(null);
    try {
      const found = await backend.autoDetectModels();
      setDetected(found);
      setDraft((cur) => {
        if (!cur) return cur;
        const nextLlm = cur.llm
          ? {
              ...cur.llm,
              managed: {
                ...cur.llm.managed,
                modelPath:
                  keepOrFirst(cur.llm.managed.modelPath, found.llmModels) ??
                  cur.llm.managed.modelPath,
              },
            }
          : cur.llm;
        return {
          ...cur,
          llamaServerPath: found.llamaServerPath ?? cur.llamaServerPath,
          visionModelPath:
            keepOrFirst(cur.visionModelPath ?? "", found.visionModels) ?? cur.visionModelPath ?? "",
          llm: nextLlm,
        };
      });
      const total = found.llmModels.length + found.visionModels.length;
      if (total > 0 || found.llamaServerPath) {
        setDetectMessage(
          `Found ${found.llmModels.length} language ${found.llmModels.length === 1 ? "model" : "models"} and ${found.visionModels.length} vision ${found.visionModels.length === 1 ? "model" : "models"} on disk.`,
        );
      } else {
        setDetectMessage("No local models or llama-server binary found in common folders.");
      }
    } catch (err) {
      setDetectMessage(errorMessage(err));
    } finally {
      setDetecting(false);
    }
  };

  const download = (key: string) => {
    setDownloadError(null);
    const starting = { fraction: 0, message: "Starting" };
    setProgress((cur) => ({ ...cur, [key]: starting }));
    const dropBar = () =>
      setProgress((cur) => {
        const next = { ...cur };
        delete next[key];
        return next;
      });
    backend.downloadModels([key]).catch((e) => {
      // "busy" for the speed-up model means that it is already being downloaded.
      if (key === DRAFT_MODEL_KEY && isBusyError(e)) {
        // The new status shows the running download; a bar with real progress is kept.
        void loadModelStatus().then(() => {
          setProgress((cur) => {
            if (cur[key] !== starting) return cur;
            const next = { ...cur };
            delete next[key];
            return next;
          });
        });
        return;
      }
      setDownloadError(errorMessage(e));
      dropBar();
    });
  };

  if (!draft) return null;
  const llm = draft.llm;
  const setLlm = (patch: Partial<NonNullable<ProcessingSettings["llm"]>>) =>
    llm && setDraft({ ...draft, llm: { ...llm, ...patch } });
  const num = (v: string) => (v === "" ? 0 : Number(v));

  const detectButton = (
    <button
      type="button"
      className="btn"
      disabled={detecting}
      onClick={() => void handleAutoDetect()}
    >
      {detecting ? "Scanning disk…" : "Auto-detect models on disk"}
    </button>
  );
  const detectMessageNode = detectMessage ? (
    <p className="secret-result" role="status" style={{ marginBottom: 12 }}>
      {detectMessage}
    </p>
  ) : null;

  return (
    <div className="settings-pane">
      <form
        className="settings-pane"
        aria-label="AI Models"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        {!llm && (
          <div className="panel quiet">
            <div className="panel-body">
              <div className="settings-card-head">
                <div>
                  <h3 className="sub-head">Models on disk</h3>
                  <p className="person-meta settings-card-sub">
                    Find llama-server and local models already installed on this computer.
                  </p>
                </div>
                {detectButton}
              </div>
              {detectMessageNode}
            </div>
          </div>
        )}
        {llm && (
          <div className="panel quiet">
            <div className="panel-body">
              <div className="settings-card-head">
                <div>
                  <h3 className="sub-head">Language model</h3>
                  <p className="person-meta settings-card-sub">
                    Configure which language model turns transcripts into notes.
                  </p>
                </div>
                {detectButton}
              </div>
              {detectMessageNode}

              <div className="form">
                <div className="field-block">
                  <div className="field-label-row">
                    <label htmlFor={defaultLlmId}>Default LLM backend</label>
                    <HelpPopover
                      title="Managed vs External vs Cloud"
                      recommended="Managed local server for full privacy and zero per-meeting cost"
                    >
                      <p>
                        <strong>Managed local server:</strong> Runs llama-server directly on this
                        computer using a local GGUF file. Nothing leaves your machine.
                      </p>
                      <p>
                        <strong>External local server:</strong> Connects to an OpenAI-compatible
                        server you already run (such as a local LAN server).
                      </p>
                      <p>
                        <strong>Cloud (per-meeting only):</strong> Never used automatically as a
                        default. You choose and confirm it per meeting when needed.
                      </p>
                    </HelpPopover>
                  </div>
                  <select
                    id={defaultLlmId}
                    aria-label="Default LLM backend"
                    value={llm.defaultKind}
                    onChange={(e) =>
                      setLlm({ defaultKind: e.target.value as Exclude<LlmKind, "cloud"> })
                    }
                  >
                    <option value="managed">
                      Managed local server · {backendDetail(llm, "managed")}
                    </option>
                    <option value="external">
                      External local server · {backendDetail(llm, "external")}
                    </option>
                    <option value="cloud" disabled>
                      Cloud per-meeting only (choose per meeting)
                    </option>
                  </select>
                </div>

                <div className="settings-grid-2col">
                  <label>
                    Default language model (GGUF)
                    <input
                      value={llm.managed.modelPath}
                      placeholder="D:\Models\gemma-4-12b-q4_k_m.gguf"
                      onChange={(e) =>
                        setLlm({ managed: { ...llm.managed, modelPath: e.target.value } })
                      }
                    />
                    {detected && detected.llmModels.length > 0 && (
                      <span className="person-actions" style={{ marginTop: 6 }}>
                        {detected.llmModels.map((path) => (
                          <button
                            key={path}
                            type="button"
                            className="btn btn-small btn-ghost"
                            onClick={() => setLlm({ managed: { ...llm.managed, modelPath: path } })}
                          >
                            Use {path.split(/[\\/]/).pop()}
                          </button>
                        ))}
                      </span>
                    )}
                  </label>
                  <div className="field-block">
                    <div className="field-label-row">
                      <label htmlFor={ctxSizeId}>Context size (tokens)</label>
                      <HelpPopover
                        title="Context size"
                        recommended="16384 tokens for typical 1-hour meetings"
                      >
                        <p>
                          Controls how much transcript text fits into one prompt window (minimum
                          2048). Larger values handle longer meetings in fewer passes but use more
                          VRAM.
                        </p>
                      </HelpPopover>
                    </div>
                    <input
                      id={ctxSizeId}
                      type="number"
                      min={2048}
                      step={1024}
                      value={llm.managed.ctx}
                      onChange={(e) =>
                        setLlm({ managed: { ...llm.managed, ctx: num(e.target.value) } })
                      }
                    />
                  </div>
                </div>

                <div className="settings-grid-2col">
                  <div className="settings-subcard">
                    <p className="token-state">
                      External local server (OpenAI-compatible endpoint)
                    </p>
                    <label>
                      Endpoint URL
                      <input
                        value={llm.external.baseUrl}
                        placeholder="http://127.0.0.1:11434/v1"
                        onChange={(e) =>
                          setLlm({ external: { ...llm.external, baseUrl: e.target.value } })
                        }
                      />
                    </label>
                    <label>
                      Model name
                      <input
                        value={llm.external.model}
                        onChange={(e) =>
                          setLlm({ external: { ...llm.external, model: e.target.value } })
                        }
                      />
                    </label>
                    {llm.externalHostIsRemote && (
                      <p className="error" role="note">
                        This server is not on this machine or private network. Manage its API key in
                        the Connectors tab.
                      </p>
                    )}
                  </div>

                  <div className="settings-subcard">
                    <p className="token-state">Cloud endpoint (per-meeting only)</p>
                    <p className="person-meta" style={{ margin: 0 }}>
                      Cloud endpoints are never selected automatically. Store your External / Cloud
                      LLM API keys in Connectors, and confirm per meeting before sending
                      transcripts.
                    </p>
                    <label>
                      Cloud endpoint URL
                      <input
                        value={llm.cloud.baseUrl}
                        placeholder="https://api.example.com/v1"
                        onChange={(e) =>
                          setLlm({ cloud: { ...llm.cloud, baseUrl: e.target.value } })
                        }
                      />
                    </label>
                    <label>
                      Cloud model name
                      <input
                        value={llm.cloud.model}
                        onChange={(e) => setLlm({ cloud: { ...llm.cloud, model: e.target.value } })}
                      />
                    </label>
                  </div>
                </div>
              </div>
            </div>
          </div>
        )}

        <div className="panel quiet">
          <div className="panel-body">
            <div className="settings-card-head">
              <div>
                <h3 className="sub-head">llama-server</h3>
                <p className="person-meta settings-card-sub">
                  Local server executable and models folder used by the managed backend.
                </p>
              </div>
            </div>
            <div className="form">
              <div className="settings-grid-2col">
                <label>
                  llama-server executable
                  <input
                    value={draft.llamaServerPath}
                    placeholder={LLAMA_SERVER_EXAMPLE}
                    onChange={(e) => setDraft({ ...draft, llamaServerPath: e.target.value })}
                  />
                </label>
                <label>
                  Models folder
                  <span className="path-row">
                    <input
                      aria-label="Models folder"
                      value={draft.modelsDir}
                      placeholder="Documents\BlahBlahBot\models"
                      onChange={(e) => setDraft({ ...draft, modelsDir: e.target.value })}
                    />
                    <BrowseButton
                      target={{ folder: true }}
                      label="Browse for the models folder"
                      title="Choose the models folder"
                      onPicked={(path) => setDraft({ ...draft, modelsDir: path })}
                    />
                  </span>
                </label>
              </div>
            </div>
          </div>
        </div>

        <div className="panel quiet">
          <div className="panel-body">
            <div className="settings-card-head">
              <div>
                <h3 className="sub-head">Vision</h3>
                <p className="person-meta settings-card-sub">
                  Describe captured screenshots and slides so visual context is included in your
                  notes.
                </p>
              </div>
            </div>
            <div className="form">
              <div className="field-block">
                <div className="field-label-row">
                  <label htmlFor={visionPathId}>Vision model path (GGUF)</label>
                  <HelpPopover
                    title="Vision GGUF"
                    recommended="Use a 4B–8B quantized vision GGUF inside your Models folder"
                  >
                    <p>
                      Used to describe captured screenshots and slides so visual context is included
                      in your meeting notes. Click Auto-detect models on disk to locate local vision
                      GGUF files automatically.
                    </p>
                  </HelpPopover>
                </div>
                <input
                  id={visionPathId}
                  value={draft.visionModelPath ?? ""}
                  placeholder="D:\Models\Qwen3-VL-4B-Instruct-Q4_K_M.gguf"
                  disabled={Boolean(draft.skipScreenshotAnalysis)}
                  onChange={(e) => setDraft({ ...draft, visionModelPath: e.target.value })}
                />
                {detected && detected.visionModels.length > 0 && (
                  <span className="person-actions" style={{ marginTop: 6 }}>
                    {detected.visionModels.map((path) => (
                      <button
                        key={path}
                        type="button"
                        className="btn btn-small btn-ghost"
                        onClick={() =>
                          setDraft({
                            ...draft,
                            visionModelPath: path,
                            skipScreenshotAnalysis: false,
                          })
                        }
                      >
                        Use {path.split(/[\\/]/).pop()}
                      </button>
                    ))}
                  </span>
                )}
              </div>
              <label className="check">
                <input
                  type="checkbox"
                  checked={Boolean(draft.skipScreenshotAnalysis)}
                  onChange={(e) => setDraft({ ...draft, skipScreenshotAnalysis: e.target.checked })}
                />
                Skip screenshot analysis
              </label>
              <small>
                When enabled, captured screenshots are kept on disk without loading a vision model.
              </small>
            </div>
          </div>
        </div>

        <div className="settings-save-bar">
          {llmProblem && (
            <p className="error" role="alert">
              {llmProblem}
            </p>
          )}
          {message && (
            <p
              className={message.kind === "error" ? "error" : "secret-result"}
              role={message.kind === "error" ? "alert" : "status"}
            >
              {message.text}
            </p>
          )}
          <button type="submit" className="btn btn-record" disabled={llmProblem !== null || !dirty}>
            Save AI model settings
          </button>
        </div>
      </form>

      <div className="panel quiet">
        <div className="panel-body">
          <div className="settings-card-head">
            <div>
              <div className="field-label-row">
                <h3 className="sub-head">Downloadable models</h3>
                <HelpPopover
                  title="Hugging Face gated models"
                  recommended="Accept model terms on Hugging Face and store a Read token in Connectors"
                >
                  <p>
                    Speech recognition and vision models download openly. Gated speaker diarization
                    weights require accepting the license on Hugging Face and saving a Hugging Face
                    Token under Connectors.
                  </p>
                </HelpPopover>
              </div>
              <p className="person-meta settings-card-sub">
                Speech, speaker, vision and summary speed-up models: download status &amp; cache
              </p>
            </div>
          </div>
          {downloadError && (
            <p className="error" role="alert">
              {downloadError}
            </p>
          )}
          <ul className="models" aria-label="Models">
            {models.map((m) => {
              // The speed-up model starts by itself, possibly before this tab was opened.
              const p =
                progress[m.key] ??
                (m.downloading ? { fraction: 0, message: "Downloading" } : undefined);
              const status = m.status ?? (m.cached ? "ready" : "missing");
              return (
                <li key={m.key} className="model">
                  <div className="model-main">
                    <span className="model-name">{m.label}</span>
                    <span className="model-meta">
                      {m.sizeMb !== null && `${m.sizeMb} MB`}
                      {m.gated && " · gated"}
                    </span>
                    {m.key === "gemma-mtp" && status !== "ready" && (
                      <small className="model-note">
                        Downloads by itself when the default Gemma 4 12B model is in use and the
                        graphics card has enough memory.
                      </small>
                    )}
                    {m.gated && status !== "ready" && (
                      <small className="model-note">
                        Requires a Hugging Face Token in Connectors after accepting the model terms.
                      </small>
                    )}
                  </div>
                  {status === "ready" ? (
                    <span className="badge badge-recovered">Downloaded</span>
                  ) : p ? (
                    <div className="model-progress">
                      <div
                        className="progress"
                        role="progressbar"
                        aria-label={`Download of ${m.label}`}
                        aria-valuemin={0}
                        aria-valuemax={100}
                        aria-valuenow={percent(p.fraction)}
                      >
                        <span
                          className="progress-fill"
                          style={{ width: `${percent(p.fraction)}%` }}
                        />
                      </div>
                      <small>{p.message}</small>
                      {m.key === "gemma-mtp" && (
                        <button
                          type="button"
                          className="btn btn-ghost btn-small"
                          aria-label={`Cancel download of ${m.label}`}
                          onClick={() =>
                            void backend
                              .cancelDraftDownload()
                              .catch((e) => setDownloadError(errorMessage(e)))
                          }
                        >
                          Cancel
                        </button>
                      )}
                    </div>
                  ) : status === "older" ? (
                    <span className="person-actions">
                      <span className="badge">Downloaded (older version, update?)</span>
                      <button
                        type="button"
                        className="btn btn-small"
                        aria-label={`Update ${m.label}`}
                        onClick={() => download(m.key)}
                      >
                        Update
                      </button>
                    </span>
                  ) : (
                    <button
                      type="button"
                      className="btn btn-small"
                      aria-label={`Download ${m.label}`}
                      onClick={() => download(m.key)}
                    >
                      Download
                    </button>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      </div>
    </div>
  );
}
