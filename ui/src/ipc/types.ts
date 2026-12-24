// Types shared with the Rust side. Keep in sync with crates/app/src/ipc.rs.

export type MeetingState = "recording" | "stopped" | "recoverable" | "recovered";

export interface MeetingSummary {
  id: string;
  title: string;
  startedUnixMs: number;
  durationMs: number | null;
  state: MeetingState;
  trackCount: number;
  screenshotCount: number;
  /** State of the processing job of this meeting, null when it was never queued. */
  job?: JobState | null;
  /** Short 3-8 word summary headline derived from the meeting draft. */
  shortTitle?: string | null;
  /** Published report URL when the meeting has been published. */
  reportUrl?: string | null;
  /** The draft is read-only (published, or operations are queued in the outbox). */
  publishLocked?: boolean;
  /** True when the project publishes in Automatic mode and some speakers are not confirmed. */
  speakersConfirmationNeeded?: boolean;
  /** Proposed status changes of the draft that were neither approved nor rejected. */
  undecidedStatusChanges?: number;
  /** Project/cycle ID associated with this meeting, or null when standalone. */
  cycleId?: string | null;
  /** Post-recording warning when an application track yielded almost no speech. */
  audioWarning?: string | null;
  /** True when an already-processed meeting received a continuation recording and needs reprocessing. */
  needsReprocess?: boolean;
  /** True when this meeting is the newest meeting in its project (eligible for continuation). */
  isLatestInProject?: boolean;
  /** True when `work/draft.json` exists for this meeting. */
  hasDraft?: boolean;
  /** True when "Don't create tasks" is enabled for this recording. */
  skipTasks?: boolean;
}

export interface TrackInfo {
  name: string;
  source: string;
  offsetMs: number;
  ended: boolean;
}

export interface ScreenshotInfo {
  file: string;
  offsetMs: number;
}

export interface MeetingDetails {
  summary: MeetingSummary;
  tracks: TrackInfo[];
  screenshots: ScreenshotInfo[];
}

export type MeetingDetail = MeetingDetails;

export type SourceKind = "microphone" | "application" | "browser_tab" | "browser" | "system";

/**
 * A source that can be recorded: a microphone, an application with an audio session, a browser
 * tab the extension has captured, the whole browser, or system audio loopback.
 */
export interface SourceInfo {
  id: string;
  kind: SourceKind;
  label: string;
  /** True while the application is producing sound. */
  active: boolean;
  /** True for recognized meeting applications and browsers. */
  meetingApp?: boolean;
  /** Why the source is on offer, for the whole browser (the fallback for single tabs). */
  hint?: string;
  /** The browser tab group of a tab, for example `Group 1`. */
  group?: string;
  /** Optional process or source name alias. */
  name?: string;
}

export type SourceStatus = "starting" | "recording" | "ended" | "error";

export interface ActiveSource {
  id: string;
  label: string;
  kind: SourceKind;
  status: SourceStatus;
  /** Start offset on the session clock. */
  offsetMs: number;
  /** Peak level of the last interval, 0 to 1. */
  level: number;
  /** True when an application source has been silent for too long while another source has signal. */
  silentWarning?: boolean;
  /** Human-readable reason when the status is `ended` or `error`. */
  detail?: string;
}

export type RecordingStatus = "idle" | "recording";

export interface RecordingState {
  status: RecordingStatus;
  meetingId: string | null;
  elapsedMs: number;
  sources: ActiveSource[];
  screenshotCount: number;
  continuing?: boolean;
  cycleId?: string | null;
  projectName?: string | null;
}

/** Live 12-bar audio energy levels emitted while recording (dB-normalized 0..1). */
export interface RecordingLevels {
  peak: number;
  rms: number;
  bars: number[];
  /** Latched peak-hold marker level (0..1). */
  peakHold?: number;
}

/** Why a configured global hotkey is not active (taken by another application, or invalid). */
export interface HotkeyStatus {
  recordError: string | null;
  screenshotError: string | null;
}

export type MouseButtonsMode = "normal" | "swapped" | "off";

export interface Settings {
  recordingsDir: string;
  recordHotkey: string;
  screenshotHotkey: string;
  mouseButtons?: MouseButtonsMode;
  localSaveEnabled?: boolean;
  localSaveDir?: string;
  lastSourceKeys?: string[];
  /**
   * Registered cycle repositories. Read-only for the settings screen: they change only through
   * `addCycleRepo` and the cycle commands, and a `saveSettings` keeps the stored list.
   */
  cycleRepos?: CycleRepoSetting[];
  /** The report choice of the last recording that started; filled by the application. */
  lastReport?: LastReport | null;
  /** The bridge to the Chrome extension (always present from the backend). */
  bridge?: BridgeSettings;
  /** Meeting detection. Read-only for the settings screen: it changes through `saveDetectionSettings`. */
  detection?: DetectionSettings;
  /** The global "When to publish" rules. Read-only here: they change through `setGlobalPublishRule`. */
  publishRules?: GlobalPublishRules;
  /** Cosine similarity threshold (0.50..=1.00) for auto-approving speaker recognition matches. */
  speakerRecognitionThreshold?: number;
  /** Maximum voice samples kept per person (3..=5, default 5). */
  voiceSamplesPerPerson?: number;
  /** Custom display order of projects (cycle ids) in the Projects tab. */
  projectOrder?: string[];
}

export type GeneralSettings = Settings;

/** How readily a call raises the "record this call?" prompt. */
export type Sensitivity = "low" | "balanced" | "high";

export interface DetectionSettings {
  /** Watch for calls at all. */
  enabled: boolean;
  sensitivity: Sensitivity;
  /** Conferencing applications (executable names without .exe, lowercase). Browsers are never detected this way. */
  knownApps: string[];
  /** Applications the user chose "Never" for. */
  optedOut: string[];
  /** Use the Google Meet reports of the browser extension. */
  meet: boolean;
}

/** A call the detector found, asking whether to record it. */
export interface DetectionPrompt {
  /** Identifies the call (the application, or `meet:<tab>`). */
  key: string;
  app: string;
  /** Name to show. */
  display: string;
  source: "audio" | "meet";
}

export type DetectionAnswer = "record" | "not_now" | "never";

export interface AnswerOutcome {
  /** A recording runs now because of the answer. */
  started: boolean;
  /** The last report choice could not be used; the recorder window was opened for the choice. */
  needsReport: boolean;
}

/** A paired Chrome extension as stored in the settings (the secret is never sent to the UI). */
export interface PairedClientSetting {
  id: string;
  name: string;
  extVersion: string;
  /** Always empty in the UI. */
  secretSha256: string;
  pairedUnixMs: number;
}

export interface BridgeSettings {
  /** Listen for the extension on 127.0.0.1. */
  enabled: boolean;
  /** Port tried first (1024 to 65535). */
  port: number;
  /** Ports tried in order when `port` is taken. */
  portFallbacks: number[];
  /** Extension ids accepted as Origin; empty accepts any extension (pairing still decides). */
  allowedExtensionIds: string[];
  /** Read-only for the settings screen: changed by pairing and `unpairClient`. */
  clients: PairedClientSetting[];
  /** Record a tab the extension starts while a recording runs, without asking. */
  autoAddTabs: boolean;
}

/** A pairing code on offer, shown as `7K3M-9QXD`. */
export interface PairingView {
  code: string;
  expiresUnixMs: number;
}

export interface BridgeClientView {
  id: string;
  name: string;
  extVersion: string;
  pairedUnixMs: number;
  connected: boolean;
}

export interface BridgeStreamView {
  streamId: string;
  title: string;
  host: string;
  track: string | null;
  /** The connection was lost; the stream waits for the extension to come back. */
  waiting: boolean;
}

export interface BridgeGroupTabView {
  tabId: number;
  /** `captured`, `waiting` or `failed`. */
  status: string;
}

/** A tab group the user is capturing, with the status of each tab. */
export interface BridgeGroupView {
  groupId: number;
  tabs: BridgeGroupTabView[];
}

/** State of the bridge to the Chrome extension; payload of `bridge-changed`. */
export interface BridgeStatus {
  enabled: boolean;
  listening: boolean;
  port: number | null;
  /** Why the bridge is not listening although it is enabled. */
  error: string | null;
  pairing: PairingView | null;
  clients: BridgeClientView[];
  streams: BridgeStreamView[];
  groups: BridgeGroupView[];
}

