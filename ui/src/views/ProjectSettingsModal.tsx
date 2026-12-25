import { SECRET_STORE } from "../platform";
import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { AudioRetentionHelp } from "../components/AudioRetentionHelp";
import { BrowseButton } from "../components/BrowseButton";
import { HelpPopover } from "../components/HelpPopover";
import { ReportModeHelpPopover } from "../components/ReportModeHelpPopover";
import {
  type TypeRow,
  duplicateTypes,
  emptyParticipant,
  isDirty,
  isInboxCycle,
  issueText,
  issuesOf,
  typeRows,
  withTypeRows,
} from "../cycles";
import { errorMessage } from "../hooks";
import type {
  CycleDetails,
  CycleDto,
  CycleIssue,
  CycleParticipant,
  CycleRepoView,
  DetailLevel,
  DetectedModels,
  DiscordBotCheck,
  DiscordBotTarget,
  GithubRepoChangePreview,
  GlobalPublishRules,
  LanguageSetting,
  ProjectPrefs,
  PublishingSecrets,
  ReportMode,
} from "../ipc/types";
import {
  DEFAULT_GLOBAL_RULES,
  UNCONFIGURED_TARGET_HINT,
  inheritOf,
  isDiscordConfigured,
  parseWebhook,
  resolvePublishRule,
} from "../publish";
import { MODE_HELP, MODE_NAMES, REPORT_MODES } from "../report-gate";
import { DeleteProjectSection } from "./DeleteProjectSection";
import { DiscordInviteBox } from "./DiscordInviteBox";
import { DiscordParticipantPicker } from "./DiscordParticipantPicker";
import { Modal } from "./Modal";
import { NotionTargetFields } from "./NotionTargetFields";
import { ProjectMemorySection } from "./ProjectMemorySection";
import { RuleChoice } from "./RuleChoice";
import { TemplateEditor } from "./TemplateEditor";
import { SaveFolderNotice } from "./SaveFolderNotice";

type SettingsTab = "local" | "people" | "report" | "integrations";

const LANGUAGES: { value: LanguageSetting; label: string }[] = [
  { value: "auto", label: "Auto" },
  { value: "en", label: "English" },
  { value: "pl", label: "Polish" },
];

const REPO_PART = /^[A-Za-z0-9_.-]+$/;

/** A default name for a new repository: the project id as a GitHub-safe slug. */
function suggestNewRepoName(id: string): string {
  const cleaned = id
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^[-.]+|[-.]+$/g, "");
  return cleaned === "" ? "meeting-notes" : cleaned;
}

/** `name` or `owner/name` typed for a new repository; null when GitHub would refuse it. */
function parseNewRepo(text: string): { owner: string | null; name: string } | null {
  const parts = text.trim().split("/");
  if (parts.length > 2) return null;
  const name = parts[parts.length - 1];
  const owner = parts.length === 2 ? parts[0] : null;
  const bad = (p: string) => !REPO_PART.test(p) || /^\.+$/.test(p);
  if (bad(name) || name.endsWith(".git") || (owner !== null && bad(owner))) return null;
  return { owner, name };
}

function FieldProblems({ issues, path }: { issues: CycleIssue[]; path: string }) {
  const here = issuesOf(issues, path);
  if (here.length === 0) return null;
  return (
    <small className="field-issue" role="alert">
      {here.map((i) => i.message).join(" ")}
    </small>
  );
}

export interface ProjectSettingsModalProps {
  cycleId: string;
  onClose: () => void;
  onSaved?: () => void;
  onDeleted?: () => void;
}

/**
 * Combined modal for project settings: machine-local preferences (local auto-export & LLM
 * override) plus shared cycle configuration (participants, glossary, report defaults, targets).
 */
