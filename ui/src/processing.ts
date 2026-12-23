import type {
  JobState,
  MeetingSummary,
  ScreenshotDescription,
  StageName,
  StageStatus,
  StageView,
  TranscriptSegment,
  TranscriptSpeaker,
} from "./ipc/types";

const STAGE_LABELS: Record<StageName, string> = {
  asr: "Transcription",
  diarize: "Speaker separation",
  merge: "Merge",
  speaker_id: "Speaker recognition",
  clips: "Sample clips",
  audio_cleanup: "Audio cleanup",
  vision: "Screenshot analysis",
  extract: "Extract items",
  reduce: "Build draft",
};

const STAGE_STATUS_LABELS: Record<StageStatus, string> = {
  pending: "Pending",
  running: "Running",
  done: "Done",
  failed: "Failed",
};

const JOB_STATE_LABELS: Record<JobState, string> = {
  queued: "Queued",
  waiting: "Waiting",
  running: "Processing",
  paused: "Paused",
  failed: "Failed",
  done: "Processed",
};

export function stageLabel(stage: StageName): string {
  return STAGE_LABELS[stage];
}

export function stageStatusLabel(status: StageStatus): string {
  return STAGE_STATUS_LABELS[status];
}

export function jobStateLabel(state: JobState): string {
  return JOB_STATE_LABELS[state];
}

/** Whole percent of a 0..1 fraction, clamped. */
export function percent(fraction: number): number {
  if (!Number.isFinite(fraction)) return 0;
  return Math.round(Math.min(1, Math.max(0, fraction)) * 100);
}

/** Progress of one stage in 0..1: done counts fully, a running stage by its live fraction. */
export function stageProgress(stage: Pick<StageView, "status" | "fraction">): number {
  if (stage.status === "done") return 1;
  if (stage.status === "running") return Math.min(1, Math.max(0, stage.fraction ?? 0));
  return 0;
}

/** Overall progress of a list of stages in 0..1 (each stage weighs the same). */
export function stagesProgress(stages: StageView[]): number {
  if (stages.length === 0) return 0;
  return stages.reduce((sum, s) => sum + stageProgress(s), 0) / stages.length;
}

/** A job that is queued, waiting or running blocks a second Process request. */
export function isJobActive(state: JobState | null | undefined): boolean {
  return state === "queued" || state === "waiting" || state === "running";
}

/**
 * Whether Process may be started for a meeting: not while it is being recorded (or still needs
 * recovery) and not while it has a job that is active or failed (a failed job is retried from
 * the queue).
 */
export function canProcess(meeting: MeetingSummary, recordingMeetingId: string | null): boolean {
  if (meeting.state === "recording" || meeting.state === "recoverable") return false;
  if (recordingMeetingId !== null && recordingMeetingId === meeting.id) return false;
  if (meeting.needsReprocess === true) {
    const job = meeting.job ?? null;
    return job === null || job === "done";
  }
  if (meeting.job === "done" && (Boolean(meeting.reportUrl) || meeting.publishLocked === true)) {
    return false;
  }
  const job = meeting.job ?? null;
  return job === null || job === "done";
}

/** Gap threshold (24 hours) after which continuing a meeting shows an age warning. */
export const CONTINUATION_GAP_WARN_MS = 24 * 60 * 60 * 1000;

/** Whether continuing needs the "stop processing" confirmation: a job that is mid-pipeline. */
export function jobNeedsAbortPrompt(job: MeetingSummary["job"]): boolean {
  return job === "running" || job === "waiting";
}

/** Whether a meeting has been published (or locked by an active/completed publication). */
export function isMeetingPublished(
  meeting: Pick<MeetingSummary, "reportUrl" | "publishLocked">,
): boolean {
  return Boolean(meeting.reportUrl) || meeting.publishLocked === true;
}

/** Whether a meeting is eligible to show the Continue button (newest in project, not published, has a recording, not recording, not awaiting crash recovery). */
export function canShowContinueButton(
  meeting: Pick<
    MeetingSummary,
    "trackCount" | "state" | "isLatestInProject" | "reportUrl" | "publishLocked"
  >,
  isNewestInProject: boolean,
): boolean {
  const isLatest = meeting.isLatestInProject ?? isNewestInProject;
  return (
    isLatest &&
    !isMeetingPublished(meeting) &&
    meeting.trackCount > 0 &&
    meeting.state !== "recording" &&
    meeting.state !== "recoverable"
  );
}