export type IpcErrorCode =
  /** Knowledge base: the operation is not part of this build yet. */
  | "not_implemented"
  /** Knowledge base failures; also the `error` of a `knowledge-ask` event. */
  | KnowledgeErrorCode
  /** The Inbox project refuses the change (deleting it, publishing integrations). */
  | "inbox"
  | "already_recording"
  | "not_recording"
  | "source_not_found"
  | "source_already_added"
  | "hotkey_in_use"
  | "not_ready"
  | "already_queued"
  | "job_running"
  | "processing_active"
  | "no_recording"
  | "not_latest"
  | "already_published"
  | "needs_recovery"
  | "invalid"
  | "cancelled"
  | "not_found"
  | "duplicate"
  | "io"
  | "internal"
  | "busy"
  | "invalid_state"
  | "secrets"
  /** GitHub sign-in (device flow): no client id in this build. */
  | "not_configured"
  /** GitHub refused or could not be reached during the sign-in. */
  | "github"
  /** The desktop capture of the screenshot overlay is black or fully transparent. */
  | "blank_capture"
  // Stage 4: cycles, report modes, language-model backends and drafts.
  /** A recording needs a valid cycle and report mode (also for a bad template or type). */
  | "report_mode_required"
  | "speakers_unconfirmed"
  | "cycle_invalid"
  | "git_unavailable"
  | "git_failed"
  /** Cloud processing without the user's confirmation for this meeting and endpoint. */
  | "cloud_not_confirmed"
  | "cloud_key_missing"
  | "llm_not_configured"
  /** The draft does not exist before the reduce stage has run. */
  | "no_draft"
  | "no_new_draft"
  | "draft_invalid"
  // Stage 5: publishing.
  /** The draft is read-only: operations for the meeting are in the outbox. */
  | "published"
  /** An outbox operation of the meeting is currently running (sending). */
  | "publishing_now"
  /** An update group is already running for this meeting. */
  | "update_in_progress"
  /** The initial publication of this meeting is still running or queued. */
  | "publication_in_progress"
  /** The repository is public (or its visibility is unknown) and the user has not confirmed it. */
  | "public_repo_unconfirmed"
  | "nothing_to_publish"
  /** A newer draft waits for a decision. */
  | "new_draft_pending"
  /** The value is not a Discord webhook; the message never repeats it. */
  | "invalid_webhook"
  /** The value does not have the shape of a Discord bot token; the message never repeats it. */
  | "invalid_bot_token"
  /** The value does not have the shape of a Notion integration token; never repeated. */
  | "invalid_notion_token"
  | "discord_bot_token_missing"
  | "notion_token_missing"
  /** The cycle has no such target (a Discord target needs a webhook or a bot, Notion a token). */
  | "no_target"
  /** A correction needs a published (locked) meeting. */
  | "not_published"
  | "publishes"
  /** A correction needs the meeting in the repository, and it is not there. */
  | "not_in_repository"
  /** The correction was queued for publishing: it is part of the record and stays. */
  | "correction_queued"
  // Stage 6: the browser extension bridge.
  /** Pairing needs the bridge to be enabled and listening. */
  | "bridge_off"
  // Stage 8: a piece of the setup is missing (the codes of `SetupErrorCode`).
  | SetupErrorCode
  | "setup_incomplete";

export interface IpcError {
  code: IpcErrorCode;
  message: string;
}

export interface StartRecordingRequest {
  title?: string;
  sourceIds: string[];
  /**
   * The cycle and report mode. The backend refuses to start without it (`report_mode_required`)
   * unless `useLastReport` is set and a last report exists.
   */
  report?: ReportChoice;
  /** For the widget: when `report` is absent use the last one (still checked by the backend). */
  useLastReport?: boolean;
  /** When true, tasks are not created or processed for this recording. */
  skipTasks?: boolean;
}

export interface ContinueRecordingRequest {
  meetingId: string;
  sourceIds: string[];
  /** Must be true to safely abort an actively processing job for this meeting. */
  abortProcessing?: boolean;
}

/** A selection as fractions (0 to 1) of the frozen screenshot shown in the overlay. */
export interface Region {
  x: number;
  y: number;
  w: number;
  h: number;
}

// ---------- Stage 2: processing pipeline ----------

export type StageName =
  | "asr"
  | "diarize"
  | "merge"
  | "speaker_id"
  | "clips"
  | "vision"
  | "extract"
  | "reduce"
  | "audio_cleanup";
export type StageStatus = "pending" | "running" | "done" | "failed";
export type JobState = "queued" | "waiting" | "running" | "paused" | "failed" | "done";

export interface StageView {
  stage: StageName;
  status: StageStatus;
  attempts: number;
  error: string | null;
  /** Why a stage that is `done` did nothing, e.g. "the meeting has no cycle". */
  note?: string | null;
  /** Live progress of the running stage, 0 to 1. */
  fraction: number | null;
  message: string | null;
}

export interface JobView {
  meetingId: string;
  title: string;
  /** Display name of the meeting's project, when the meeting belongs to one. */
  projectName?: string | null;
  state: JobState;
  /** Overall progress, 0 to 1. */
  progress: number;
  /** Human-readable reason while the state is `waiting`. */
  waitingReason: string | null;
  /** 1-based position in the serial queue for active unscheduled jobs (1 = head). */
  queuePosition?: number | null;
  /** In execution order. */
  stages: StageView[];
  /** Optional future timestamp (Unix ms) when this job is scheduled to run. */
  scheduledUnixMs?: number | null;
  /** Estimated remaining seconds for the active job. */
  etaSeconds?: number | null;
  /** Completion timestamp (Unix ms) when the job is `done`. */
  finishedUnixMs?: number | null;
}

export interface QueueGpuOverride {
  gpuMaxUtilPercent: number;
  gpuIdleSeconds: number;
}

export interface QueueState {
  jobs: JobView[];
  gpuOverride?: QueueGpuOverride | null;
}

export type QueueView = QueueState;

export type LanguageChoice = "auto" | "pl" | "en";

export interface ProcessOptions {
  language?: LanguageChoice;
  maxSpeakers?: number | null;
  /**
   * The language-model backend for this meeting; absent uses `ProcessingSettings.llm.defaultKind`.
   * `cloud` fails with `cloud_not_confirmed` until `confirmCloud` was called for the meeting.
   */
  llm?: { kind: LlmKind };
  /** No draft for this meeting, whatever the settings and the project say. */
  noDraft?: boolean;
}

export type SpeakerKind = "user" | "voice" | "source" | "unknown";

export interface TranscriptSpeaker {
  id: string;
  label: string;
  kind: SpeakerKind;
  track?: string;
}

export interface TranscriptSegment {
  id: number;
  track: string;
  speaker: string;
  startMs: number;
  endMs: number;
  text: string;
  /** Set when the user corrected the text: the text as recognized. */
  originalText: string | null;
  excluded: boolean;
}

export interface ScreenshotDescription {
  file: string;
  offsetMs: number;
  description: string;
}

export interface TranscriptData {
  meetingId: string;
  language: string;
  speakers: TranscriptSpeaker[];
  segments: TranscriptSegment[];
  screenshots: ScreenshotDescription[];
  /** Session-clock offsets (ms) where continuation recordings started. */
  continuations?: number[];
}

/** `text: null` restores the recognized text. */
export interface SegmentEdit {
  text: string | null;
  excluded: boolean;
}

export type ProcessAfterRecording = "ask" | "now" | "later";

export interface AutoProcessFailedEvent {
  meetingId: string;
  code: string;
  message: string;
}
/**
 * What happens to the source audio after a meeting was processed. `keepDays` is only read from
 * settings that an older version saved; the backend treats it as `keep` and it is never written.
 */
export type RetentionMode = "keep" | "delete" | "keepDays";

