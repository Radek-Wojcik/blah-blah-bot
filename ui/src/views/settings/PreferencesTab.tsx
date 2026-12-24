import { useCallback, useEffect, useMemo, useState } from "react";
import { useBackend } from "../../backend-context";
import { BrowseButton } from "../../components/BrowseButton";
import { HelpPopover } from "../../components/HelpPopover";
import { HotkeyCapture } from "../../components/HotkeyCapture";
import { RangeNumberField, parseFormNumber } from "../../components/RangeNumberField";
import { repoState } from "../../cycles";
import { errorMessage, useCycles } from "../../hooks";
import { notifySettingsChanged } from "../../hotkeys";
import type {
  CycleRepoView,
  MouseButtonsMode,
  PullResult,
  RepoKind,
  Settings,
} from "../../ipc/types";
import { BrowserExtension } from "../BrowserExtension";
import { DetectionSettingsView } from "../DetectionSettings";
import type { EditableTabProps } from "../Settings";
import { SaveFolderNotice } from "../SaveFolderNotice";

const PULL_TEXT: Record<PullResult["outcome"], string> = {
  updated: "Updated from the remote.",
  upToDate: "Already up to date.",
  noRemote: "This repository has no remote to pull from.",
  failed: "Could not update.",
};

function normalizeSettings(s: Settings, fallbackSaveDir: string): Settings {
  const localSaveDir =
    s.localSaveDir && s.localSaveDir.trim() !== "" ? s.localSaveDir : fallbackSaveDir;
  return {
    ...s,
    mouseButtons: s.mouseButtons ?? "normal",
    localSaveEnabled: Boolean(s.localSaveEnabled),
    localSaveDir,
    speakerRecognitionThreshold: s.speakerRecognitionThreshold ?? 0.75,
  };
}

function isPrefsDirty(saved: Settings | null, draft: Settings | null): boolean {
  if (!saved || !draft) return false;
  if (
    saved.recordingsDir !== draft.recordingsDir ||
    saved.recordHotkey !== draft.recordHotkey ||
    saved.screenshotHotkey !== draft.screenshotHotkey ||
    (saved.mouseButtons ?? "normal") !== (draft.mouseButtons ?? "normal") ||
    Boolean(saved.localSaveEnabled) !== Boolean(draft.localSaveEnabled) ||
    (saved.localSaveDir ?? "") !== (draft.localSaveDir ?? "") ||
    Math.round((saved.speakerRecognitionThreshold ?? 0.75) * 100) !==
      Math.round((draft.speakerRecognitionThreshold ?? 0.75) * 100)
  ) {
    return true;
  }
  const a = saved.bridge;
  const b = draft.bridge;
  if (!a || !b) return a !== b;
  return a.enabled !== b.enabled || a.port !== b.port || a.autoAddTabs !== b.autoAddTabs;
}

/**
 * Preferences settings tab: Local Folder Auto-Save, app hotkeys & recordings folder,
 * Chrome extension bridge settings, connected repositories, and meeting detection.
 */