export function ProjectSettingsModal({
  cycleId,
  onClose,
  onSaved,
  onDeleted,
}: ProjectSettingsModalProps) {
  const backend = useBackend();
  const [tab, setTab] = useState<SettingsTab>("local");
  // The Inbox has no integrations, learned style, project memory or delete button.
  const isInbox = isInboxCycle(cycleId);
  const [prefs, setPrefs] = useState<ProjectPrefs | null>(null);
  const [savedPrefs, setSavedPrefs] = useState<ProjectPrefs | null>(null);
  const [detected, setDetected] = useState<DetectedModels | null>(null);
  /** Whether the global setting keeps the audio; shown next to "use the global setting". */
  const [globalKeepsAudio, setGlobalKeepsAudio] = useState<boolean | null>(null);

  const [details, setDetails] = useState<CycleDetails | null>(null);
  const [cycle, setCycle] = useState<CycleDto | null>(null);
  const [rows, setRows] = useState<TypeRow[]>([]);
  const [issues, setIssues] = useState<CycleIssue[]>([]);

  const [savingPrefs, setSavingPrefs] = useState(false);
  const [savingCycle, setSavingCycle] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [repos, setRepos] = useState<CycleRepoView[]>([]);
  const [secrets, setSecrets] = useState<PublishingSecrets | null>(null);
  /** The global "When to publish" rules of the preferences, which a project follows by default. */
  const [globalRules, setGlobalRules] = useState<GlobalPublishRules>(DEFAULT_GLOBAL_RULES);
  /** The repositories and secrets are loaded: until then the configured state is unknown. */
  const [integrationsLoaded, setIntegrationsLoaded] = useState(false);
  const integrationsSeq = useRef(0);
  const [githubRepoInput, setGithubRepoInput] = useState("");
  const [githubApiInput, setGithubApiInput] = useState("");
  const [repoBusy, setRepoBusy] = useState(false);
  const [repoMsg, setRepoMsg] = useState<{
    text: string;
    kind: "status" | "error" | "warning";
  } | null>(null);
  /** The confirm step of creating a repository, of moving to another one or of disconnecting. */
  const [repoPanel, setRepoPanel] = useState<"create" | "switch" | "disconnect" | null>(null);
  /** What the change in the open confirm step would forget (asked from the backend). */
  const [repoPreview, setRepoPreview] = useState<GithubRepoChangePreview | null>(null);
  const [createInput, setCreateInput] = useState("");
  /** The button that opened the confirm step: focus goes back to it on cancel. */
  const repoTrigger = useRef<HTMLElement | null>(null);
  const repoConfirmRef = useRef<HTMLElement | null>(null);

  const [webhookInput, setWebhookInput] = useState("");
  const [webhookBusy, setWebhookBusy] = useState(false);
  const [webhookMsg, setWebhookMsg] = useState<{ text: string; kind: "status" | "error" } | null>(
    null,
  );
  const [storedWebhookRefs, setStoredWebhookRefs] = useState<Set<string>>(() => new Set());
  const [openTargets, setOpenTargets] = useState<{
    github: boolean;
    discord: boolean;
    notion: boolean;
  }>({ github: false, discord: false, notion: false });
  const [botChecking, setBotChecking] = useState(false);
  const [botCheck, setBotCheck] = useState<DiscordBotCheck | null>(null);
  const [botCheckError, setBotCheckError] = useState<string | null>(null);
  const [copiedProjectId, setCopiedProjectId] = useState(false);
  const copyTimer = useRef<number | null>(null);
  // A confirm step takes the focus: the confirm button, or the name field when one is typed.
  useEffect(() => {
    if (repoPanel) repoConfirmRef.current?.focus();
  }, [repoPanel]);
  useEffect(
    () => () => {
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
    },
    [],
  );
  const copyProjectId = async (id: string) => {
    try {
      if (!navigator.clipboard) throw new Error("Clipboard unavailable");
      await navigator.clipboard.writeText(id);
      setCopiedProjectId(true);
      if (copyTimer.current !== null) window.clearTimeout(copyTimer.current);
      copyTimer.current = window.setTimeout(() => setCopiedProjectId(false), 1800);
    } catch {
      setCopiedProjectId(false);
    }
  };

  const projectIdInputId = useId();
  const reportFolderInputId = useId();
  const webhookRefInputId = useId();
  const webhookSecretInputId = useId();

  const adoptCycle = useCallback((d: CycleDetails) => {
    setDetails(d);
    setCycle(structuredClone(d.cycle));
    setRows(typeRows(d.cycle.report.byType));
    setIssues(d.issues);
  }, []);

  const loadIntegrations = useCallback(
    (repoId?: string) => {
      const seq = ++integrationsSeq.current;
      void Promise.all([
        backend.listCycleRepos(),
        backend.publishingSecrets(),
        backend.getSettings().catch(() => null),
      ])
        .then(([repoList, sec, prefs]) => {
          if (seq !== integrationsSeq.current) return;
          setRepos(repoList);
          setSecrets(sec);
          if (prefs?.publishRules) setGlobalRules(prefs.publishRules);
          setIntegrationsLoaded(true);
          if (repoId) {
            const match = repoList.find((r) => r.id === repoId);
            if (match) {
              setGithubRepoInput(match.githubRepo ?? "");
              setGithubApiInput(match.githubApi ?? "");
            }
          }
        })
        .catch(() => {
          if (seq === integrationsSeq.current) setIntegrationsLoaded(true);
        });
    },
    [backend],
  );

  useEffect(() => {
    const seq = integrationsSeq;
    return () => {
      // A load that finishes after the dialog closed is ignored.
      seq.current += 1;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    void backend
      .getProjectPrefs(cycleId)
      .then((p) => {
        if (cancelled) return;
        setPrefs(p);
        setSavedPrefs(structuredClone(p));
      })
      .catch((e) => !cancelled && setError(errorMessage(e)));
    void backend
      .getCycle(cycleId)
      .then((d) => {
        if (cancelled) return;
        adoptCycle(d);
        loadIntegrations(d.repoId);
      })
      .catch((e) => !cancelled && setError(errorMessage(e)));
    void backend
      .autoDetectModels()
      .then((d) => !cancelled && setDetected(d))
      .catch(() => undefined);
    void backend
      .getProcessingSettings()
      .then((p) => !cancelled && setGlobalKeepsAudio(p.audioRetention.mode !== "delete"))
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [backend, cycleId, adoptCycle, loadIntegrations]);

  const editedCycle = useMemo(() => (cycle ? withTypeRows(cycle, rows) : null), [cycle, rows]);
  const cycleDirty =
    details !== null && editedCycle !== null && isDirty(details.cycle, editedCycle);
  const prefsDirty =
    prefs !== null && savedPrefs !== null && JSON.stringify(prefs) !== JSON.stringify(savedPrefs);
  const dupTypes = duplicateTypes(rows);

  const saveLocalPrefs = async () => {
    if (!prefs) return;
    setError(null);
    setMessage(null);
    setSavingPrefs(true);
    try {
      const next = await backend.saveProjectPrefs({
        ...prefs,
        llmKindOverride: prefs.llmKindOverride || null,
        llmModelOverride: prefs.llmKindOverride ? prefs.llmModelOverride?.trim() || null : null,
        audioRetention: prefs.audioRetention || null,
      });
      setPrefs(next);
      setSavedPrefs(structuredClone(next));
      setMessage("Local preferences saved.");
      onSaved?.();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSavingPrefs(false);
    }
  };

  const saveCycleSettings = async () => {
    if (!editedCycle) return;
    setError(null);
    setMessage(null);
    setSavingCycle(true);
    try {
      const res = await backend.saveCycle(editedCycle);
      if (res.saved && res.details) {
        adoptCycle(res.details);
        setMessage(
          res.warnings.length > 0
            ? `Project settings saved. ${res.warnings.join(" ")}`
            : "Project settings saved.",
        );
        onSaved?.();
      } else {
        setIssues(res.issues);
        setOpenTargets((cur) => ({
          github: cur.github || res.issues.some((i) => i.path.startsWith("targets.github")),
          discord: cur.discord || res.issues.some((i) => i.path.startsWith("targets.discord")),
          notion: cur.notion || res.issues.some((i) => i.path.startsWith("targets.notion")),
        }));
        setError("Fix the highlighted project settings before saving.");
      }
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSavingCycle(false);
    }
  };

  const patchCycle = (p: Partial<CycleDto>) => cycle && setCycle({ ...cycle, ...p });
  const setParticipant = (i: number, p: Partial<CycleParticipant>) =>
    cycle &&
    patchCycle({ participants: cycle.participants.map((x, j) => (j === i ? { ...x, ...p } : x)) });
  const setReport = (p: Partial<CycleDto["report"]>) =>
    cycle && patchCycle({ report: { ...cycle.report, ...p } });
  const setTargets = (p: Partial<CycleDto["targets"]>) =>
    cycle && patchCycle({ targets: { ...cycle.targets, ...p } });

  const templateNames = details?.templates.map((t) => t.name) ?? [];
  const github = cycle?.targets.github;
  const discordRef = cycle?.targets.discord;
  const notion = cycle?.targets.notion;
  const currentRepo = details ? repos.find((r) => r.id === details.repoId) : undefined;
  const repoLinkDirty =
    currentRepo !== undefined &&
    (githubRepoInput.trim() !== (currentRepo.githubRepo ?? "") ||
      githubApiInput.trim() !== (currentRepo.githubApi ?? ""));
  /** The report target as shown; a value is written only when the person changes something. */
  const githubTarget: NonNullable<CycleDto["targets"]["github"]> = github ?? { path: "meetings" };
  const repoIsLocal = currentRepo?.kind === "local";
  const linkedName = currentRepo?.githubRepo ?? null;
  const repoLinked = Boolean(linkedName ?? currentRepo?.remote);
  const linkedRepoLabel = !currentRepo
    ? "loading"
    : (linkedName ?? currentRepo.remote ?? "Local only (no GitHub)");
  const newRepoName = githubRepoInput.trim();
  /** Moving from one repository to a different one: the old issue state is cleared. */
  const repoSwitchPending =
    linkedName !== null &&
    newRepoName !== "" &&
    (newRepoName.toLowerCase() !== linkedName.toLowerCase() ||
      githubApiInput.trim() !== (currentRepo?.githubApi ?? ""));
  const createParsed = parseNewRepo(createInput);
  const createdRepoPreview = createParsed
    ? `${createParsed.owner ?? "your account"}/${createParsed.name}`
    : "(enter a valid name)";
  const forgottenTicks = repoPreview?.forgottenTicks ?? 0;
  const forgetSentence = `${forgottenTicks} local tick${forgottenTicks === 1 ? "" : "s"} will be forgotten`;
  const oldRepoLabel = linkedName ?? currentRepo?.remote ?? "the old repository";
  /** What replacing the linked repository throws away; the same words for every project kind. */
  const repoSwitchWarning = `Meetings and issues already published stay in ${oldRepoLabel}; they are not moved. The new repository starts empty. The issue list kept by the app is cleared and ${forgetSentence} (tasks you ticked as done from the old issues). The project must be idle (no recording, processing or publishing).`;

  const slug = (cycle?.id ?? cycleId).toLowerCase();
  const discordView: NonNullable<CycleDto["targets"]["discord"]> = discordRef ?? {
    webhook: `cred:discord/${slug}`,
    publish: "off",
  };
  const discordEnabled = discordRef != null && discordRef.publish !== "off";
  const notionView: NonNullable<CycleDto["targets"]["notion"]> = notion ?? {
    token: `cred:notion/${slug}`,
    database: "",
    properties: { title: "Name", key: "BBB key" },
    publish: "off",
  };
  const notionEnabled = notion != null && notion.publish !== "off";

  const trimmedWebhookRef = discordView.webhook?.trim() ?? "";
  const validWebhookRef = /^cred:[A-Za-z0-9][A-Za-z0-9_./-]*$/.test(trimmedWebhookRef);
  const matchedSecret = validWebhookRef
    ? secrets?.targets.find((t) => t.reference === trimmedWebhookRef)
    : undefined;
  const isWebhookSet = Boolean(matchedSecret?.set || storedWebhookRefs.has(trimmedWebhookRef));

  const savedBot = details?.cycle.targets.discord?.bot ?? null;
  const currentBot = discordRef?.bot ?? null;
  const hasSavedDiscordBot = savedBot !== null;
  const botDirty = JSON.stringify(savedBot) !== JSON.stringify(currentBot);
  const savedNotion = details?.cycle.targets.notion ?? null;
  const currentNotion = notion ?? null;
  const notionConnectionDirty =
    savedNotion === null ||
    currentNotion === null ||
    savedNotion.token !== currentNotion.token ||
    savedNotion.database !== currentNotion.database ||
    (savedNotion.dataSource ?? "") !== (currentNotion.dataSource ?? "");

  const defaultBotTarget = (): DiscordBotTarget => ({
    token: `cred:discord-bot/${slug}`,
    guild: "",
    channel: "",
    thread: true,
    editOnCorrection: true,
  });

  /** Editing a bot field makes an earlier channel check stale. */
  const patchBot = (p: Partial<DiscordBotTarget>) => {
    if (!discordView.bot) return;
    setBotCheck(null);
    setBotCheckError(null);
    setTargets({ discord: { ...discordView, bot: { ...discordView.bot, ...p } } });
  };

  const setDiscordMode = (mode: "webhook" | "bot") => {
    setBotCheck(null);
    setBotCheckError(null);
    if (mode === "bot") {
      // A pasted webhook URL is never kept once the bot is the delivery mode.
      setWebhookInput("");
      setWebhookMsg(null);
    }
    setTargets({
      discord:
        mode === "bot"
          ? {
              bot: discordView.bot ?? defaultBotTarget(),
              publish: discordView.publish,
              ...(discordView.template ? { template: discordView.template } : {}),
            }
          : {
              webhook: discordView.webhook ?? `cred:discord/${slug}`,
              publish: discordView.publish,
              ...(discordView.template ? { template: discordView.template } : {}),
            },
    });
  };
  const modeRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const onModeKey = (e: React.KeyboardEvent, i: number) => {
    const last = 1;
    let to: number;
    if (e.key === "ArrowRight" || e.key === "ArrowDown") to = i === last ? 0 : i + 1;
    else if (e.key === "ArrowLeft" || e.key === "ArrowUp") to = i === 0 ? last : i - 1;
    else if (e.key === "Home") to = 0;
    else if (e.key === "End") to = last;
    else return;
    e.preventDefault();
    modeRefs.current[to]?.focus();
    setDiscordMode(to === 0 ? "webhook" : "bot");
  };

  const checkDiscordBot = () => {
    if (botDirty) {
      setBotCheck(null);
      setBotCheckError(
        "Save the project settings first so the bot settings are stored, then check.",
      );
      return;
    }
    setBotChecking(true);
    setBotCheck(null);
    setBotCheckError(null);
    backend
      .testDiscordBot(cycleId)
      .then(setBotCheck)
      .catch((e) => setBotCheckError(errorMessage(e)))
      .finally(() => setBotChecking(false));
  };

  const closeRepoPanel = () => {
    setRepoPanel(null);
    setRepoPreview(null);
    repoTrigger.current?.focus();
  };

  /** Opens a confirm step after asking the backend what the change would forget. */
  const openRepoPanel = async (
    panel: "create" | "switch" | "disconnect",
    repo: string,
    api: string,
    trigger: HTMLElement | null,
  ): Promise<boolean> => {
    if (!details) return false;
    repoTrigger.current = trigger;
    setRepoMsg(null);
    setRepoBusy(true);
    try {
      const p = await backend.previewGithubRepoChange(
        details.repoId,
        repo,
        api,
        panel === "create",
      );
      if (panel === "switch" && !p.clears) return false;
      setRepoPreview(p);
      setRepoPanel(panel);
      return true;
    } catch (e) {
      setRepoMsg({ text: errorMessage(e), kind: "error" });
      return true;
    } finally {
      setRepoBusy(false);
    }
  };

  const applyGithubLink = async (
    repo: string,
    api: string,
    okText: (saved: CycleRepoView) => string,
  ) => {
    if (!details) return;
    setRepoMsg(null);
    setRepoPanel(null);
    setRepoPreview(null);
    setRepoBusy(true);
    try {
      const saved = await backend.setGithubRepo(details.repoId, repo, api);
      setGithubRepoInput(saved.githubRepo ?? "");
      setGithubApiInput(saved.githubApi ?? "");
      setRepos((cur) => cur.map((r) => (r.id === saved.id ? saved : r)));
      setRepoMsg(
        saved.warning
          ? { text: `${okText(saved)} ${saved.warning}`, kind: "warning" }
          : { text: okText(saved), kind: "status" },
      );
      onSaved?.();
    } catch (e) {
      setRepoMsg({ text: errorMessage(e), kind: "error" });
    } finally {
      setRepoBusy(false);
    }
  };

  /**
   * Saves the typed link. Moving to a different repository (any project kind) asks first: it
   * clears the old issue state. `confirmed` is true after that step.
   */
  const saveGithubLink = async (confirmed = false, trigger: HTMLElement | null = null) => {
    if (!confirmed) {
      const asked = await openRepoPanel(
        "switch",
        githubRepoInput.trim(),
        githubApiInput.trim(),
        trigger,
      );
      if (asked) return;
    }
    await applyGithubLink(
      githubRepoInput.trim(),
      githubApiInput.trim(),
      () => "GitHub repository link saved.",
    );
  };

  /** Clears the link after the confirm step. The Git remote is not touched unless it was ours. */
  const disconnectGithub = () =>
    applyGithubLink("", "", (saved) =>
      saved.remote
        ? `The GitHub link was cleared. The Git remote ${saved.remote} stays on the project folder.`
        : "Disconnected from GitHub: the project is local only.",
    );

  /** Creates the private repository after the confirm step; the token never reaches the UI. */
  const createGithubRepo = async () => {
    if (!createParsed) return;
    setRepoMsg(null);
    setRepoBusy(true);
    try {
      const outcome = await backend.createProjectGithubRepo(cycleId, {
        name: createParsed.name,
        owner: createParsed.owner,
        confirmed: true,
      });
      const created = outcome.status === "created";
      // Created but not linked needs the person's attention: not the success style.
      const kind = !created ? "error" : outcome.linked === false ? "warning" : "status";
      setRepoMsg({ text: outcome.message, kind });
      if (created) {
        setRepoPanel(null);
        setRepoPreview(null);
        if (details) loadIntegrations(details.repoId);
        onSaved?.();
      }
    } catch (e) {
      setRepoMsg({ text: errorMessage(e), kind: "error" });
    } finally {
      setRepoBusy(false);
    }
  };

  const repoMessage = repoMsg && (
    <p
      className={
        repoMsg.kind === "error"
          ? "error"
          : repoMsg.kind === "warning"
            ? "notice notice-warn"
            : "secret-result"
      }
      role={repoMsg.kind === "status" ? "status" : "alert"}
    >
      {repoMsg.text}
    </p>
  );

  const testGithubLink = async () => {
    setRepoMsg(null);
    setRepoBusy(true);
    try {
      const r = await backend.testGithubAccess(cycleId);
      setRepoMsg({ text: r.message, kind: r.ok ? "status" : "error" });
    } catch (e) {
      setRepoMsg({ text: errorMessage(e), kind: "error" });
    } finally {
      setRepoBusy(false);
    }
  };

  const storeDiscordWebhook = async () => {
    if (!validWebhookRef) return;
    const problem = parseWebhook(webhookInput);
    if (typeof problem === "string") {
      setWebhookMsg({ text: problem, kind: "error" });
      return;
    }
    setWebhookMsg(null);
    setWebhookBusy(true);
    try {
      await backend.setTargetSecret(trimmedWebhookRef, webhookInput);
      setWebhookInput("");
      setStoredWebhookRefs((cur) => new Set(cur).add(trimmedWebhookRef));
      const sec = await backend.publishingSecrets();
      setSecrets(sec);
      setWebhookMsg({ text: "Webhook stored.", kind: "status" });
      onSaved?.();
    } catch (e) {
      setWebhookMsg({ text: errorMessage(e), kind: "error" });
    } finally {
      setWebhookBusy(false);
    }
  };

  const clearDiscordWebhook = async () => {
    if (!validWebhookRef) return;
    setWebhookMsg(null);
    setWebhookBusy(true);
    try {
      await backend.clearTargetSecret(trimmedWebhookRef);
      setStoredWebhookRefs((cur) => {
        const next = new Set(cur);
        next.delete(trimmedWebhookRef);
        return next;
      });
      const sec = await backend.publishingSecrets();
      setSecrets(sec);
      setWebhookMsg({ text: "Webhook removed.", kind: "status" });
      onSaved?.();
    } catch (e) {
      setWebhookMsg({ text: errorMessage(e), kind: "error" });
    } finally {
      setWebhookBusy(false);
    }
  };

  const testDiscordSecret = async () => {
    if (!validWebhookRef) return;
    setWebhookMsg(null);
    setWebhookBusy(true);
    try {
      const res = await backend.testDiscordWebhook(trimmedWebhookRef);
      setWebhookMsg({ text: res.message, kind: res.ok ? "status" : "error" });
    } catch (e) {
      setWebhookMsg({ text: errorMessage(e), kind: "error" });
    } finally {
      setWebhookBusy(false);
    }
  };

  return (
    <Modal title={`Project Settings · ${cycle?.name ?? "Project"}`} onClose={onClose} wide>
      <div className="pane-toggle" role="tablist" aria-label="Project settings sections">
        <button
          type="button"
          role="tab"
          aria-selected={tab === "local"}
          className={tab === "local" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          onClick={() => setTab("local")}
        >
          Local &amp; AI
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "people"}
          className={tab === "people" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          onClick={() => setTab("people")}
        >
          People &amp; Glossary
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "report"}
          className={tab === "report" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          onClick={() => setTab("report")}
        >
          Report &amp; Templates
        </button>
        {!isInbox && (
          <button
            type="button"
            role="tab"
            aria-selected={tab === "integrations"}
            className={
              tab === "integrations" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"
            }
            onClick={() => setTab("integrations")}
          >
            Integrations
          </button>
        )}
      </div>

      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {message && (
        <p className="valid-note" role="status">
          {message}
        </p>
      )}

      {tab === "local" && prefs && (
        <form
          className="form"
          aria-label="Machine-local project preferences"
          onSubmit={(e) => {
            e.preventDefault();
            void saveLocalPrefs();
          }}
        >
          <p className="section-hint">
            These preferences stay on this computer only and are never committed to the project
            repository.
          </p>

          <fieldset>
            <legend>
              Local folder auto-save{" "}
              <HelpPopover
                title="Local folder auto-save"
                text="Automatically export a standalone Markdown (.md) copy of each finished meeting note to a folder on this PC."
              />
            </legend>
            <label className="check">
              <input
                type="checkbox"
                checked={prefs.localSaveEnabled}
                onChange={(e) => {
                  const checked = e.target.checked;
                  setPrefs({
                    ...prefs,
                    localSaveEnabled: checked,
                    localSaveDir:
                      checked && prefs.localSaveDir.trim() === "" && detected?.defaultLocalSaveDir
                        ? detected.defaultLocalSaveDir
                        : prefs.localSaveDir,
                  });
                }}
              />
              Auto-export finished notes as Markdown (.md) for this project
            </label>
            <label>
              Local export folder
              <span className="path-row">
                <input
                  aria-label="Local export folder"
                  value={prefs.localSaveDir}
                  placeholder={detected?.defaultLocalSaveDir || "Documents\\BlahBlahBot\\notes"}
                  onChange={(e) => setPrefs({ ...prefs, localSaveDir: e.target.value })}
                />
                <BrowseButton
                  target={{ folder: true }}
                  label="Browse for the local export folder"
                  title="Choose the export folder"
                  onPicked={(path) => setPrefs({ ...prefs, localSaveDir: path })}
                />
              </span>
              <small>
                Leave empty to fall back to the global folder in Settings. In a project that
                publishes nowhere, approved meetings are also copied to the folder set here.
              </small>
            </label>
            <SaveFolderNotice folder={savedPrefs?.localSaveDir ?? ""} />
          </fieldset>

          <fieldset>
            <legend>
              AI model override{" "}
              <HelpPopover
                title="Per-project AI override"
                text="Override the global language model for this project only — for example, use a smaller local model or a remote API for a specific project."
                recommended="Use global model (Default)"
              />
            </legend>
            <label>
              Model backend for this project
              <select
                aria-label="Model backend override"
                value={prefs.llmKindOverride ?? ""}
                onChange={(e) =>
                  setPrefs({
                    ...prefs,
                    llmKindOverride: e.target.value === "" ? null : e.target.value,
                  })
                }
              >
                <option value="">Use global model (Default)</option>
                <option value="managed">Managed local model (llama-server)</option>
                <option value="external">External server (OpenAI-compatible)</option>
                <option value="cloud">Cloud API (per-meeting confirmation)</option>
              </select>
            </label>
            {prefs.llmKindOverride && (
              <label>
                Model name or GGUF path (optional)
                <input
                  aria-label="Model override value"
                  list="project-detected-models"
                  value={prefs.llmModelOverride ?? ""}
                  placeholder={
                    prefs.llmKindOverride === "managed"
                      ? "D:\\Models\\gemma-4-12b-q4_k_m.gguf"
                      : "e.g. gpt-4o-mini or local-model"
                  }
                  onChange={(e) => setPrefs({ ...prefs, llmModelOverride: e.target.value || null })}
                />
                {detected && detected.llmModels.length > 0 && (
                  <datalist id="project-detected-models">
                    {detected.llmModels.map((m) => (
                      <option key={m} value={m} />
                    ))}
                  </datalist>
                )}
              </label>
            )}
          </fieldset>

          <fieldset>
            <legend>
              Audio after processing <AudioRetentionHelp />
            </legend>
            <label>
              Keep audio of this project&apos;s meetings
              <select
                aria-label="Audio retention override"
                value={prefs.audioRetention ?? ""}
                onChange={(e) =>
                  setPrefs({
                    ...prefs,
                    audioRetention:
                      e.target.value === "" ? null : (e.target.value as "keep" | "delete"),
                  })
                }
              >
                <option value="">
                  Use the global setting
                  {globalKeepsAudio === null
                    ? ""
                    : globalKeepsAudio
                      ? " (currently: keep audio)"
                      : " (currently: delete audio)"}
                </option>
                <option value="keep">Keep the audio</option>
                <option value="delete">Delete the audio after processing</option>
              </select>
              <small>
                Deleting happens only after a meeting was processed successfully and its report is
                ready. The transcript, report, key screenshots and voice sample clips are always
                kept.
              </small>
            </label>
          </fieldset>

          <div className="actions">
            <button className="btn btn-ghost" type="button" onClick={onClose}>
              Close
            </button>
            <button className="btn btn-record" type="submit" disabled={!prefsDirty || savingPrefs}>
              {savingPrefs ? "Saving…" : "Save local preferences"}
            </button>
          </div>
        </form>
      )}

      {tab === "local" && isInbox && (
        <p className="section-hint" role="note">
          The default project is for one-off meetings: notes do not link to each other, nothing is
          published, nothing is carried from earlier recordings and only your tasks are listed. You
          can rename it, but it cannot be deleted.
        </p>
      )}

      {tab === "local" && !isInbox && (
        <DeleteProjectSection
          cycleId={cycleId}
          projectName={cycle?.name ?? cycleId}
          onDeleted={() => {
            onDeleted?.();
            if (!onDeleted) onClose();
          }}
        />
      )}

      {tab !== "local" && cycle && details && (
        <div className="form">
          {issues.length > 0 && (
            <div className="issues" role="alert" aria-label="Problems">
              <strong>
                {issues.length === 1 ? "1 problem" : `${issues.length} problems`} in project config:
              </strong>
              <ul>
                {issues.map((i, n) => (
                  <li key={n}>{issueText(i)}</li>
                ))}
              </ul>
            </div>
          )}

          {tab === "people" && (
            <>
              <div className="form-row">
                <label>
                  Project name
                  <input
                    aria-label="Project name"
                    value={cycle.name}
                    onChange={(e) => patchCycle({ name: e.target.value })}
                  />
                  <FieldProblems issues={issues} path="name" />
                </label>
              </div>
              <details className="brief-done" style={{ marginTop: 0 }}>
                <summary>Advanced</summary>
                <div className="field-block">
                  <div className="field-label-row">
                    <label htmlFor={projectIdInputId}>Project ID</label>
                    <HelpPopover
                      title="Project ID"
                      text="The internal folder name in the repository and issue label prefix. It cannot be renamed after creation."
                    />
                  </div>
                  <span className="path-row">
                    <input id={projectIdInputId} value={cycle.id} readOnly aria-readonly="true" />
                    <button
                      type="button"
                      className="btn btn-small btn-ghost"
                      onClick={() => void copyProjectId(cycle.id)}
                    >
                      {copiedProjectId ? "Copied" : "Copy"}
                    </button>
                  </span>
                </div>
              </details>

              <h4 className="field-head">Participants</h4>
              <p className="section-hint">
                People in this project. Voice recognition and task assignees link to each
                person&apos;s ID.
              </p>
              <ul className="rows" aria-label="Participants">
                {cycle.participants.map((p, i) => {
                  const at = `participants[${i}]`;
                  const kind = p.discord ? (p.discord.roleId !== undefined ? "role" : "user") : "";
                  const discordId = p.discord?.userId ?? p.discord?.roleId ?? "";
                  return (
                    <li key={i} className="row-grid">
                      <label>
                        ID
                        <input
                          aria-label={`Participant ${i + 1} id`}
                          value={p.id}
                          onChange={(e) => setParticipant(i, { id: e.target.value })}
                        />
                        <FieldProblems issues={issues} path={`${at}.id`} />
                      </label>
                      <label>
                        Name
                        <input
                          aria-label={`Participant ${i + 1} name`}
                          value={p.name}
                          onChange={(e) => setParticipant(i, { name: e.target.value })}
                        />
                        <FieldProblems issues={issues} path={`${at}.name`} />
                      </label>
                      <label>
                        GitHub login
                        <input
                          aria-label={`Participant ${i + 1} GitHub login`}
                          value={p.github ?? ""}
                          onChange={(e) =>
                            setParticipant(i, { github: e.target.value || undefined })
                          }
                        />
                        <FieldProblems issues={issues} path={`${at}.github`} />
                      </label>
                      <label>
                        Discord
                        <select
                          aria-label={`Participant ${i + 1} Discord kind`}
                          value={kind}
                          onChange={(e) => {
                            const v = e.target.value;
                            setParticipant(i, {
                              discord:
                                v === ""
                                  ? undefined
                                  : v === "role"
                                    ? { roleId: discordId }
                                    : { userId: discordId },
                            });
                          }}
                        >
                          <option value="">None</option>
                          <option value="user">User ID</option>
                          <option value="role">Role ID</option>
                        </select>
                      </label>
                      {kind !== "" && (
                        <label>
                          Discord ID
                          <input
                            aria-label={`Participant ${i + 1} Discord id`}
                            value={discordId}
                            inputMode="numeric"
                            onChange={(e) =>
                              setParticipant(i, {
                                discord:
                                  kind === "role"
                                    ? { roleId: e.target.value }
                                    : { userId: e.target.value },
                              })
                            }
                          />
                          <FieldProblems issues={issues} path={`${at}.discord.user_id`} />
                          <FieldProblems issues={issues} path={`${at}.discord.role_id`} />
                        </label>
                      )}
                      <button
                        className="btn btn-small btn-ghost row-remove"
                        type="button"
                        aria-label={`Remove participant ${i + 1}`}
                        onClick={() =>
                          patchCycle({
                            participants: cycle.participants.filter((_, j) => j !== i),
                          })
                        }
                      >
                        Remove
                      </button>
                      {hasSavedDiscordBot && (
                        <div className="row-span">
                          <DiscordParticipantPicker
                            cycleId={cycleId}
                            participantIndex={i}
                            participantName={p.name}
                            kind={kind}
                            onPick={(discord) => setParticipant(i, { discord })}
                          />
                        </div>
                      )}
                    </li>
                  );
                })}
              </ul>
              <button
                className="btn btn-small"
                type="button"
                onClick={() =>
                  patchCycle({ participants: [...cycle.participants, emptyParticipant()] })
                }
              >
                Add participant
              </button>

              <h4 className="field-head">Glossary</h4>
              <p className="section-hint">
                Project acronyms or domain terms to spell accurately in transcripts and notes. Put
                the most important ones first: transcription uses only about the first 200
                characters of the terms.
              </p>
              <ul className="rows" aria-label="Glossary">
                {cycle.glossary.map((g, i) => (
                  <li key={i} className="row-grid">
                    <label>
                      Term
                      <input
                        aria-label={`Glossary term ${i + 1}`}
                        value={g.term}
                        onChange={(e) =>
                          patchCycle({
                            glossary: cycle.glossary.map((x, j) =>
                              j === i ? { ...x, term: e.target.value } : x,
                            ),
                          })
                        }
                      />
                      <FieldProblems issues={issues} path={`glossary[${i}].term`} />
                    </label>
                    <label>
                      Hint
                      <input
                        aria-label={`Glossary hint ${i + 1}`}
                        value={g.hint ?? ""}
                        onChange={(e) =>
                          patchCycle({
                            glossary: cycle.glossary.map((x, j) =>
                              j === i ? { ...x, hint: e.target.value || undefined } : x,
                            ),
                          })
                        }
                      />
                    </label>
                    <button
                      className="btn btn-small btn-ghost row-remove"
                      type="button"
                      aria-label={`Remove glossary term ${i + 1}`}
                      onClick={() =>
                        patchCycle({ glossary: cycle.glossary.filter((_, j) => j !== i) })
                      }
                    >
                      Remove
                    </button>
                  </li>
                ))}
              </ul>
              <button
                className="btn btn-small"
                type="button"
                onClick={() => patchCycle({ glossary: [...cycle.glossary, { term: "" }] })}
              >
                Add term
              </button>
            </>
          )}

          {tab === "report" && (
            <>
              <div className="form-row">
                <label>
                  Transcription language
                  <select
                    aria-label="Transcription language"
                    value={cycle.languages.asr}
                    onChange={(e) =>
                      patchCycle({
                        languages: { ...cycle.languages, asr: e.target.value as LanguageSetting },
                      })
                    }
                  >
                    {LANGUAGES.map((l) => (
                      <option key={l.value} value={l.value}>
                        {l.label}
                      </option>
                    ))}
                  </select>
                </label>
                <label>
                  Report language
                  <select
                    aria-label="Report language"
                    value={cycle.languages.output}
                    onChange={(e) =>
                      patchCycle({
                        languages: {
                          ...cycle.languages,
                          output: e.target.value as LanguageSetting,
                        },
                      })
                    }
                  >
                    {LANGUAGES.map((l) => (
                      <option key={l.value} value={l.value}>
                        {l.label}
                      </option>
                    ))}
                  </select>
                </label>
              </div>

              <label>
                Custom AI instruction
                <textarea
                  rows={3}
                  value={cycle.report.instruction}
                  placeholder="Group tasks by person, keep summaries concise."
                  onChange={(e) => setReport({ instruction: e.target.value })}
                />
              </label>

              <label>
                Report detail level
                <select
                  aria-label="Report detail level"
                  value={cycle.report.detailLevel ?? "standard"}
                  onChange={(e) => setReport({ detailLevel: e.target.value as DetailLevel })}
                >
                  <option value="short">Short: key decisions, tasks and open questions</option>
                  <option value="standard">Standard</option>
                  <option value="detailed">
                    Detailed: also reasons, numbers, deadlines and people
                  </option>
                </select>
              </label>

              {!isInbox && (
                <div className="project-style-box" aria-label="Project style">
                  <div className="field-label-row">
                    <h4 className="field-head" style={{ margin: 0 }}>
                      Project style
                    </h4>
                    <HelpPopover
                      title="Project style"
                      text="Auto mode learns the section order, names and item phrasing from your last 3 approved or published meetings (plus any sections you add manually in Edit sections) and reuses them for later meetings."
                      recommended="On"
                    />
                  </div>
                  <label className="check-row">
                    <input
                      type="checkbox"
                      aria-label="Follow project style"
                      checked={cycle.report.followStyle ?? true}
                      onChange={(e) => setReport({ followStyle: e.target.checked })}
                    />
                    <span>Follow project style</span>
                  </label>
                  {(() => {
                    const style = cycle.report.style;
                    const hasSections = Boolean(style && (style.sections?.length ?? 0) > 0);
                    const hasItemStyle = Boolean(style?.itemStyle?.trim());
                    const hasStyle = hasSections || hasItemStyle;
                    const learnedCount = style?.learnedFrom?.length ?? 0;
                    return (
                      <>
                        {hasStyle && style ? (
                          <div className="style-preview" aria-label="Project style preview">
                            {hasSections && (
                              <ol
                                className="style-sections-list"
                                aria-label="Project style sections"
                              >
                                {(style.sections ?? []).map((sec) => (
                                  <li key={sec.id}>
                                    <div className="style-section-row">
                                      <strong>{sec.title}</strong>
                                      {sec.manual && <span className="chip">manual</span>}
                                      {sec.renderEmpty && (
                                        <span className="chip">show when empty</span>
                                      )}
                                      {sec.description && (
                                        <span className="muted"> — {sec.description}</span>
                                      )}
                                    </div>
                                  </li>
                                ))}
                              </ol>
                            )}
                            {hasItemStyle && <small className="muted">{style.itemStyle}</small>}
                            {learnedCount > 0 && (
                              <small className="muted">
                                Learned from {learnedCount}{" "}
                                {learnedCount === 1 ? "meeting" : "meetings"}.
                              </small>
                            )}
                          </div>
                        ) : (
                          <small className="muted">
                            No project style learned yet. Approve or publish a meeting, or customize
                            sections in a draft, to build it.
                          </small>
                        )}
                        <div className="actions" style={{ marginTop: "0.4rem" }}>
                          <button
                            className="btn btn-small btn-ghost"
                            type="button"
                            disabled={!hasStyle}
                            onClick={() => setReport({ style: null, resetStyle: true })}
                          >
                            Reset style
                          </button>
                        </div>
                      </>
                    );
                  })()}
                </div>
              )}

              {!isInbox && <ProjectMemorySection cycleId={cycleId} />}

              <details className="advanced-section">
                <summary>Advanced</summary>
                <div className="form" style={{ marginTop: "0.75rem" }}>
                  <div className="form-row">
                    <div className="field-block">
                      <div className="field-label-row">
                        <label htmlFor="project-default-mode">Default report mode</label>
                        <ReportModeHelpPopover title="Default report mode" recommended="Auto" />
                      </div>
                      <select
                        id="project-default-mode"
                        aria-label="Default report mode"
                        value={cycle.report.defaultMode}
                        onChange={(e) => setReport({ defaultMode: e.target.value as ReportMode })}
                      >
                        {REPORT_MODES.map((m) => (
                          <option key={m} value={m}>
                            {MODE_NAMES[m]}
                          </option>
                        ))}
                      </select>
                      <small>{MODE_HELP[cycle.report.defaultMode]}</small>
                    </div>
                    <div className="field-block">
                      <div className="field-label-row">
                        <label htmlFor="project-default-template">Default template</label>
                        <HelpPopover
                          title="Default template"
                          text="The section template used when a meeting uses Template mode or has no matching meeting type. Change this only if you created a custom template below."
                          recommended="default"
                        />
                      </div>
                      <select
                        id="project-default-template"
                        aria-label="Default template"
                        value={cycle.report.defaultTemplate}
                        onChange={(e) => setReport({ defaultTemplate: e.target.value })}
                      >
                        {!templateNames.includes(cycle.report.defaultTemplate) && (
                          <option value={cycle.report.defaultTemplate}>
                            {cycle.report.defaultTemplate} (missing)
                          </option>
                        )}
                        {templateNames.map((n) => (
                          <option key={n} value={n}>
                            {n}
                          </option>
                        ))}
                      </select>
                    </div>
                  </div>

                  <div className="field-label-row">
                    <h4 className="field-head" style={{ margin: 0 }}>
                      Meeting types
                    </h4>
                    <HelpPopover
                      title="Meeting types"
                      text="Named meeting kinds (such as standup or review) that map automatically to a specific report template when selected before recording. Add entries here only if your team uses different report layouts for different recurring meetings."
                    />
                  </div>
                  <ul className="rows" aria-label="Meeting types">
                    {rows.map((r, i) => (
                      <li key={i} className="row-grid">
                        <label>
                          Type
                          <input
                            aria-label={`Meeting type ${i + 1}`}
                            value={r.type}
                            onChange={(e) =>
                              setRows(
                                rows.map((x, j) => (j === i ? { ...x, type: e.target.value } : x)),
                              )
                            }
                          />
                        </label>
                        <label>
                          Template
                          <select
                            aria-label={`Template of meeting type ${i + 1}`}
                            value={r.template}
                            onChange={(e) =>
                              setRows(
                                rows.map((x, j) =>
                                  j === i ? { ...x, template: e.target.value } : x,
                                ),
                              )
                            }
                          >
                            {!templateNames.includes(r.template) && (
                              <option value={r.template}>{r.template || "Choose…"}</option>
                            )}
                            {templateNames.map((n) => (
                              <option key={n} value={n}>
                                {n}
                              </option>
                            ))}
                          </select>
                        </label>
                        <button
                          className="btn btn-small btn-ghost row-remove"
                          type="button"
                          onClick={() => setRows(rows.filter((_, j) => j !== i))}
                        >
                          Remove
                        </button>
                      </li>
                    ))}
                  </ul>
                  {dupTypes.length > 0 && (
                    <p className="error" role="alert">
                      Duplicate meeting types: {dupTypes.join(", ")}.
                    </p>
                  )}
                  <button
                    className="btn btn-small"
                    type="button"
                    onClick={() =>
                      setRows([...rows, { type: "", template: cycle.report.defaultTemplate }])
                    }
                  >
                    Add meeting type
                  </button>
                </div>
              </details>

              <h4 className="field-head">Templates</h4>
              <TemplateEditor
                cycleId={cycleId}
                templates={details.templates}
                onChanged={() =>
                  void backend
                    .getCycle(cycleId)
                    .then((d) =>
                      setDetails((cur) =>
                        cur
                          ? { ...cur, templates: d.templates, issues: d.issues, valid: d.valid }
                          : d,
                      ),
                    )
                }
              />
            </>
          )}

          {tab === "integrations" && !isInbox && (
            <div className="form targets">
              <fieldset>
                <legend>GitHub</legend>
                <div
                  className="integration-row"
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: "0.75rem",
                  }}
                >
                  <span className="section-hint" style={{ margin: 0 }}>
                    Linked repository: <strong>{linkedRepoLabel}</strong>
                  </span>
                  <button
                    type="button"
                    className="btn btn-small btn-ghost"
                    aria-label="GitHub details"
                    aria-expanded={openTargets.github}
                    onClick={() => setOpenTargets((cur) => ({ ...cur, github: !cur.github }))}
                  >
                    {openTargets.github ? "Hide" : "Details"}
                  </button>
                </div>
                {!openTargets.github && repoMessage}
                {openTargets.github && (
                  <div className="form" style={{ marginTop: "0.75rem" }}>
                    <div className="form" role="group" aria-label="Project repository">
                      <h4 className="field-head">Project repository</h4>
                      <p className="section-hint">
                        Linked repository: <strong>{linkedRepoLabel}</strong>. Local folder:{" "}
                        <code>{currentRepo?.path ?? "loading"}</code>
                      </p>
                      {repoIsLocal && (
                        <div
                          className="integration-row"
                          style={{
                            display: "flex",
                            flexWrap: "wrap",
                            alignItems: "center",
                            gap: "0.5rem",
                          }}
                        >
                          <button
                            type="button"
                            className="btn btn-small"
                            disabled={!integrationsLoaded || repoBusy}
                            onClick={(e) => {
                              setCreateInput((cur) => cur || suggestNewRepoName(cycle.id));
                              void openRepoPanel("create", "", "", e.currentTarget);
                            }}
                          >
                            Create a new private GitHub repository
                          </button>
                          <button
                            type="button"
                            className="btn btn-small"
                            disabled={!integrationsLoaded || repoBusy}
                            onClick={() => {
                              setRepoMsg(null);
                              setRepoPanel(null);
                              setRepoPreview(null);
                            }}
                          >
                            Use another existing repository
                          </button>
                          {repoLinked && (
                            <button
                              type="button"
                              className="btn btn-small btn-ghost"
                              disabled={repoBusy}
                              onClick={(e) =>
                                void openRepoPanel("disconnect", "", "", e.currentTarget)
                              }
                            >
                              Disconnect
                            </button>
                          )}
                        </div>
                      )}
                      {repoPanel === "create" && (
                        <div
                          className="field-block"
                          role="group"
                          aria-label="Create a GitHub repository"
                        >
                          <label>
                            New repository (name, or owner/name for an organization)
                            <input
                              aria-label="New repository name"
                              ref={(el) => {
                                repoConfirmRef.current = el;
                              }}
                              value={createInput}
                              autoComplete="off"
                              onChange={(e) => setCreateInput(e.target.value)}
                            />
                          </label>
                          <p>
                            This creates a new private GitHub repository{" "}
                            <strong>{createdRepoPreview}</strong> and links it to this project.
                            Nothing is created until you confirm.
                          </p>
                          {repoPreview?.clears && (
                            <p className="error" role="alert">
                              {repoSwitchWarning}
                            </p>
                          )}
                          <div className="actions">
                            <button
                              type="button"
                              className="btn btn-small"
                              disabled={repoBusy || createParsed === null}
                              onClick={() => void createGithubRepo()}
                            >
                              Create repository
                            </button>
                            <button
                              type="button"
                              className="btn btn-small btn-ghost"
                              disabled={repoBusy}
                              onClick={closeRepoPanel}
                            >
                              Cancel
                            </button>
                          </div>
                        </div>
                      )}
                      {repoPanel === "switch" && (
                        <div
                          className="field-block"
                          role="group"
                          aria-label="Switch the repository"
                        >
                          <p className="error" role="alert">
                            {repoSwitchWarning}
                          </p>
                          <div className="actions">
                            <button
                              type="button"
                              className="btn btn-small"
                              ref={(el) => {
                                repoConfirmRef.current = el;
                              }}
                              disabled={repoBusy}
                              onClick={() => void saveGithubLink(true)}
                            >
                              Switch repository
                            </button>
                            <button
                              type="button"
                              className="btn btn-small btn-ghost"
                              disabled={repoBusy}
                              onClick={closeRepoPanel}
                            >
                              Cancel
                            </button>
                          </div>
                        </div>
                      )}
                      {repoPanel === "disconnect" && (
                        <div
                          className="field-block"
                          role="group"
                          aria-label="Disconnect from GitHub"
                        >
                          <p className="error" role="alert">
                            Disconnect this project from {oldRepoLabel}? Publishing to GitHub stops.
                            Meetings and issues already published stay there; they are not deleted.
                            The issue list kept by the app is cleared and {forgetSentence}. If the
                            Git remote was not added by this link, it stays on the project folder.
                            The project must be idle (no recording, processing or publishing).
                          </p>
                          <div className="actions">
                            <button
                              type="button"
                              className="btn btn-small"
                              ref={(el) => {
                                repoConfirmRef.current = el;
                              }}
                              disabled={repoBusy}
                              onClick={() => void disconnectGithub()}
                            >
                              Confirm disconnect
                            </button>
                            <button
                              type="button"
                              className="btn btn-small btn-ghost"
                              disabled={repoBusy}
                              onClick={closeRepoPanel}
                            >
                              Cancel
                            </button>
                          </div>
                        </div>
                      )}
                      <div
                        className="form"
                        role="form"
                        aria-label={`GitHub repository of ${details.repoId}`}
                      >
                        <label>
                          GitHub repository of {details.repoId} (owner/name)
                          <input
                            value={githubRepoInput}
                            placeholder="owner/name"
                            autoComplete="off"
                            onChange={(e) => {
                              setGithubRepoInput(e.target.value);
                              setRepoMsg(null);
                              setRepoPanel(null);
                            }}
                          />
                          <small>
                            Leave empty when the Git remote is already on github.com; it is read
                            from the remote automatically.
                          </small>
                        </label>
                        <label>
                          GitHub API address (optional)
                          <input
                            aria-label="GitHub API address"
                            value={githubApiInput}
                            placeholder="https://api.github.com"
                            autoComplete="off"
                            onChange={(e) => {
                              setGithubApiInput(e.target.value);
                              setRepoMsg(null);
                              setRepoPanel(null);
                            }}
                          />
                          <small>Only for GitHub Enterprise servers. Empty uses github.com.</small>
                        </label>
                        {repoSwitchPending && (
                          <p className="section-hint">
                            Pick an empty repository: meetings published earlier stay in the old
                            repository and their issues are not moved.
                          </p>
                        )}
                        {repoMessage}
                        <div className="actions">
                          <button
                            type="button"
                            className="btn btn-small btn-ghost"
                            disabled={repoBusy || repoLinkDirty}
                            title={
                              repoLinkDirty ? "Save the repository link before testing." : undefined
                            }
                            onClick={() => void testGithubLink()}
                          >
                            Test access
                          </button>
                          <button
                            type="button"
                            className="btn btn-small"
                            disabled={repoBusy || !repoLinkDirty}
                            onClick={(e) => void saveGithubLink(false, e.currentTarget)}
                          >
                            Save link
                          </button>
                        </div>
                      </div>
                    </div>
                    <div className="field-block">
                      <div className="field-label-row">
                        <label htmlFor={reportFolderInputId}>Folder for meeting reports</label>
                        <HelpPopover
                          title="Report folder"
                          text="Relative folder inside the Git repository where Markdown reports are committed (use forward slashes)."
                          recommended="meetings"
                        />
                      </div>
                      <input
                        id={reportFolderInputId}
                        value={githubTarget.path}
                        onChange={(e) =>
                          setTargets({ github: { ...githubTarget, path: e.target.value } })
                        }
                      />
                      <FieldProblems issues={issues} path="targets.github.path" />
                    </div>
                    <label className="check">
                      <input
                        type="checkbox"
                        checked={githubTarget.issues !== false}
                        onChange={(e) =>
                          setTargets({
                            github: {
                              ...githubTarget,
                              issues: e.target.checked ? undefined : false,
                            },
                          })
                        }
                      />
                      Create GitHub issues for tasks and write back approved status changes
                    </label>
                    <div className="field-group">
                      <span className="field-label">When to publish</span>
                      <RuleChoice
                        name="GitHub"
                        target="github"
                        value={resolvePublishRule(githubTarget.publish, globalRules.github).mode}
                        inherit={inheritOf(githubTarget.publish, globalRules.github, () =>
                          setTargets({ github: { ...githubTarget, publish: undefined } }),
                        )}
                        disabled={!integrationsLoaded}
                        disabledReason={
                          !integrationsLoaded || currentRepo?.remote || currentRepo?.githubRepo
                            ? undefined
                            : UNCONFIGURED_TARGET_HINT.github
                        }
                        onChange={(publish) => setTargets({ github: { ...githubTarget, publish } })}
                      />
                    </div>
                  </div>
                )}
              </fieldset>

              <fieldset>
                <legend>Discord</legend>
                <div
                  className="integration-row"
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: "0.75rem",
                  }}
                >
                  <label className="check" style={{ margin: 0 }}>
                    <input
                      type="checkbox"
                      checked={discordEnabled}
                      onChange={(e) => {
                        if (e.target.checked) {
                          setTargets({
                            discord: { ...discordView, publish: undefined },
                          });
                        } else if (
                          discordRef?.bot &&
                          (!discordRef.bot.guild.trim() || !discordRef.bot.channel.trim())
                        ) {
                          setTargets({ discord: null });
                        } else if (discordRef) {
                          setTargets({
                            discord: { ...discordRef, publish: "off" },
                          });
                        }
                      }}
                    />
                    Post a summary to a Discord channel
                  </label>
                  <button
                    type="button"
                    className="btn btn-small btn-ghost"
                    aria-label="Discord details"
                    aria-expanded={openTargets.discord}
                    onClick={() => setOpenTargets((cur) => ({ ...cur, discord: !cur.discord }))}
                  >
                    {openTargets.discord ? "Hide" : "Details"}
                  </button>
                </div>
                {openTargets.discord && (
                  <div className="form" style={{ marginTop: "0.75rem" }}>
                    {!discordEnabled && (
                      <p className="section-hint">
                        Discord publishing is currently off. You can fill in and save your webhook
                        or bot settings below, then enable publishing above when ready.
                      </p>
                    )}
                    <div className="field-group">
                      <span className="field-label">Delivery mode</span>
                      <div
                        className="rule-switch"
                        role="radiogroup"
                        aria-label="Discord delivery mode"
                      >
                        {(["webhook", "bot"] as const).map((mode, i) => {
                          const on = (discordView.bot !== undefined) === (mode === "bot");
                          return (
                            <button
                              key={mode}
                              ref={(el) => {
                                modeRefs.current[i] = el;
                              }}
                              type="button"
                              role="radio"
                              aria-checked={on}
                              tabIndex={on ? 0 : -1}
                              className={on ? "btn btn-small" : "btn btn-small btn-ghost"}
                              onClick={() => !on && setDiscordMode(mode)}
                              onKeyDown={(e) => onModeKey(e, i)}
                            >
                              {mode === "bot" ? "Bot" : "Webhook"}
                            </button>
                          );
                        })}
                      </div>
                      <FieldProblems issues={issues} path="targets.discord" />
                    </div>

                    {discordView.bot ? (
                      <>
                        <label>
                          Bot token reference
                          <input
                            value={discordView.bot.token}
                            placeholder={`cred:discord-bot/${slug}`}
                            onChange={(e) => patchBot({ token: e.target.value })}
                          />
                          <small>
                            The name of a secret in the {SECRET_STORE}, written cred:name. Store the
                            bot token in Settings &gt; Connectors.
                          </small>
                        </label>
                        <FieldProblems issues={issues} path="targets.discord.bot.token" />
                        <div className="form-row">
                          <label>
                            Server (guild) id
                            <input
                              value={discordView.bot.guild}
                              inputMode="numeric"
                              placeholder="111111111111111111"
                              onChange={(e) => patchBot({ guild: e.target.value })}
                            />
                          </label>
                          <label>
                            Channel id
                            <input
                              value={discordView.bot.channel}
                              inputMode="numeric"
                              placeholder="222222222222222222"
                              onChange={(e) => patchBot({ channel: e.target.value })}
                            />
                          </label>
                        </div>
                        <FieldProblems issues={issues} path="targets.discord.bot.guild" />
                        <FieldProblems issues={issues} path="targets.discord.bot.channel" />
                        <label className="check">
                          <input
                            type="checkbox"
                            checked={discordView.bot.thread}
                            onChange={(e) => patchBot({ thread: e.target.checked })}
                          />
                          Open one thread per meeting under the summary
                        </label>
                        <label className="check">
                          <input
                            type="checkbox"
                            checked={discordView.bot.editOnCorrection}
                            onChange={(e) => patchBot({ editOnCorrection: e.target.checked })}
                          />
                          Edit the summary when a correction is published
                        </label>
                        <div className="actions">
                          <button
                            className="btn btn-small btn-ghost"
                            type="button"
                            disabled={botChecking}
                            onClick={checkDiscordBot}
                          >
                            {botChecking ? "Checking…" : "Check channel & permissions"}
                          </button>
                        </div>
                        {botCheckError && (
                          <p className="error" role="alert">
                            {botCheckError}
                          </p>
                        )}
                        {botCheck && (
                          <div
                            className={botCheck.ok ? "secret-result" : "error"}
                            role={botCheck.ok ? "status" : "alert"}
                          >
                            <p>{botCheck.message}</p>
                            {botCheck.missing.length > 0 && (
                              <p>Missing permissions: {botCheck.missing.join(", ")}.</p>
                            )}
                          </div>
                        )}
                        <DiscordInviteBox compact />
                      </>
                    ) : (
                      <>
                        <div className="field-block">
                          <div className="field-label-row">
                            <label htmlFor={webhookRefInputId}>Webhook credential reference</label>
                            <HelpPopover
                              title="Credential reference"
                              text={`Use cred:name to reference a Discord webhook stored safely in ${SECRET_STORE}. Never paste raw webhook URLs here.`}
                              recommended="cred:discord/project"
                            />
                          </div>
                          <input
                            id={webhookRefInputId}
                            value={discordView.webhook ?? ""}
                            placeholder={`cred:discord/${slug}`}
                            onChange={(e) =>
                              setTargets({
                                discord: { ...discordView, webhook: e.target.value },
                              })
                            }
                          />
                          <FieldProblems issues={issues} path="targets.discord.webhook" />
                        </div>

                        {validWebhookRef && (
                          <div
                            className="secret-form"
                            role="form"
                            aria-label={`Webhook for ${trimmedWebhookRef}`}
                          >
                            <p className="token-state">
                              {isWebhookSet
                                ? matchedSecret?.masked
                                  ? `Webhook stored: ${matchedSecret.masked}`
                                  : "Webhook stored"
                                : "No webhook stored"}
                            </p>
                            <label htmlFor={webhookSecretInputId}>
                              Discord webhook URL
                              <input
                                id={webhookSecretInputId}
                                aria-label={`Webhook for ${trimmedWebhookRef}`}
                                type="password"
                                autoComplete="off"
                                spellCheck={false}
                                value={webhookInput}
                                placeholder={
                                  isWebhookSet
                                    ? "Enter a new value to replace it"
                                    : "https://discord.com/api/webhooks/…"
                                }
                                onChange={(e) => {
                                  setWebhookInput(e.target.value);
                                  setWebhookMsg(null);
                                }}
                              />
                              <small>
                                Stored in {SECRET_STORE} under {trimmedWebhookRef}; the URL is never
                                written to Git or shown again.
                              </small>
                            </label>
                            {webhookMsg && (
                              <p
                                className={webhookMsg.kind === "error" ? "error" : "secret-result"}
                                role={webhookMsg.kind === "error" ? "alert" : "status"}
                              >
                                {webhookMsg.text}
                              </p>
                            )}
                            <div className="actions">
                              <button
                                type="button"
                                className="btn btn-small btn-ghost"
                                disabled={!isWebhookSet || webhookBusy}
                                onClick={() => void testDiscordSecret()}
                              >
                                Test webhook
                              </button>
                              <button
                                type="button"
                                className="btn btn-small btn-ghost"
                                disabled={!isWebhookSet || webhookBusy}
                                onClick={() => void clearDiscordWebhook()}
                              >
                                Clear
                              </button>
                              <button
                                type="button"
                                className="btn btn-small"
                                disabled={webhookInput.trim() === "" || webhookBusy}
                                onClick={() => void storeDiscordWebhook()}
                              >
                                Store
                              </button>
                            </div>
                          </div>
                        )}
                      </>
                    )}

                    <label>
                      Message template
                      <select
                        aria-label="Discord template"
                        value={discordView.template ?? ""}
                        onChange={(e) =>
                          setTargets({
                            discord: { ...discordView, template: e.target.value || undefined },
                          })
                        }
                      >
                        <option value="">Same as report</option>
                        {templateNames.map((n) => (
                          <option key={n} value={n}>
                            {n}
                          </option>
                        ))}
                      </select>
                    </label>
                    <div className="field-group">
                      <span className="field-label">When to publish</span>
                      <RuleChoice
                        name="Discord"
                        target="discord"
                        value={resolvePublishRule(discordView.publish, globalRules.discord).mode}
                        inherit={inheritOf(discordView.publish, globalRules.discord, () =>
                          setTargets({ discord: { ...discordView, publish: undefined } }),
                        )}
                        disabled={!integrationsLoaded}
                        disabledReason={
                          !integrationsLoaded || isDiscordConfigured(discordView, isWebhookSet)
                            ? undefined
                            : UNCONFIGURED_TARGET_HINT.discord
                        }
                        onChange={(publish) => setTargets({ discord: { ...discordView, publish } })}
                      />
                    </div>
                  </div>
                )}
              </fieldset>

              <fieldset>
                <legend>Notion</legend>
                <div
                  className="integration-row"
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: "0.75rem",
                  }}
                >
                  <label className="check" style={{ margin: 0 }}>
                    <input
                      type="checkbox"
                      checked={notionEnabled}
                      onChange={(e) => {
                        if (e.target.checked) {
                          setTargets({
                            notion: { ...notionView, publish: undefined },
                          });
                        } else if (
                          !notion ||
                          (notion.database.trim() === "" && (notion.dataSource ?? "").trim() === "")
                        ) {
                          setTargets({ notion: null });
                        } else {
                          setTargets({
                            notion: { ...notion, publish: "off" },
                          });
                        }
                      }}
                    />
                    Export tasks to a Notion database
                  </label>
                  <button
                    type="button"
                    className="btn btn-small btn-ghost"
                    aria-label="Notion details"
                    aria-expanded={openTargets.notion}
                    onClick={() => setOpenTargets((cur) => ({ ...cur, notion: !cur.notion }))}
                  >
                    {openTargets.notion ? "Hide" : "Details"}
                  </button>
                </div>
                {openTargets.notion && (
                  <div className="form" style={{ marginTop: "0.75rem" }}>
                    {!notionEnabled && (
                      <p className="section-hint">
                        Notion task export is currently off. You can fill in and save your
                        integration token, database ID, and property mapping below, then enable
                        publishing above when ready.
                      </p>
                    )}
                    <NotionTargetFields
                      cycleId={cycleId}
                      notion={notionView}
                      globalRule={globalRules.notion}
                      rulesLoading={!integrationsLoaded}
                      connectionDirty={notionConnectionDirty}
                      issues={issues}
                      onChange={(next) => setTargets({ notion: next })}
                    />
                  </div>
                )}
              </fieldset>
            </div>
          )}

          <div className="actions">
            <button className="btn btn-ghost" type="button" onClick={onClose}>
              Close
            </button>
            <button
              className="btn btn-record"
              type="button"
              disabled={!cycleDirty || savingCycle}
              onClick={() => void saveCycleSettings()}
            >
              {savingCycle ? "Saving…" : "Save project settings"}
            </button>
          </div>
        </div>
      )}
    </Modal>
  );
}