export interface ProcessingSettings {
  processAfterRecording: ProcessAfterRecording;
  audioRetention: { mode: RetentionMode };
  gpuIdleSeconds: number;
  gpuMaxUtilPercent: number;
  uvPath: string;
  workerDir: string;
  llamaServerPath: string;
  modelsDir: string;
  /** Whether a Hugging Face token is stored. The token itself is never returned. */
  hfTokenSet: boolean;
  /** Cosine score from which a voice is named automatically (0..1). */
  voiceAccept: number;
  /** Cosine score from which a name is only suggested (0..1, not above `voiceAccept`). */
  voiceSuggest: number;
  /** Minimum gap between the best and the second best match (0 or more). */
  voiceMargin: number;
  /** Days after which unconfirmed sample clips are deleted (1 or more). */
  clipMaxDays: number;
  /** Language-model backend settings (always present from the backend). */
  llm?: LlmSettings;
  /** Describe screenshots with the vision model. Off: that stage is skipped. */
  describeScreenshots: boolean;
  /** The user chose to go without reports, so no language model is needed. */
  skipReports: boolean;
  /** The first-run setup was completed. A settings save never changes it: use `setFirstRunDone`. */
  firstRunDone: boolean;
  /** Path to a local vision GGUF model for screenshot descriptions. */
  visionModelPath?: string;
  /** Skip vision model analysis and keep captured screenshots on disk only. */
  skipScreenshotAnalysis?: boolean;
}

export type ModelKey = "whisper-turbo" | "diarization" | "vision" | "gemma-mtp";

export type ModelCacheStatus = "ready" | "older" | "missing";

export interface ModelStatus {
  key: ModelKey;
  label: string;
  cached: boolean;
  status?: ModelCacheStatus;
  gated: boolean;
  sizeMb: number | null;
  /** A background download of this model is running (the optional speed-up model only). */
  downloading?: boolean;
}

export interface ModelsProgress {
  key: string;
  fraction: number;
  message: string;
}

// ---------- Setup readiness (first run) ----------

export type SetupItemState = "ok" | "missing" | "invalid" | "skipped" | "working";

/**
 * Codes of the items, and of the `IpcError` that `processMeeting` rejects with while a piece of
 * the setup is missing (the message then holds the problem and the fix).
 */
export type SetupErrorCode =
  | "setup_worker_env"
  /** On an `ok` environment item: it works, but should be updated. */
  | "setup_env_outdated"
  | "setup_model_missing"
  | "setup_hf_token"
  | "setup_llama_server"
  | "setup_llm_model"
  | "setup_vision";

/**
 * Keys: `workerEnv`, `model:whisper-turbo`, `model:diarization`, `hfToken`, `llamaServer`,
 * `llmModel`, `vision`.
 */
export interface SetupItem {
  key: string;
  state: SetupItemState;
  /** A stable code of a problem; `ok` and `skipped` items have none. */
  code?: SetupErrorCode;
  message: string;
  fixHint?: string;
}

export interface SetupStatus {
  /** Every item is `ok` or `skipped`. */
  ready: boolean;
  firstRunDone: boolean;
  items: SetupItem[];
  /** `llama-server` programs found on this machine, the configured one first. */
  llamaCandidates: string[];
  /** One-time notice when a legacy Roaming `worker-venv` folder still exists on disk. */
  legacyVenvNotice?: string;
}

export interface GgufFile {
  path: string;
  /** Bytes. */
  size: number;
  /** `vision` and `mmproj` belong to screenshot analysis, not the text-only language model picker. */
  kind: "llm" | "vision" | "mmproj";
}

/** Event `model-scan-progress` emitted while scanning local drives or a chosen folder for models. */
export interface ModelScanProgress {
  currentDir: string;
  foundCount: number;
  scannedCount: number;
  /** Set when the scan stopped early due to a time, entry, or result limit. */
  limitReached?: string | null;
}

export type SetupPathKind = "uv" | "llamaServer" | "llmModel" | "workerDir" | "modelsDir";

export interface SetupPathCheck {
  ok: boolean;
  /** `path_empty`, `path_not_absolute`, `path_network`, `path_not_found`, `path_not_file`, `path_not_dir` or `path_wrong_kind`. */
  code: string | null;
  message: string | null;
}

export type SetupTask = "uv-sync" | "llama-server" | "language-model" | "speech-models";

export type SetupPhase = "started" | "progress" | "verifying" | "done" | "failed" | "cancelled";

/** Stage of the environment set-up reported by the `uv-sync` task. */
export type SetupStage =
  "python" | "planning" | "downloading" | "installing" | "verifying" | "retrying";

/**
 * Event `setup-progress` emitted while a first-run setup task runs. The structured fields are set
 * by the `uv-sync` task; other tasks and older events leave them out or `null`.
 */
export interface SetupProgress {
  task: SetupTask;
  phase: SetupPhase;
  downloadedBytes: number | null;
  totalBytes: number | null;
  elapsedSecs: number;
  message: string;
  stage?: SetupStage | null;
  /** Real completion 0..100, `null` while it is not known. */
  percent?: number | null;
  itemsDone?: number | null;
  itemsTotal?: number | null;
  /** Item currently in focus, for example a large package. */
  detail?: string | null;
}

// ---------- Stage 3: speakers and voice profiles ----------

/** How the matcher treated a voice: no match, named automatically, or only a suggestion. */
export type VoiceDecision = "unknown" | "auto" | "suggested";

export interface ClipView {
  idx: number;
  startMs: number;
  endMs: number;
  /** What was said in the clip, from the transcript. */
  text: string;
}

export interface VoiceView {
  voiceId: string;
  track: string;
  /** The label of the diarization, e.g. `SPEAKER_00`. */
  label: string;
  speechMs: number;
  decision: VoiceDecision;
  /** Cosine similarity of the match, 0 to 1. */
  score?: number | null;
  /** The person the matcher found, even after the user named the voice after somebody else. */
  matchedParticipantId?: string | null;
  suggestedParticipantId?: string | null;
  suggestedParticipantName?: string | null;
  suggestedFromProjects?: string[];
  assignedParticipantId?: string | null;
  assignedParticipantName?: string | null;
  /** True once the user decided (or accepted the automatic match). */
  confirmed: boolean;
  /** The voice this one was declared to be the same person as. */
  mergedInto?: string | null;
  clips: ClipView[];
}

export interface ParticipantView {
  /** The key voices are assigned to; for a cycle participant it includes the cycle. */
  id: string;
  name: string;
  /** The cycle of the participant; absent for the legacy local list. */
  cycleId?: string;
  /** The id in `cycle.yaml`: what an item's `assignee` refers to. */
  cycleParticipantId?: string;
  /** Number of confirmed voice samples the profile was learned from. */
  sampleCount: number;
  speechMs: number;
}

export interface VoicesData {
  meetingId: string;
  cycleId?: string | null;
  voices: VoiceView[];
  participants: ParticipantView[];
  allConfirmed: boolean;
}

// ---------- Stage 4: cycles, report modes, language-model backends, drafts ----------

export type ReportMode = "fixed" | "template" | "auto" | "by-type";

/** How much detail the reports of a project have. */
export type DetailLevel = "short" | "standard" | "detailed";
export type LanguageSetting = "auto" | "pl" | "en";
export type PublishMode = "auto" | "on-approval" | "off";

/** The global "When to publish" rules: what each target does in a project without its own rule. */
export type GlobalPublishRules = Record<"github" | "discord" | "notion", PublishMode>;

/** Where the rule in force comes from: the project's own `publish`, or the global setting. */
export type RuleSource = "project" | "global";

/** The rule in force for one target of a saved project (resolved by the backend). */
export interface EffectivePublishRule {
  target: "github" | "discord" | "notion";
  /** The project's own rule; null when it uses the global setting. */
  project: PublishMode | null;
  /** The global rule for this target. */
  global: PublishMode;
  /** The rule in force. */
  mode: PublishMode;
  source: RuleSource;
}
export type RepoKind = "local" | "clone";
export type LlmKind = "managed" | "external" | "cloud";

/** A registered cycle repository as stored in the settings. */
export interface CycleRepoSetting {
  id: string;
  path: string;
  remote: string | null;
  kind: RepoKind;
  /** `owner/name` of the GitHub repository when it cannot be taken from the remote. */
  githubRepo?: string | null;
  /** API address of a GitHub Enterprise server; absent means github.com. */
  githubApi?: string | null;
}

export interface LastReport {
  cycleId: string;
  mode: ReportMode;
  template?: string | null;
  meetingType?: string | null;
}