/** Whether more than 24 hours have passed since the meeting ended. */
export function isContinuationGapLong(
  meeting: Pick<MeetingSummary, "startedUnixMs" | "durationMs">,
  nowMs: number = Date.now(),
): boolean {
  const endedAt = meeting.startedUnixMs + (meeting.durationMs ?? 0);
  return nowMs - endedAt > CONTINUATION_GAP_WARN_MS;
}

const SPEAKER_PALETTE = ["#ff2a6d", "#fcee0a", "#05ffa1", "#b388ff", "#ff9e4a", "#4d9fff"];
const USER_COLOR = "#00f0ff";

/** Stable colour per speaker: the user is always cyan, the others cycle through the palette. */
export function speakerColors(speakers: TranscriptSpeaker[]): Record<string, string> {
  const colors: Record<string, string> = {};
  let next = 0;
  for (const s of speakers) {
    if (s.kind === "user") {
      colors[s.id] = USER_COLOR;
    } else {
      colors[s.id] = SPEAKER_PALETTE[next % SPEAKER_PALETTE.length];
      next += 1;
    }
  }
  return colors;
}

export type TimelineItem =
  | { kind: "segment"; segment: TranscriptSegment }
  | { kind: "screenshot"; screenshot: ScreenshotDescription }
  | { kind: "continuation"; offsetMs: number };

/**
 * Segments in time order with every screenshot and continuation marker inserted before the first
 * segment that starts at or after that offset (trailing markers/screenshots go last).
 */
export function buildTimeline(
  segments: TranscriptSegment[],
  screenshots: ScreenshotDescription[],
  continuations: number[] = [],
): TimelineItem[] {
  const segs = [...segments].sort((a, b) => a.startMs - b.startMs || a.id - b.id);
  const shots = [...screenshots].sort((a, b) => a.offsetMs - b.offsetMs);
  const conts = [...continuations].sort((a, b) => a - b);
  const items: TimelineItem[] = [];
  let s = 0;
  let c = 0;
  for (const segment of segs) {
    while (c < conts.length && conts[c] <= segment.startMs) {
      items.push({ kind: "continuation", offsetMs: conts[c] });
      c += 1;
    }
    while (s < shots.length && shots[s].offsetMs <= segment.startMs) {
      items.push({ kind: "screenshot", screenshot: shots[s] });
      s += 1;
    }
    items.push({ kind: "segment", segment });
  }
  for (; c < conts.length; c += 1) items.push({ kind: "continuation", offsetMs: conts[c] });
  for (; s < shots.length; s += 1) items.push({ kind: "screenshot", screenshot: shots[s] });
  return items;
}

/**
 * The segment a time in the meeting belongs to: the one that contains it, else the one that
 * starts closest before it, else the first one after it. Null for no segments.
 */
export function segmentAt(segments: TranscriptSegment[], ms: number): TranscriptSegment | null {
  if (segments.length === 0) return null;
  const sorted = [...segments].sort((a, b) => a.startMs - b.startMs || a.id - b.id);
  const inside = sorted.find((s) => s.startMs <= ms && ms <= s.endMs);
  if (inside) return inside;
  const before = sorted.filter((s) => s.startMs <= ms);
  return before.length > 0 ? before[before.length - 1] : sorted[0];
}

/** The note of a stage that finished without doing anything, as it is shown. */
export function stageSkipText(stage: Pick<StageView, "status" | "note">): string | null {
  return stage.status === "done" && stage.note ? `Skipped: ${stage.note}` : null;
}

/** The model key of the optional speed-up model, which downloads on its own. */
export const DRAFT_MODEL_KEY = "gemma-mtp";

/** True for the last progress message of a draft download: finished, cancelled or failed. */
export function isDraftDownloadEnd(message: string): boolean {
  return /^(finished|cancelled|failed)\b/i.test(message.trim());
}

/**
 * What is left of the progress bars after `models-changed`: the draft download runs apart from
 * the others, so its bar ends only with its own last message.
 */
export function keepDraftProgress<T>(progress: Record<string, T>): Record<string, T> {
  const draft = progress[DRAFT_MODEL_KEY];
  return draft === undefined ? {} : { [DRAFT_MODEL_KEY]: draft };
}