export function PreferencesTab({ onDirtyChange, registerHandle }: EditableTabProps) {
  const backend = useBackend();
  const { repos, reload: reloadCycles } = useCycles();
  const [saved, setSaved] = useState<Settings | null>(null);
  const [draft, setDraft] = useState<Settings | null>(null);
  const [thresholdText, setThresholdText] = useState("75");
  const [message, setMessage] = useState<{ text: string; kind: "status" | "error" } | null>(null);

  const [repoKind, setRepoKind] = useState<RepoKind>("clone");
  const [repoWhere, setRepoWhere] = useState("");
  const [addingRepo, setAddingRepo] = useState(false);
  const [pullingRepo, setPullingRepo] = useState<string | null>(null);
  const [pulledInfo, setPulledInfo] = useState<Record<string, string>>({});
  const [repoError, setRepoError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void Promise.all([backend.getSettings(), backend.autoDetectModels()])
      .then(([s, detected]) => {
        if (cancelled) return;
        const normalized = normalizeSettings(s, detected.defaultLocalSaveDir);
        setSaved(structuredClone(normalized));
        setDraft(structuredClone(normalized));
        setThresholdText(
          String(Math.round((normalized.speakerRecognitionThreshold ?? 0.75) * 100)),
        );
      })
      .catch((err) => {
        if (!cancelled) setMessage({ text: errorMessage(err), kind: "error" });
      });
    return () => {
      cancelled = true;
    };
  }, [backend]);

  const dirty = useMemo(() => {
    if (isPrefsDirty(saved, draft)) return true;
    if (!saved) return false;
    return (
      thresholdText.trim() !== String(Math.round((saved.speakerRecognitionThreshold ?? 0.75) * 100))
    );
  }, [saved, draft, thresholdText]);

  useEffect(() => {
    onDirtyChange(dirty);
  }, [dirty, onDirtyChange]);

  useEffect(() => () => onDirtyChange(false), [onDirtyChange]);

  const save = useCallback(async (): Promise<boolean> => {
    if (!draft) return false;
    setMessage(null);
    const parsedThreshold = parseFormNumber(thresholdText);
    if (!Number.isFinite(parsedThreshold) || parsedThreshold < 50 || parsedThreshold > 100) {
      setMessage({
        text: "Speaker recognition threshold must be between 50% and 100%.",
        kind: "error",
      });
      return false;
    }
    const nextDraft: Settings = {
      ...draft,
      speakerRecognitionThreshold: Math.round(parsedThreshold) / 100,
    };
    try {
      await backend.saveSettings(nextDraft);
      setSaved(structuredClone(nextDraft));
      setDraft(structuredClone(nextDraft));
      setThresholdText(String(Math.round(parsedThreshold)));
      notifySettingsChanged();
      setMessage({ text: "Preferences saved.", kind: "status" });
      return true;
    } catch (err) {
      setMessage({ text: errorMessage(err), kind: "error" });
      return false;
    }
  }, [backend, draft, thresholdText]);

  const discard = useCallback(() => {
    if (saved) {
      setDraft(structuredClone(saved));
      setThresholdText(String(Math.round((saved.speakerRecognitionThreshold ?? 0.75) * 100)));
    }
    setMessage(null);
  }, [saved]);

  useEffect(() => {
    registerHandle({ save, discard });
    return () => registerHandle(null);
  }, [registerHandle, save, discard]);

  if (!draft) return null;
  const set = (patch: Partial<Settings>) => setDraft({ ...draft, ...patch });
  const bridge = draft.bridge;
  const setBridge = (patch: Partial<NonNullable<Settings["bridge"]>>) =>
    bridge && set({ bridge: { ...bridge, ...patch } });

  const handlePullRepo = (repo: CycleRepoView) => {
    setRepoError(null);
    setPullingRepo(repo.id);
    void backend
      .pullCycleRepo(repo.id)
      .then((r) => {
        const detail = r.error ? ` ${r.error}` : "";
        const warnings = r.warnings.map((w) => ` Warning: ${w}`).join("");
        setPulledInfo((p) => ({ ...p, [repo.id]: `${PULL_TEXT[r.outcome]}${detail}${warnings}` }));
        reloadCycles();
      })
      .catch((e) => setRepoError(errorMessage(e)))
      .finally(() => setPullingRepo(null));
  };

  const handleAddRepo = () => {
    setRepoError(null);
    setAddingRepo(true);
    void backend
      .addCycleRepo(
        repoKind === "clone"
          ? { kind: repoKind, url: repoWhere.trim() }
          : { kind: repoKind, path: repoWhere.trim() },
      )
      .then(() => {
        setRepoWhere("");
        reloadCycles();
      })
      .catch((e) => setRepoError(errorMessage(e)))
      .finally(() => setAddingRepo(false));
  };

  return (
    <div className="settings-pane">
      <div className="panel quiet">
        <div className="panel-body">
          <form
            className="form"
            aria-label="Preferences"
            onSubmit={(e) => {
              e.preventDefault();
              void save();
            }}
          >
            <div className="llm-group prefs-col-stack">
              <fieldset className="llm-group">
                <legend>
                  <span className="field-label-row">
                    Local folder auto-save
                    <HelpPopover
                      title="Local Folder Auto-Save"
                      recommended="Enable to keep an offline Markdown archive of every meeting"
                    >
                      <p>
                        Writes finished meeting notes and transcripts as plain Markdown files to
                        your chosen local folder automatically. Works completely independently of
                        GitHub or Discord.
                      </p>
                    </HelpPopover>
                  </span>
                </legend>
                <label className="check">
                  <input
                    type="checkbox"
                    checked={Boolean(draft.localSaveEnabled)}
                    onChange={(e) => set({ localSaveEnabled: e.target.checked })}
                  />
                  Automatically save meeting notes &amp; transcripts to a local folder
                </label>
                <label>
                  Local notes folder
                  <span className="path-row">
                    <input
                      aria-label="Local notes folder"
                      value={draft.localSaveDir ?? ""}
                      placeholder="Documents\BlahBlahBot\notes"
                      onChange={(e) => set({ localSaveDir: e.target.value })}
                    />
                    <BrowseButton
                      target={{ folder: true }}
                      label="Browse for the local notes folder"
                      title="Choose the notes folder"
                      onPicked={(path) => set({ localSaveDir: path })}
                    />
                  </span>
                  <small>Works independently of GitHub or Discord.</small>
                </label>
                <SaveFolderNotice folder={saved?.localSaveDir ?? ""} />
              </fieldset>

              {bridge && (
                <fieldset className="llm-group">
                  <legend>Chrome extension bridge</legend>
                  <label className="check">
                    <input
                      type="checkbox"
                      checked={bridge.enabled}
                      onChange={(e) => setBridge({ enabled: e.target.checked })}
                    />
                    Accept the Chrome extension on this computer
                  </label>
                  <label>
                    Bridge port
                    <input
                      type="number"
                      min={1024}
                      max={65535}
                      value={bridge.port}
                      onChange={(e) => setBridge({ port: Number(e.target.value) })}
                    />
                    <small>
                      If taken, the next free port up to {bridge.port + 9} is used automatically.
                    </small>
                  </label>
                  <label className="check">
                    <input
                      type="checkbox"
                      checked={bridge.autoAddTabs}
                      onChange={(e) => setBridge({ autoAddTabs: e.target.checked })}
                    />
                    Record a tab as soon as the extension sends it during a recording
                  </label>
                </fieldset>
              )}
            </div>

            <div className="llm-group prefs-col-stack">
              <fieldset className="llm-group">
                <legend>
                  <span className="field-label-row">
                    Recordings &amp; hotkeys
                    <HelpPopover title="Recordings & Hotkeys">
                      <p>
                        Choose where raw meeting audio and screenshots are stored, and configure
                        global keyboard shortcuts for starting/stopping recording and taking region
                        screenshots.
                      </p>
                    </HelpPopover>
                  </span>
                </legend>
                <label>
                  Recordings folder
                  <span className="path-row">
                    <input
                      aria-label="Recordings folder"
                      value={draft.recordingsDir}
                      onChange={(e) => set({ recordingsDir: e.target.value })}
                    />
                    <BrowseButton
                      target={{ folder: true }}
                      label="Browse for the recordings folder"
                      title="Choose the recordings folder"
                      onPicked={(path) => set({ recordingsDir: path })}
                    />
                  </span>
                  <small>Leave empty to use the default folder in Documents.</small>
                </label>
                <div className="settings-grid-2col">
                  <HotkeyCapture
                    id="pref-record-hotkey"
                    label="Record / Stop hotkey"
                    value={draft.recordHotkey}
                    otherHotkey={draft.screenshotHotkey}
                    onChange={(recordHotkey) => set({ recordHotkey })}
                  />
                  <HotkeyCapture
                    id="pref-screenshot-hotkey"
                    label="Region screenshot hotkey"
                    value={draft.screenshotHotkey}
                    otherHotkey={draft.recordHotkey}
                    onChange={(screenshotHotkey) => set({ screenshotHotkey })}
                  />
                </div>
                <label>
                  Mouse side buttons
                  <select
                    aria-label="Mouse side buttons"
                    value={draft.mouseButtons ?? "normal"}
                    onChange={(e) => set({ mouseButtons: e.target.value as MouseButtonsMode })}
                  >
                    <option value="normal">Normal (Back / Forward)</option>
                    <option value="swapped">Swapped (Forward / Back)</option>
                    <option value="off">Off (Disabled)</option>
                  </select>
                </label>
              </fieldset>

              <fieldset className="llm-group">
                <legend>
                  <span className="field-label-row">
                    Speaker recognition
                    <HelpPopover title="Speaker recognition" recommended="75%">
                      <p>
                        Minimum voice match confidence required to auto-approve speakers and allow
                        Automatic publishing to proceed without manual confirmation.
                      </p>
                    </HelpPopover>
                  </span>
                </legend>
                <div className="range-number-compact">
                  <RangeNumberField
                    id="pref-speaker-threshold"
                    label="Auto-confirm threshold"
                    unit="%"
                    min={50}
                    max={100}
                    step={1}
                    value={thresholdText}
                    onChange={(next) => {
                      setThresholdText(next);
                      const parsed = parseFormNumber(next);
                      if (Number.isFinite(parsed)) {
                        set({ speakerRecognitionThreshold: Math.round(parsed) / 100 });
                      }
                    }}
                  />
                </div>
              </fieldset>
            </div>

            {message && (
              <p
                className={message.kind === "error" ? "error" : "secret-result"}
                role={message.kind === "error" ? "alert" : "status"}
              >
                {message.text}
              </p>
            )}
            <div className="actions">
              <button type="submit" className="btn btn-record" disabled={!dirty}>
                Save preferences
              </button>
            </div>
          </form>
        </div>
      </div>

      <section aria-labelledby="connected-repos-heading">
        <h3 id="connected-repos-heading" className="sub-head">
          Connected project repositories
        </h3>
        <p className="section-hint">
          Git repositories linked to your projects. Pull to fetch remote changes or connect an
          existing folder or clone URL.
        </p>
        {repoError && (
          <p className="error" role="alert">
            {repoError}
          </p>
        )}
        {repos.length === 0 ? (
          <p className="empty">No connected project repositories yet.</p>
        ) : (
          <ul className="repos" aria-label="Project repositories">
            {repos.map((repo) => (
              <li key={repo.id}>
                <article className="panel quiet repo" aria-label={`Repository ${repo.id}`}>
                  <div className="panel-body">
                    <h4 className="card-title">
                      {repo.id}{" "}
                      <span className="badge badge-recovered">
                        {repo.kind === "clone" ? "Clone" : "Local"}
                      </span>
                      {repo.offline && <span className="badge badge-job-failed">Offline</span>}
                      {!repo.available && <span className="badge badge-job-failed">Missing</span>}
                    </h4>
                    <p className="card-when">{repo.remote ?? repo.path}</p>
                    <p className="repo-state">
                      {repoState(repo)}
                      {repo.offline && " · showing the state of the last successful pull"}
                    </p>
                    {repo.lastError && <p className="error">{repo.lastError}</p>}
                    {pulledInfo[repo.id] && (
                      <p className="repo-state" role="status">
                        {pulledInfo[repo.id]}
                      </p>
                    )}
                    {repo.remote !== null && (
                      <div className="card-actions">
                        <button
                          type="button"
                          className="btn btn-small"
                          aria-label={`Pull ${repo.id}`}
                          disabled={pullingRepo === repo.id}
                          onClick={() => handlePullRepo(repo)}
                        >
                          {pullingRepo === repo.id ? "Pulling…" : "Pull"}
                        </button>
                      </div>
                    )}
                  </div>
                </article>
              </li>
            ))}
          </ul>
        )}

        <div className="panel quiet" style={{ marginTop: 12 }}>
          <div className="panel-body">
            <form
              className="form"
              aria-label="Add project repository"
              onSubmit={(e) => {
                e.preventDefault();
                handleAddRepo();
              }}
            >
              <label>
                Repository source
                <select value={repoKind} onChange={(e) => setRepoKind(e.target.value as RepoKind)}>
                  <option value="clone">Clone from an address</option>
                  <option value="local">Use an existing folder</option>
                </select>
              </label>
              <label>
                {repoKind === "clone" ? "Repository address" : "Folder path"}
                <input
                  value={repoWhere}
                  placeholder={
                    repoKind === "clone"
                      ? "https://example.org/team/projects.git"
                      : "C:\\Users\\me\\projects"
                  }
                  onChange={(e) => setRepoWhere(e.target.value)}
                />
                <small>
                  {repoKind === "clone"
                    ? "Credentials come from the Git credential manager, never from this address."
                    : "The folder must exist; its projects will appear on the Projects page."}
                </small>
              </label>
              <div className="actions">
                <button
                  className="btn btn-small"
                  type="submit"
                  disabled={addingRepo || repoWhere.trim() === ""}
                >
                  {addingRepo ? (repoKind === "clone" ? "Cloning…" : "Adding…") : "Add repository"}
                </button>
              </div>
            </form>
          </div>
        </div>
      </section>

      <DetectionSettingsView />
      <BrowserExtension />
    </div>
  );
}