/** A registered repository with what is known about its state. */
export interface CycleRepoView extends CycleRepoSetting {
  /** The folder exists. */
  available: boolean;
  /** `YYYY-MM-DD` of the last successful pull or clone; null for a local repository. */
  stateAsOf: string | null;
  /** The last attempt to update the clone failed, so what is shown may be stale. */
  offline: boolean;
  lastError: string | null;
  /** A side effect of the last change that did not work out (the change itself is saved). */
  warning?: string | null;
}

export type PullOutcome = "updated" | "upToDate" | "noRemote" | "failed";

export interface PullResult {
  repo: CycleRepoView;
  outcome: PullOutcome;
  error: string | null;
  /**
   * Problems after an update (a cycle that no longer parses, a participant that could not be
   * linked to its voice profile). The update itself stays. With uncommitted cycle edits nothing
   * is pulled and the call fails with the error code `repo_dirty` instead.
   */
  warnings: string[];
}

/** `clone` needs `url`, `local` needs `path` (an existing folder). */
export interface AddRepoRequest {
  kind: RepoKind;
  url?: string;
  path?: string;
}

/** A problem found in a file, with the path of the offending value (e.g. `participants[2].id`). */
export interface CycleIssue {
  path: string;
  message: string;
}

export interface CycleListItem {
  id: string;
  name: string;
  participantsCount: number;
  /** Null when `cycle.yaml` could not be read at all. */
  defaultMode: ReportMode | null;
  /** Usable for a recording: no issues. */
  valid: boolean;
  issues: CycleIssue[];
  repoId: string;
  stateAsOf: string | null;
  offline: boolean;
}

/** The Discord user or role a participant is mentioned as: exactly one of the two. */
export interface DiscordRef {
  userId?: string;
  roleId?: string;
}

export interface CycleParticipant {
  id: string;
  name: string;
  github?: string;
  discord?: DiscordRef;
}

/** `targets.discord.bot`: a bot that posts and opens a thread per meeting. */
export interface DiscordBotTarget {
  /** A `cred:` reference to the bot token, never the token. */
  token: string;
  /** The server id (digits, kept as text). */
  guild: string;
  /** The text or announcement channel id (digits, kept as text). */
  channel: string;
  /** One thread per meeting under the summary. Default true. */
  thread: boolean;
  /** Edit the summary when a correction is published. Default true. */
  editOnCorrection: boolean;
}

/** The names of the Notion properties the task fields go to. */
export interface NotionProperties {
  /** Type `title`. Default "Name". */
  title: string;
  /** Type `rich_text`, holds the idempotency key. Default "BBB key". */
  key: string;
  assignee?: string;
  due?: string;
  status?: string;
  /** The status a new page gets; required when `status` is set. */
  statusValue?: string;
  meeting?: string;
  cycle?: string;
}

export interface CycleTargets {
  /** `issues` (default true): create issues for tasks and write back status changes. */
  github?: { path: string; publish?: PublishMode; issues?: boolean } | null;
  /** Exactly one of `webhook` and `bot`. `webhook` is a `cred:` reference, never a URL. */
  discord?: {
    webhook?: string;
    bot?: DiscordBotTarget;
    /** Absent: the project uses the global rule of the preferences. */
    publish?: PublishMode;
    template?: string;
  } | null;
  notion?: {
    /** A `cred:` reference to the integration token, never the token. */
    token: string;
    /** The database id (32 hex digits, dashes allowed). Not a secret. */
    database: string;
    /** Needed when the database has more than one data source. */
    dataSource?: string;
    /** Absent: the project uses the global rule of the preferences. */
    publish?: PublishMode;
    properties: NotionProperties;
  } | null;
}

/** `cycle.yaml` as the editor sees it. */
export interface StyleSectionDto {
  id: string;
  title: string;
  description?: string | null;
  manual?: boolean;
  renderEmpty?: boolean;
}

export interface ProjectStyleDto {
  /** Optional like in the file schema; an older or hand-edited file may leave it out or null. */
  sections?: StyleSectionDto[] | null;
  itemStyle?: string | null;
  learnedFrom?: string[] | null;
}

export interface CycleDto {
  id: string;
  name: string;
  languages: { asr: LanguageSetting; output: LanguageSetting };
  participants: CycleParticipant[];
  glossary: { term: string; hint?: string }[];
  report: {
    defaultMode: ReportMode;
    defaultTemplate: string;
    instruction: string;
    /** Meeting type to template name. */
    byType: Record<string, string>;
    /** Whether Auto mode applies the learned project style (default true). */
    followStyle?: boolean;
    /** Learned report structure of the project, or null/undefined when empty or reset. */
    style?: ProjectStyleDto | null;
    /** Set by "Reset style" so that saving clears the stored style (it is otherwise kept). */
    resetStyle?: boolean;
    /** Report detail level (default "standard" when absent). */
    detailLevel?: DetailLevel;
  };
  targets: CycleTargets;
}

export interface TemplateSection {
  id: string;
  title: string;
  description: string;
}

export interface TemplateSummary {
  name: string;
  sections: TemplateSection[];
}

export interface TemplateDto {
  name: string;
  sections: TemplateSection[];
  body: string;
}

export interface TemplateCheck {
  valid: boolean;
  /** True when the file was written (only `saveTemplate`). */
  saved: boolean;
  issues: CycleIssue[];
  /** The placeholders a body may use. */
  placeholders: string[];
}

export interface Topic {
  id: string;
  text: string;
  status: "open" | "closed";
  openedIn: string;
  closedIn?: string;
}

export interface CycleDetails {
  cycle: CycleDto;
  repoId: string;
  valid: boolean;
  issues: CycleIssue[];
  templates: TemplateSummary[];
  topics: Topic[];
  /** The meeting types of `cycle.report.byType`. */
  meetingTypes: string[];
  stateAsOf: string | null;
  offline: boolean;
}

export interface SaveCycleResult {
  /** False when the cycle is invalid: nothing was written and `issues` says why. */
  saved: boolean;
  issues: CycleIssue[];
  /** Problems after a successful write (voice profiles that could not be linked). */
  warnings: string[];
  details: CycleDetails | null;
}

/** What a recording starts with. Every field but `cycleId` and `mode` is optional. */
export interface ReportChoice {
  cycleId: string;
  mode: ReportMode;
  /** For `template` mode; absent uses the cycle's default template. */
  template?: string | null;
  /** For `by-type` mode; must be one of the cycle's meeting types. */
  meetingType?: string | null;
  outputLanguage?: LanguageSetting | null;
  detailLevel?: DetailLevel | null;
}

export interface ReportDefaults {
  cycleId: string;
  defaultMode: ReportMode;
  defaultTemplate: string;
  defaultMeetingType: string | null;
  outputLanguage: LanguageSetting;
  detailLevel?: DetailLevel;
  templates: TemplateSummary[];
  meetingTypes: { name: string; template: string }[];
  /** The last choice, when it was made for this cycle. */
  last: LastReport | null;
}

export interface ManagedLlmSettings {
  /** Path to the GGUF file. */
  modelPath: string;
  /** Context size in tokens (2048 or more). */
  ctx: number;
}

export interface EndpointSettings {
  baseUrl: string;
  model: string;
}

export interface LlmSettings {
  /** `managed` or `external`; the cloud is always chosen per meeting. */
  defaultKind: Exclude<LlmKind, "cloud">;
  managed: ManagedLlmSettings;
  external: EndpointSettings;
  cloud: EndpointSettings;
  /** Whether a key is stored in the Credential Manager. Keys are never returned. */
  externalKeySet: boolean;
  cloudKeySet: boolean;
  /**
   * Read only: the external server is the default model and is not on this machine or in a
   * private network, so every meeting of a cycle is sent to it without a confirmation.
   */
  externalHostIsRemote: boolean;
}

/** What the cloud confirmation dialog shows. */
export interface CloudPreview {
  endpointHost: string;
  model: string;
  /** Words of the transcript that would be sent, excluded passages left out. */
  wordCount: number;
  screenshotDescriptions: number;
  /**
   * Items (text, assignee, due date) of the cycle's earlier meetings that go along with the
   * request, whichever model those meetings used. At most 30.
   */
  previousItemCount: number;
  includesAudio: false;
  includesImages: false;
  /** A readable statement of what will be sent where. */
  summaryText: string;
  /** The meeting already has a confirmation for this endpoint. */
  confirmed: boolean;
  /** False while the meeting has no transcript yet (the word count is then 0). */
  transcriptReady: boolean;
}

export type ItemType = "task" | "decision" | "topic" | "note" | "idea" | "budget";
export type CertaintyLevel = "stated" | "inferred" | "unknown";

export interface DraftSection {
  /** Empty for a new section: the application makes an id from the title. */
  id: string;
  title: string;
  description: string;
}

export interface DraftSource {
  track: string;
  speaker: string;
  tStartMs: number;
  tEndMs: number;
  quote: string;
  verified: boolean;
  /** Match score of the quote against the transcript, 0 to 1. */
  match: number;
}

export interface DraftItem {
  id: string;
  type: ItemType;
  text: string;
  /** Description of a task; null when there is none. */
  details: string | null;
  /** Primary participant id of the cycle (backward compatible). */
  assignee: string | null;
  /** All assigned participant ids when multiple people are assigned. */
  assignees?: string[];
  /** When true, the item is assigned to everyone in the project. */
  assignEveryone?: boolean;
  /** Spoken name of a named person not in the cycle's participants. */
  assigneeName: string | null;
  /** `YYYY-MM-DD`. */
  due: string | null;
  certainty: { assignee: CertaintyLevel; due: CertaintyLevel };
  section: string | null;
  relatesTo: string | null;
  /** Null for an item added by hand. */
  source: DraftSource | null;
  edited: boolean;
}

export type DraftWarningCode =
  "window_skipped" | "quote_unverified" | "assignee_unknown" | "summary_failed";

export interface DraftWarning {
  code: DraftWarningCode;
  message: string;
  tStartMs?: number;
  tEndMs?: number;
}

export type ProposedStatus = "done" | "open";
export type StatusDecision = "proposed" | "approved" | "rejected";

/** A proposed status change of an open issue or topic. Nothing is written back before it is approved. */
export interface StatusProposal {
  /** `s1`, `s2`, ... */
  id: string;
  /** An open issue (`#12`) or a topic id. */
  target: string;
  status: ProposedStatus;
  reason: string;
  /** Posted with the change; null until the user writes one. */
  comment: string | null;
  /** Null for a proposal added by hand. */
  source: DraftSource | null;
  decision: StatusDecision;
  edited: boolean;
  /** How sure the model is, 0 to 100; null when it did not say or the change was added by hand. */
  confidence: number | null;
  /** The approval came from the confidence rule, not from the user. */
  autoApproved: boolean;
}

export interface Draft {
  meetingId: string;
  cycle: string;
  date: string;
  language: "pl" | "en";
  mode: ReportMode;
  template: string | null;
  meetingType: string | null;
  sections: DraftSection[];
  summary: string;
  items: DraftItem[];
  /** Absent while the draft has none. */
  statusProposals?: StatusProposal[];
  warnings: DraftWarning[];
}

/** Everything the draft editor shows. Every draft operation returns a new one. */
export interface DraftView {
  draft: Draft;
  /** The report rendered with the meeting's template, in the language of the draft. */
  reportMarkdown: string;
  /** A re-run of `reduce` left a newer draft next to the edited one. */
  hasNewDraft: boolean;
  /** The participants of the cycle, to pick assignees from. */
  participants: { id: string; name: string }[];
  /**
   * The people detected in the meeting, as the report header lists them; empty when nobody was
   * detected and the header keeps the project's participants.
   */
  headerPeople: string[];
  /** The microphone recorded speech but no voice profile is marked as the owner's. */
  recorderUnnamed: boolean;
  transcriptPresent: boolean;
  /** Set when the template could not be used and the built-in layout was rendered instead. */
  reportWarning: string | null;
  /** `reportMarkdown` is the text edited by hand: it no longer follows the items until reset. */
  reportEdited: boolean;
  /** The neutral summary was edited by hand. */
  neutralEdited: boolean;
  /** The draft is read-only right now because an outbox operation of the meeting is running. */
  locked: boolean;
  /** The meeting has been published (or is currently being published). */
  published?: boolean;
}

/** Absent fields stay as they are; `null` clears `details`, `assignee` and `due`. */
export interface DraftItemPatch {
  text?: string;
  details?: string | null;
  assignee?: string | null;
  assignees?: string[];
  assignEveryone?: boolean;
  due?: string | null;
}

export interface NewDraftItem {
  type: ItemType;
  text: string;
  assignee?: string | null;
  assignees?: string[];
  assignEveryone?: boolean;
  due?: string | null;
  section?: string | null;
}

/** `markdown`: GitHub (task checkboxes). `chat`: Discord and Notion (plain bullets). */
export type RenderVariant = "markdown" | "chat" | "neutral";

// ---------- Stage 6: the briefing ----------

/**
 * A task of the briefing. `source` tells whether it is an issue, a task of a published meeting
 * report or a task of a draft that is not published yet (id `draft:<meeting id>/<item id>`).
 */
export interface BriefingTask {
  id: string;
  text: string;
  /** `YYYY-MM-DD`. */
  due: string | null;
  /** The due date is before `today` of the briefing. */
  overdue: boolean;
  source: "issue" | "meeting" | "draft";
  /** The issue number, of an issue or of the one a meeting task points to. */
  issue: number | null;
  url: string | null;
  /** The folder of the meeting a task was raised in. */
  meeting: string | null;
  /** Date (`YYYY-MM-DD`) of the meeting whose approved status proposal closed this task. */
  closedByMeeting?: string | null;
  /** Other keys a local tick of this task may be stored under; absent when there are none. */
  keys?: string[];
  /**
   * Done before the newest processed meeting of the project. Still done (the state is kept), but
   * not listed as recently done; absent when false.
   */
  archived?: boolean;
}

export type BriefingGroupKind = "participant" | "other" | "unassigned";

/** The tasks of one person, sorted by due date. `other` is somebody who is not a participant. */
export interface BriefingGroup {
  kind: BriefingGroupKind;
  participantId: string | null;
  name: string;
  github: string | null;
  overdueCount: number;
  tasks: BriefingTask[];
}

/** What `getBriefing` did to a cloned repository: `skippedDirty` means uncommitted cycle edits. */
export type BriefingPull = "updated" | "upToDate" | "failed" | "skippedDirty";

export interface Briefing {
  cycleId: string;
  cycleName: string;
  /** The day overdue is counted against, `YYYY-MM-DD`. */
  today: string;
  groups: BriefingGroup[];
  openCount: number;
  overdueCount: number;
  /** Tasks known to be done (their issue or topic is closed). */
  done: BriefingTask[];
  /** Open topics only. */
  topics: Topic[];
  /** The repository has a remote the state can be behind. */
  hasRemote: boolean;
  /** `YYYY-MM-DD` of the data shown; null for a local repository without issues. */
  stateAsOf: string | null;
  /** The last attempt to update the clone failed: what is shown is the state of `stateAsOf`. */
  offline: boolean;
  /** The data may be behind the remote. */
  fromCache: boolean;
  /** What this call did to the clone; null without `refresh` and for a repository that is not a clone. */
  pull: BriefingPull | null;
  error: string | null;
  warnings: string[];
}

// ---------- Stage 5: publishing ----------

/** A GitHub API host and whether a token is stored for it. The token itself is never returned. */
export interface GithubHost {
  host: string;
  api: string;
  tokenSet: boolean;
}

/**
 * A secret a cycle file refers to as `cred:name`: a Discord webhook (`discord`), a Discord bot
 * token (`discord-bot`) or a Notion integration token (`notion`).
 */
export interface TargetSecret {
  reference: string;
  /** The cycle that uses it. */
  cycleId: string;
  kind: "discord" | "discord-bot" | "notion";
  set: boolean;
  /**
   * A form that is safe to show, never the secret: the host and the ends of the webhook id,
   * `bot <first four characters>...` for a bot token, `ntn_...<last four>` for a Notion token.
   */
  masked: string | null;
}

export interface PublishingSecrets {
  github: GithubHost[];
  targets: TargetSecret[];
}

/** Whether "Connect account" (the GitHub device flow) is available in this build. */
export interface GithubConnectStatus {
  configured: boolean;
}

/** What to show while the person approves in the browser. The device code stays in the backend. */
export interface GithubDeviceStart {
  userCode: string;
  verificationUri: string;
  /** Seconds between polls. */
  interval: number;
  /** Seconds until the code stops working. */
  expiresIn: number;
}

/** One poll of the connection in progress. No token is ever part of it. */
export type GithubDevicePoll =
  | { state: "pending" }
  | { state: "slowDown"; interval: number }
  | { state: "denied" }
  | { state: "expired" }
  | { state: "connected"; login: string | null };

/** An expected failure is a result with a message, not an error. */
export interface GithubAccess {
  ok: boolean;
  message: string;
  repo: string | null;
  host: string | null;
  tokenSet: boolean;
  login: string | null;
  visibility: "public" | "private" | "internal" | null;
  canPush: boolean | null;
  hasIssues: boolean | null;
}

export interface WebhookCheck {
  ok: boolean;
  message: string;
  name: string | null;
}

export type PublishTargetName = "github" | "discord" | "notion";

export interface PublishTargetView {
  target: PublishTargetName;
  /** The rule in force for the cycle; null when the cycle has no such target. */
  mode: PublishMode | null;
  /** Where `mode` comes from: the project's own rule or the global setting. */
  source: RuleSource;
  /** The global rule for this target (what `mode` is while the project follows it). */
  global: PublishMode;
  /** An explicit publication may use it. */
  available: boolean;
  /** Whether the target has the required configuration (remote/repo, webhook/channel, database). */
  configured?: boolean;
}

export interface PlannedIssue {
  itemId: string;
  title: string;
  assignee: string | null;
  due: string | null;
  /** The issue body includes a description of the task. */
  hasDetails: boolean;
}

/** One task that exporting to Notion creates a page for, or updates when it is already there. */
export interface PlannedNotionPage {
  itemId: string;
  title: string;
  /** The page of an earlier export, when there is one. */
  existingUrl: string | null;
}

export interface PlannedStatus {
  proposalId: string;
  target: string;
  /** True reopens, false closes. */
  open: boolean;
}

export interface PlannedTopicSet {
  id: string;
  /** True reopens, false closes. */
  open: boolean;
}

/** A topic as the publish plan shows it. */
export interface PlannedTopicView extends TopicVersion {
  openedIn: string;
  closedIn: string | null;
}

/** One topic that publishing changes in `topics.yaml`. */
export interface TopicDelta {
  id: string;
  change: "added" | "changed" | "removed";
  /** What the remote has; null for a topic that is added. */
  before: PlannedTopicView | null;
  /** What the commit writes; null for a topic that is removed. */
  after: PlannedTopicView | null;
  /**
   * Somebody changed the topic on the remote since the last pull: the last write wins, so `after`
   * replaces `before`.
   */
  overridesRemote: boolean;
}

/** `topics.yaml` before and after the commit, per topic, as far as the clone can tell. */
export interface TopicsPlan {
  /** Compared with the remote branch as last fetched. False: only with this clone's own branch. */
  againstRemote: boolean;
  changes: TopicDelta[];
  /** Topics the commit leaves as they are. */
  unchanged: number;
}

export interface PlanSummary {
  commit: boolean;
  pushes: boolean;
  files: string[];
  issues: PlannedIssue[];
  statuses: PlannedStatus[];
  topicsAdded: string[];
  topicsSet: PlannedTopicSet[];
  /**
   * `topics.yaml` before and after, per topic. Null or absent when the commit leaves the file
   * alone or the comparison is not possible (the plan says so in its notes); `topicsAdded` and
   * `topicsSet` then name the topics.
   */
  topics?: TopicsPlan | null;
  discord: boolean;
  /** How the message is sent; null when Discord is not part of the plan. */
  discordMode: "webhook" | "bot" | null;
  /** Bot mode: the rest of the message goes into a thread under the summary. */
  discordThread: boolean;
  /** The tasks exported to Notion, one page each. */
  notion: PlannedNotionPage[];
  /** Status changes that were not approved: they are not written back. */
  proposalsPending: number;
}

export type PlanBlockCode =
  | "public_repo_unconfirmed"
  | "discord_bot_token_missing"
  | "notion_token_missing"
  | "nothing_to_publish"
  | "not_in_repository"
  | "speakers_unconfirmed";

export interface PlanBlock {
  code: PlanBlockCode;
  message: string;
  /** For `public_repo_unconfirmed`: `public` or `unknown`. */
  visibility: string | null;
}

export type RepoVisibility = "public" | "private" | "unknown";

export interface RepoPublishInfo {
  key: string | null;
  /** `owner/name` of the GitHub repository, when linked. */
  github: string | null;
  hasRemote: boolean;
  visibility: RepoVisibility;
  confirmed: boolean;
}

export type OpTarget = "github" | "issues" | "discord" | "notion";
export type OpKind =
  | "commit_meeting"
  | "create_issue"
  | "set_issue_state"
  | "post_discord"
  | "commit_correction"
  | "comment_correction"
  | "export_notion"
  | "edit_discord";
export type OpState = "queued" | "running" | "done" | "failed" | "cancelled";

/** One operation of the outbox. `result` is what the operation reported, as JSON. */
export interface OutboxOp {
  id: number;
  meetingId: string;
  target: OpTarget;
  kind: OpKind;
  opKey: string;
  /** What the operation does, for a list. */
  label: string;
  state: OpState;
  attempts: number;
  nextAttemptUnixMs: number | null;
  lastError: string | null;
  result: OpResult | null;
  afterId: number | null;
  createdUnixMs: number;
  updatedUnixMs: number;
}

/** A topic as one side of a `topics.yaml` conflict. */
export interface TopicVersion {
  text: string;
  status: "open" | "closed";
}

/** A topic changed on the remote and by us: ours was kept (last write wins per topic). */
export interface TopicConflictDetail {
  id: string;
  /** The remote's version; null when it was removed meanwhile. */
  theirs: TopicVersion | null;
  /** Our version, the one that was kept; null when we removed the topic. */
  ours: TopicVersion | null;
}

/** The fields the operations report (the keys are written as the backend writes them). */
export interface OpResult {
  folder?: string;
  commit?: string;
  branch?: string;
  pushed?: boolean;
  already_published?: boolean;
  report_url?: string | null;
  local?: "updated" | "behind";
  local_note?: string | null;
  topics?: {
    added: number;
    changed: number;
    removed: number;
    /** The ids of the topics where our version replaced a different change of the remote. */
    conflicts: string[];
    /** With the two versions, when the backend reports them. */
    conflict_details?: TopicConflictDetail[];
  } | null;
  number?: number;
  url?: string;
  sent_chunks?: number;
  /** A correction: the name of the new file in the meeting folder (`corrections-2.md`). */
  file?: string;
  /** A correction: the path of the file in the repository. */
  path?: string;
  /** A meeting update: what happened to `meeting.json` of the meeting folder. */
  /** Status changes: false when the issue already was in the wanted state. */
  changed?: boolean;
  meeting_json?: "updated" | "unchanged" | "kept_foreign" | "missing";
  /** A correction comment: false when an earlier attempt had posted it. */
  commented?: boolean;
  /** A correction comment or a Discord edit that was left out, and why. */
  skipped?: string;
  /** A Notion export: the page, and what happened to it (one of the three is true). */
  page_id?: string;
  created?: boolean;
  updated?: boolean;
  /** The page was trashed by a person: it is left alone and not made again. */
  removed?: boolean;
  /** More than one page had the task's key: the oldest was used and none was deleted. */
  duplicates?: number;
  /** A Discord post: where it went. In bot mode `message_ids` has every message sent. */
  channel_id?: string;
  message_ids?: string[];
  /** Bot mode: the thread opened under the summary, when the cycle asks for one. */
  thread_id?: string | null;
  /** A Discord edit: the summary was edited, and the reply was posted in the thread. */
  edited?: boolean;
  replied?: boolean;
  /** A Discord update: total messages posted and destination. */
  messages?: number;
  dest?: string;
  deleted?: boolean;
  summary_chunks?: number;
}

export interface OutboxState {
  ops: OutboxOp[];
  /** Targets that did not answer: operations for them wait until the network is back. */
  offline: OpTarget[];
  nowUnixMs: number;
}

/** Differences between the baseline ("what is out there") and the current draft/report. */
export interface UpdateDiff {
  reportChanged: boolean;
  tasksChanged: string[];
  /** Tasks whose description changed: only the issue and `meeting.json` follow. */
  taskDetailsChanged: string[];
  tasksAdded: string[];
  tasksRemoved: string[];
  otherChanged: boolean;
  /** Ids of the status changes whose decision differs from what was sent. */
  statusesChanged: string[];
  /** The people in the report header differ from the published ones: only the report follows. */
  peopleChanged: boolean;
  /** Operations of an earlier update that never went out and are carried into the next update. */
  pendingOps: boolean;
}

/** One human-readable target summary line for the update preview. */
export interface UpdateTargetLine {
  target: OpTarget;
  line: string;
}

/** Preview of what `publishMeetingUpdate` would send for an already published meeting. */
export interface UpdatePreview {
  unsentChanges: boolean;
  diff: UpdateDiff;
  title: string;
  /** Display targets receiving operations (`github`, `discord`, `notion`). */
  targets: PublishTargetName[];
  lines: UpdateTargetLine[];
  blocks: PlanBlock[];
  notes: string[];
  /** Non-null when an update cannot start right now. */
  busyCode: "update_in_progress" | "publication_in_progress" | "publishing_now" | null;
  busyMessage: string | null;
}

/** Preview of the Discord message(s) a publish would send. */
export interface DiscordPreview {
  mode: "webhook" | "bot";
  /** Masked webhook address or `#<channel_id>`. */
  destination: string;
  /** The whole message text, messages joined by a blank line. */
  text: string;
  /** The messages exactly as a publish would send them. */
  messages: string[];
  /** Bot mode: issue links and files go into a thread under the summary. */
  thread: boolean;
  /** The report address is not known yet and will be added after publishing. */
  reportLinkPending: boolean;
}

export interface PublishPlan {
  meetingId: string;
  cycleId: string;
  targets: PublishTargetView[];
  /** Enabled targets (mode other than off) that cannot publish yet (not connected/configured). */
  notConnected?: PublishTargetName[];
  /** Preview of the Discord message when Discord is configured and enabled. */
  discordPreview?: DiscordPreview | null;
  summary: PlanSummary;
  blocks: PlanBlock[];
  notes: string[];
  repo: RepoPublishInfo;
  /** The meeting has been published (or is currently being published). */
  locked: boolean;
  /** A newer draft waits for a decision: publish after choosing one. */
  newDraftPending: boolean;
  ops: OutboxOp[];
  /** Preview of unsent edits for an already published meeting (`null` before publication). */
  update?: UpdatePreview | null;
  /** Set when the project publishes nowhere: the meeting is approved on this computer. */
  approval?: LocalApproval | null;
}

export interface LocalApproval {
  /** `null` while the meeting is not approved. */
  approvedUnixMs: number | null;
  /** The report or the transcript differs from what was approved. */
  changed: boolean;
  /** The local folder of the project that gets a copy, when one is chosen. */
  folder: string | null;
  /** Targets of the project that are switched on but not connected. */
  disconnected: PublishTargetName[];
}

export interface ApproveResult {
  plan: PublishPlan;
  /** Where the approved files were copied to. */
  copiedTo: string | null;
  /** Why they were not copied although a folder is chosen; the approval holds anyway. */
  folderProblem: string | null;
}

export interface PublishResult {
  plan: PublishPlan;
  /** Operations that were queued by this call. */
  queued: number;
}

export interface PublicRepoConfirmation {
  key: string | null;
  visibility: RepoVisibility;
  /** Operations the check had refused that run again. */
  released: number;
}

export interface CycleTask {
  number: number;
  title: string;
  assignee: string | null;
  url: string | null;
  /** The meeting the issue was made in, when it was made from an item. */
  meeting: string | null;
  /** Closed before the newest processed recording (the rule of the briefing); false when open. */
  archived: boolean;
}

export interface CycleTasks {
  cycleId: string;
  /** `owner/name`, when the repository is linked to GitHub. */
  repo: string | null;
  /** `YYYY-MM-DD` of the last successful read of the issues; null when never read. */
  asOf: string | null;
  open: CycleTask[];
  done: CycleTask[];
}

// ----- corrections to a published meeting -------------------------------------------------------

/** One operation of a correction (the new file, or the comment on the issue). */
export interface CorrectionStep {
  opId: number;
  state: "queued" | "running" | "done" | "failed";
  attempts: number;
  nextAttemptUnixMs: number | null;
  lastError: string | null;
  result: OpResult | null;
}

/**
 * Where a correction stands: `local` (written, not queued), `queued`, `running`, `published` (the
 * file is in the repository) or `failed`.
 */
export type CorrectionState = "local" | "queued" | "running" | "published" | "failed";

/** A note written after a meeting was published. The published draft never changes. */
export interface Correction {
  id: string;
  /** `YYYY-MM-DD`, the day it was written. */
  date: string;
  text: string;
  /** The item of the meeting it corrects. */
  item: string | null;
  /** The issue it corrects, `#12`. */
  issue: string | null;
  state: CorrectionState;
  file: CorrectionStep | null;
  comment: CorrectionStep | null;
  /** Bot mode: the edit of the Discord summary (and the reply in its thread). */
  discordEdit?: CorrectionStep | null;
  /** The name of the file in the meeting folder once published. */
  fileName: string | null;
  url: string | null;
  /** Only a correction that was never queued can be deleted. */
  canDelete: boolean;
}

export interface Corrections {
  meetingId: string;
  cycleId: string;
  /** The draft is locked (published or queued): corrections can be added. */
  locked: boolean;
  /** The meeting is in the repository (or its commit is queued): corrections can be published. */
  inRepository: boolean;
  /** The rule of the `github` target, which decides when a correction is published. */
  rule: PublishMode;
  corrections: Correction[];
}

/** What publishing unsent edits of a published meeting across all published targets did. */
export interface MeetingUpdateResult {
  /** Operations queued by this call (0 when already up to date). */
  queued: number;
  /** Nothing changed compared with the newest live update or the original publication. */
  upToDate: boolean;
  /** Targets that received update operations (`github`, `discord`, `notion`). */
  targets: PublishTargetName[];
  /** Title of this update group. */
  title: string;
  notes: string[];
  plan: PublishPlan;
}

/** What publishing the edited report of a published meeting did. */
export interface ReportUpdateResult {
  /** Operations queued by this call (0 when the repository holds this report already). */
  queued: number;
  /** The repository already holds this report (the published one, or the newest update). */
  upToDate: boolean;
  notes: string[];
}

export interface PublishedCorrections {
  corrections: Corrections;
  /** Operations queued by this call. */
  queued: number;
  notes: string[];
}

// ---------- UX Overhaul: project preferences, wizard, media import, global voices ----------

export type CycleSummary = CycleDto;

export interface ProjectPrefs {
  cycleId: string;
  localSaveEnabled: boolean;
  localSaveDir: string;
  llmKindOverride?: string | null;
  llmModelOverride?: string | null;
  /**
   * What happens to the audio of this project's meetings after processing. Absent or null
   * follows the global "Keep audio after processing" setting.
   */
  audioRetention?: "keep" | "delete" | null;
}

export interface WizardCreateProjectInput {
  mode: "auto" | "existing";
  repoPath?: string | null;
  remoteUrl?: string | null;
  id: string;
  name: string;
  outputLanguage?: string | null;
  defaultReportMode?: string | null;
  githubRepo?: string | null;
  discordWebhookRef?: string | null;
  localSaveEnabled?: boolean | null;
  localSaveDir?: string | null;
}

/** Whether a GitHub token is saved: a boolean and the API host, never the token. */
export interface GithubRepoStatus {
  tokenSet: boolean;
  host: string;
}

/** The private repository the person confirmed in the wizard. */
export interface GithubRepoRequest {
  /** Repository name without the owner. */
  name: string;
  /** An organization to create it in; empty or absent for the token's own account. */
  owner?: string | null;
  /** True only after the confirm step; without it nothing is sent to GitHub. */
  confirmed: boolean;
}

export type GithubRepoOutcomeStatus = "created" | "local_only";
export type GithubFallbackReason = "no_token" | "not_confirmed" | "invalid_name" | "failed";

/** What happened to the GitHub step: created, or fell back to a local-only project with a message. */
export interface GithubRepoOutcome {
  status: GithubRepoOutcomeStatus;
  reason: GithubFallbackReason | null;
  message: string;
  /** `owner/name` when created. */
  repo: string | null;
  url: string | null;
  /** False when the repository exists but could not be linked to the project (absent: linked). */
  linked?: boolean;
}

/** What changing a project's repository would throw away, for the confirm step. */
export interface GithubRepoChangePreview {
  /** The change replaces or removes a linked repository, so the issue state is cleared. */
  clears: boolean;
  /** Local ticks of GitHub issues (`#N`) that will be forgotten. */
  forgottenTicks: number;
}

export interface WizardCreateResult {
  cycle: CycleDto;
  github: GithubRepoOutcome;
}

export interface ImportMeetingInput {
  cycleId: string;
  filePath: string;
  mediaMode: "audio_only" | "audio_and_slides";
  reportMode: string;
  meetingType?: string | null;
  outputLanguage?: string | null;
  processNow: boolean;
}

export interface ImportProgress {
  fraction: number;
  message: string;
  etaSeconds: number | null;
}

export interface DetectedVisionModel {
  modelPath: string;
  mmprojPath?: string | null;
}

export interface DetectedModels {
  llamaServerPath: string | null;
  llmModels: string[];
  visionModels: string[];
  visionPairs?: DetectedVisionModel[];
  defaultLocalSaveDir: string;
}

/** One person affected by "Trim now" in Settings > Voice profiles. */
export interface VoiceTrimPerson {
  id: string;
  name: string;
  /** Automatic voice samples removed (or about to be). */
  samples: number;
  /** Clip recordings removed with them. */
  clips: number;
}

/** What "Trim now" removes (a preview) or removed. Manually enrolled samples are never included. */
export interface VoiceTrimReport {
  samples: number;
  clips: number;
  people: VoiceTrimPerson[];
}

export interface GlobalVoiceProfile {
  id: string;
  name: string;
  cycleId: string | null;
  projects: string[];
  sampleCount: number;
  updatedUnixMs: number;
  hasSampleClip: boolean;
  isOwner?: boolean;
}

// ----- Stage 7: Notion and the Discord bot ------------------------------------------------------

/** The Notion property types the field mapping knows. */
export type NotionPropertyType =
  | "title"
  | "rich_text"
  | "select"
  | "multi_select"
  | "date"
  | "status"
  | "url"
  | "number"
  | "checkbox"
  | "people";

/** An expected failure is a result with a message, not an error. */
export interface NotionAccess {
  ok: boolean;
  message: string;
  /** The name of the integration. */
  botName: string | null;
  databaseTitle: string | null;
  dataSources: { id: string; name: string }[];
  tokenSet: boolean;
}

/** One problem of the field mapping; `field` is a key of `NotionProperties`. */
export interface NotionMappingProblem {
  field: keyof NotionProperties;
  message: string;
}

export interface NotionSchema {
  /** The data source the properties belong to. */
  dataSourceId: string;
  properties: { name: string; type: NotionPropertyType }[];
  /** The mapping the properties suggest. */
  proposed: NotionProperties;
  /** The mapping the cycle has now. */
  current: NotionProperties;
  /** What is wrong with `current`: a missing property or one of a type the field cannot use. */
  problems: NotionMappingProblem[];
}

export type DiscordChannelKind = "text" | "announcement" | "forum";

/** An expected failure is a result with a message, not an error. */
export interface DiscordBotCheck {
  ok: boolean;
  message: string;
  botName: string | null;
  guildName: string | null;
  channelName: string | null;
  channelKind: DiscordChannelKind | null;
  /** Names of the permissions the bot lacks in the channel (`CREATE_PUBLIC_THREADS`, ...). */
  missing: string[];
  tokenSet: boolean;
}

export interface DiscordMember {
  userId: string;
  username: string;
  globalName: string | null;
  nick: string | null;
  bot: boolean;
}

export interface DiscordRole {
  roleId: string;
  name: string;
  mentionable: boolean;
}

// ----- project knowledge base (schemas/knowledge-*.schema.json) -------------------------------

export type KnowledgeErrorCode =
  | "bad_request"
  | "environment_not_ready"
  | "gpu_busy"
  | "index_busy"
  | "internal"
  | "llm_not_local"
  | "model_missing"
  | "newer_database"
  | "no_knowledge_base"
  | "timeout";

export type KnowledgeSourceKind = "folder" | "file";

export interface KnowledgeSource {
  id: string;
  path: string;
  kind: KnowledgeSourceKind;
  /** Searched, but left out of the project summary. */
  indexOnly: boolean;
  exclude: string[];
  /** False while the folder cannot be reached (a disconnected drive). */
  available: boolean;
}

export interface KnowledgeIndex {
  files: number;
  /** Passages searchable by words. */
  chunks: number;
  /** Passages also searchable by meaning. */
  embeddedChunks: number;
  lastScanUnixMs: number | null;
}

export type KnowledgeScanPhase = "words" | "meaning" | "brief";

export interface KnowledgeScan {
  phase: KnowledgeScanPhase;
  done: number;
  total: number;
}

export interface KnowledgeOverview {
  cycleId: string;
  sources: KnowledgeSource[];
  /** `null` while the project has no index. */
  index: KnowledgeIndex | null;
  /** The running scan, if any. */
  scan: KnowledgeScan | null;
}

/** Payload of the `knowledge-progress` event. */
export interface KnowledgeProgress {
  cycleId: string;
  state: "running" | "done" | "cancelled" | "failed";
  scan: KnowledgeScan | null;
  /** With `done`: the files were indexed but the summary could not be written. */
  error: KnowledgeErrorCode | null;
}

export type KnowledgeSkipReason =
  | "cloud_placeholder"
  | "corrupt"
  | "encrypted"
  /** Left out by the owner. */
  | "excluded"
  /** Left out automatically. */
  | "ignored"
  | "link"
  | "memory"
  | "secret"
  | "timeout"
  | "too_large"
  | "unreadable"
  | "unsupported";

export interface KnowledgeSkippedFile {
  sourceId: string;
  file: string;
  reason: KnowledgeSkipReason;
}

/** What a scan would read, shown before it is started. */
export interface KnowledgePreview {
  files: number;
  bytes: number;
  pages: number;
  estimatedSeconds: number | null;
  skipped: { reason: KnowledgeSkipReason; count: number }[];
  warnings: ("many_files" | "many_pages")[];
}

export interface KnowledgeBrief {
  /** `null` until a summary has been written. */
  generated: string | null;
  /** The summary holds text of a meeting since deleted or changed, so `generated` is `null`. */
  stale: boolean;
  /** The owner's part; a scan never overwrites it. */
  corrections: string;
}

/** The optional search model. */
export interface KnowledgeModelStatus {
  /** `null` while it cannot be checked (no processing environment yet). */
  status: ModelCacheStatus | null;
  downloading: boolean;
  sizeMb: number;
}

/** Payload of the `knowledge-model-progress` event. */
export interface KnowledgeModelProgress {
  state: "running" | "done" | "cancelled" | "failed";
  fraction: number;
  message: string;
}

export interface KnowledgePassage {
  kind: "document" | "meeting" | "task";
  file: string;
  /** Page, slide, heading, sheet and row, or line. */
  location: string;
  date: string | null;
  text: string;
}

/** From your files, general knowledge, or not found in your files. Decided by code. */
export type KnowledgeMark = "project" | "general" | "not_in_files";

/** Plain text taken from files and a model: never render it as HTML or Markdown. */
export interface KnowledgeAnswer {
  mark: KnowledgeMark;
  text: string;
  /** `passage` is an index into the passages of the same question. */
  facts: { text: string; passage: number | null }[];
  note: string | null;
}

/** Payload of the `knowledge-ask` event. */
export type KnowledgeAskEvent = { askId: string; cycleId: string } & (
  | { stage: "searching" }
  | { stage: "passages"; passages: KnowledgePassage[] }
  | { stage: "answer"; answer: KnowledgeAnswer }
  | { stage: "failed"; error: KnowledgeErrorCode }
);
