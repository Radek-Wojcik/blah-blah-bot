/**
 * Publishing in the mock backend: secrets that are only ever flags, the publication plan, an
 * outbox that runs operations one by one against a fake GitHub and a fake Discord (nothing
 * leaves the page), the public repository gate, the read-only draft after publishing, the
 * `topics.yaml` merge with its conflicts, and the tasks read from the issues.
 *
 * Fictional data only. The fake world can be driven from tests and screenshots through
 * `MockHooks` (`window.__bbbMock`): switch the network off, close an issue as a colleague
 * would, make the repository private.
 */
import type { Backend, Unsubscribe } from "./backend";
import { MOCK_TODAY, githubIdentity, type CycleStore } from "./mock-cycles";
import type { MockDrafts } from "./mock-drafts";
import {
  createMockIntegrations,
  type IntegrationHooks,
  type NotionTask,
} from "./mock-integrations";
import { isInboxCycle } from "../cycles";
import { fail } from "./mock-util";
import {
  type SecretKind,
  apiHost,
  botTokenProblem,
  correctionProblem,
  hasControlChars,
  isDiscordConfigured,
  issueUrl,
  maskBotToken,
  maskNotionToken,
  maskWebhook,
  notionTokenProblem,
  opLocksDraft,
  opMarksPublished,
  parseWebhook,
  referenceKindByName,
  resolvePublishRule,
  tokenProblem,
  webBase,
} from "../publish";
import type {
  Correction,
  CorrectionState,
  CorrectionStep,
  Corrections,
  CycleTask,
  CycleTasks,
  DiscordBotTarget,
  DiscordPreview,
  Draft,
  DraftItem,
  DraftView,
  GithubDevicePoll,
  MeetingUpdateResult,
  OpKind,
  OpResult,
  OpState,
  OpTarget,
  OutboxOp,
  OutboxState,
  PlanBlock,
  ProposedStatus,
  PlanSummary,
  PlannedTopicView,
  PublicRepoConfirmation,
  GithubFallbackReason,
  GithubRepoOutcome,
  PublishPlan,
  ApproveResult,
  LocalApproval,
  PublishResult,
  PublishedCorrections,
  ReportUpdateResult,
  PublishTargetName,
  PublishTargetView,
  PublishingSecrets,
  RepoVisibility,
  Topic,
  TopicConflictDetail,
  TopicDelta,
  TopicsPlan,
  UpdateDiff,
  UpdatePreview,
  UpdateTargetLine,
} from "./types";

type PublishMethods = Pick<
  Backend,
  | "publishingSecrets"
  | "setGithubToken"
  | "clearGithubToken"
  | "githubConnectStatus"
  | "githubDeviceStart"
  | "githubDevicePoll"
  | "githubDeviceCancel"
  | "testGithubAccess"
  | "setGithubRepo"
  | "createProjectGithubRepo"
  | "previewGithubRepoChange"
  | "setTargetSecret"
  | "clearTargetSecret"
  | "testDiscordWebhook"
  | "testNotionAccess"
  | "notionSchema"
  | "setNotionMapping"
  | "testDiscordBot"
  | "searchDiscordMembers"
  | "listDiscordRoles"
  | "setParticipantDiscord"
  | "reexportNotion"
  | "publishPlan"
  | "publishMeeting"
  | "confirmPublicRepo"
  | "approveMeeting"
  | "outboxState"
  | "retryOutboxOp"
  | "cancelOutboxOp"
  | "cycleTasks"
  | "listCorrections"
  | "addCorrection"
  | "publishCorrections"
  | "publishMeetingUpdate"
  | "publishReportUpdate"
  | "deleteCorrection"
  | "onOutboxChanged"
>;

/** An issue of the fake GitHub. */
export interface FakeIssue {
  number: number;
  title: string;
  /** The GitHub login. */
  assignee: string | null;
  state: "open" | "closed";
  /** The meeting and item the issue was made from; null for an issue made by hand. */
  meeting: string | null;
  item: string | null;
  due: string | null;
  /** The description in the issue body. */
  details?: string | null;
}

/** A message the fake Discord received. */
export interface FakeDiscordPost {
  reference: string;
  content: string;
}

/** What a test or a screenshot may do to the fake world. */
export interface MockHooks extends IntegrationHooks {
  /** No target answers while it is on. Turning it off lets waiting operations run again. */
  setOffline(offline: boolean): void;
  /**
   * The GitHub sign-in: whether a client id is configured, and the answers of the next polls
   * (the default is one "pending" and then "connected" as `demo-user`).
   */
  setGithubConnect(options: { configured?: boolean; script?: GithubDevicePoll[] }): void;
  /** A colleague closes (or reopens) an issue on GitHub. It shows in the tasks after a pull. */
  closeIssue(number: number): void;
  /** Closes an issue and reports it as archived in the tasks of its project. */
  archiveIssue(number: number): void;
  reopenIssue(number: number): void;
  setVisibility(visibility: "public" | "private"): void;
  /** A waiting operation fails for good, as after an error that retrying cannot fix. */
  failOp(id: number): void;
  issues(): FakeIssue[];
  discordPosts(): FakeDiscordPost[];
  /** The earlier items the next processing of the cycle would be given (done ones are left out). */
  nextContext(cycleId: string): { text: string; issue: string }[];
  /** The `topics.yaml` of the remote, as a colleague left it. */
  remoteTopics(): Topic[];
  /** The plan cannot compare `topics.yaml` with the remote: it names the topics instead. */
  setTopicsUnknown(unknown: boolean): void;
  /** The comments the fake GitHub holds on an issue. */
  issueComments(number: number): string[];
  /** The correction files the fake repository holds, in the order they were added. */
  correctionFiles(): { path: string; text: string }[];
  /**
   * The corrections the next processing of the cycle would be given (written or published),
   * newest first, with the text of the item they are about.
   */
  nextCorrections(
    cycleId: string,
  ): { text: string; item: string | null; issue: string | null; date: string }[];
}

export interface MockPublishing {
  methods: PublishMethods;
  hooks: MockHooks;
  /** The meeting has been published (or is currently sending). Mirrors backend `flow::is_locked`. */
  isLocked(meetingId: string): boolean;
  /** An outbox operation of the meeting is currently running (sending). Mirrors `flow::is_sending`. */
  isSending(meetingId: string): boolean;
  /** Item ids present in any published snapshot of the meeting (never reused). */
  reservedItemIds(meetingId: string): ReadonlySet<string>;
  /** The pull of a repository also reads the issues again. */
  refreshIssues(repoId: string): void;
}

/** What a change of a project's GitHub repository needs to know about the rest of the app. */
export interface RepoChangeGuard {
  /** Throws `busy` while something works on a project of the repository. */
  assertIdle(repoId: string): void;
  /** Local ticks of GitHub issues of the repository's projects. */
  tickCount(repoId: string): number;
  /** Forgets them and returns how many went. */
  forgetTicks(repoId: string): number;
}

export interface PublishDeps {
  /** The local folder the user chose for a project, empty when none. */
  localFolder?: (cycleId: string) => string;
  cycles: CycleStore;
  /** Without it nothing is ever busy and no ticks exist. */
  repoGuard?: RepoChangeGuard;
  /** Whether a task key of a project is ticked off in the application. */
  isTicked?: (cycleId: string, taskKey: string) => boolean;
  drafts: MockDrafts;
  /** Milliseconds one operation takes (two ticks). */
  stepMs: number;
  /** The simulated time, in Unix milliseconds. */
  now: () => number;
  screenshotCount: (meetingId: string) => number;
  /** A cycle was modified through an integration helper (`setNotionMapping`, `setParticipantDiscord`). */
  onCyclesChanged?: () => void;
}

const DEFAULT_API = "https://api.github.com";
const CREDENTIAL_REFERENCE = /^cred:[A-Za-z0-9][A-Za-z0-9_./-]*$/;
const BACKOFF_MS = 30_000;
const BACKOFF_MAX_MS = 30 * 60_000;

type OfflineGroup = "github" | "discord" | "notion";

/** Where an operation talks to: GitHub and its issues are one server. */
const group = (t: OpTarget): OfflineGroup =>
  t === "discord" ? "discord" : t === "notion" ? "notion" : "github";

const offlineHost = (g: OfflineGroup): string =>
  g === "discord" ? "discord.com" : g === "notion" ? "api.notion.com" : "api.github.com";

/** Eight hex digits made from a text: a stand-in for a commit hash. */
function fakeSha(seed: string): string {
  let h = 2166136261;
  for (const c of seed) h = Math.imul(h ^ c.codePointAt(0)!, 16777619);
  return (h >>> 0).toString(16).padStart(8, "0").slice(0, 7);
}

/** The issues the demo repository already has, from earlier meetings. */
function demoIssues(): FakeIssue[] {
  const issue = (
    number: number,
    title: string,
    assignee: string | null,
    state: FakeIssue["state"],
    meeting: string,
    item: string,
  ): FakeIssue => ({ number, title, assignee, state, meeting, item, due: null });
  return [
    issue(9, "Book the test range for the December firing", "alex-demo", "closed", "m3", "i02"),
    issue(10, "Prepare the field test checklist", "jan-demo", "open", "m3", "i04"),
    issue(11, "Order the spare thruster valves", "kasia-demo", "open", "m4", "i05"),
    issue(12, "Finish the antenna mount drawings", "jan-demo", "open", "m4", "i07"),
  ];
}

/** What the colleague left in `topics.yaml` of the remote, which the local clone does not have. */
function demoRemoteTopics(local: Topic[]): Topic[] {
  const out = local.map((t) =>
    t.id === "t-1" ? { ...t, text: "Decide the rover wheel size and the tyre type" } : { ...t },
  );
  out.push({
    id: "t-3",
    text: "Plan the field test in December",
    status: "open",
    openedIn: "2026-11-12",
  });
  return out;
}

interface IssueCache {
  asOf: string | null;
  issues: FakeIssue[];
}

/** A correction as the mock keeps it (what `work/corrections.json` holds). */
interface StoredCorrection {
  id: string;
  date: string;
  text: string;
  item: string | null;
  issue: string | null;
}

type Payload =
  | { kind: "commit" }
  | { kind: "correction"; correction: StoredCorrection; meetingDate: string }
  | {
      kind: "report-update";
      seq: number;
      markdown: string;
      title?: string;
      meetingLine?: string;
      snapshot?: string;
      /** False: only `meeting.json` changes. */
      writeReport?: boolean;
      /** Topic changes that go into the same commit. */
      topics?: StatusChange[];
    }
  | {
      kind: "issue";
      itemId: string;
      title: string;
      assignee: string | null;
      due: string | null;
      details?: string | null;
      snapshot?: string;
    }
  | {
      kind: "status";
      proposalId: string;
      number: number;
      open: boolean;
      comment: string | null;
      /** The approval was withdrawn: undo what was sent. */
      reverse?: boolean;
    }
  | { kind: "discord"; reference: string; bot: DiscordBotTarget | null }
  | {
      kind: "discord-update";
      seq: number;
      snapshot: string;
      baselineSnapshot?: string | null;
      reportChanged?: boolean;
      title: string;
      meetingLine: string;
      reference: string;
      bot: DiscordBotTarget | null;
    }
  | { kind: "notion"; itemId: string; task: NotionTask; snapshot?: string };

/** One status change an update sends: apply the proposal, or undo it. */
interface StatusChange {
  proposalId: string;
  target: string;
  status: ProposedStatus;
  reverse: boolean;
}

/** What was sent for one proposal so far; `changed` false: it was in that state already. */
type SentStatus = { applied: boolean; changed: boolean };

const STATUS_KEY = /^status(?:-update:\d+)?:(.+)$/;

interface Snapshot {
  draft: Draft;
  cycleId: string;
  github: string | null;
  api: string | null;
  markdown: string;
  chat: string;
  headerPeople: string[];
  screenshots: number;
}

/** A fault of the fake servers: the network is off, or the request is refused for good. */
type Fault = { offline: true } | { offline: false; message: string };

export function createMockPublishing(deps: PublishDeps): MockPublishing {
  const { cycles, drafts } = deps;
  const stepMs = Math.max(20, deps.stepMs);
  const listeners = new Set<{ cb: (s: OutboxState) => void }>();

  // ----- the fake world -----
  const world = {
    offline: false,
    visibility: "public" as "public" | "private",
    issues: demoIssues(),
    nextIssue: 13,
    discord: [] as FakeDiscordPost[],
    comments: [] as { issue: number; text: string }[],
    correctionFiles: [] as { meeting: string; path: string; text: string }[],
    remoteTopics: null as Topic[] | null,
    /** `topics.yaml` cannot be compared (a hook): the plan falls back to the topic names. */
    topicsUnknown: false,
  };
  world.remoteTopics = demoRemoteTopics(cycles.topics("NOMAD"));
  /** Only whether a token is stored, never the token. */
  const tokens = new Set<string>([apiHost(DEFAULT_API)!]);
  /** The old repository's issue cache and the ticks of its issues go when a project moves. */
  const forgetRepoState = (repoId: string) => {
    caches.delete(repoId);
    deps.repoGuard?.forgetTicks(repoId);
  };
  /** Repositories the fake GitHub created for existing projects (names are unique). */
  const projectRepos = new Set<string>();
  /** The fake GitHub device flow: configured or not, the polls left and whether one is running. */
  const deviceFlow = {
    configured: true,
    script: null as GithubDevicePoll[] | null,
    running: false,
  };
  const defaultDeviceScript = (): GithubDevicePoll[] => [
    { state: "pending" },
    { state: "connected", login: "demo-user" },
  ];
  /** Only the masked form of a stored target secret (webhook, bot token, Notion token). */
  const targetSecrets = new Map<string, string>([
    ["cred:discord/nomad", maskWebhook({ host: "discord.com", id: "000000000000000007" })],
  ]);
  const integrations = createMockIntegrations({
    cycles,
    hasSecret: (ref) => targetSecrets.has(ref),
    isOffline: () => world.offline,
  });
  /** Stored Notion page ids by `${meetingId}:${itemId}` (mirrors `external_refs`). */
  const notionRefs = new Map<string, string>();
  /** Stored Discord bot post metadata by `meetingId` (mirrors `external_refs`). */
  const discordPosts = new Map<
    string,
    { channelId: string; threadId: string | null; messageIds: string[]; baseSummary: string }
  >();
  const confirmed = new Set<string>();
  /** Closed issues the mock reports as archived; set by the `archiveIssue` hook only. */
  const archivedIssues = new Set<number>();
  /** The corrections of each meeting, as `work/corrections.json` has them. */
  const corrections = new Map<string, { cycleId: string; list: StoredCorrection[] }>();
  const caches = new Map<string, IssueCache>([
    ["team-cycles", { asOf: "2026-11-12", issues: structuredClone(world.issues) }],
  ]);

  // ----- the outbox -----
  const ops: OutboxOp[] = [];
  const payloads = new Map<number, Payload>();
  const snapshots = new Map<string, Snapshot>();
  const updateSnapshots = new Map<string, Snapshot>();
  const offlineGroups = new Set<OfflineGroup>();
  /** `<meeting>:<proposal>` of topic changes that found the topic in the wanted state. */
  const topicUnchanged = new Set<string>();
  let nextId = 1;
  let timer: ReturnType<typeof setInterval> | null = null;

  const state = (): OutboxState => ({
    ops: structuredClone(ops),
    offline: ops
      .filter((o) => offlineGroups.has(group(o.target)) && o.state === "queued")
      .map((o) => o.target)
      .filter((t, i, all) => all.indexOf(t) === i),
    nowUnixMs: deps.now(),
  });
  const emit = () => listeners.forEach((l) => l.cb(state()));
  const opsOfMeeting = (meetingId: string) => ops.filter((o) => o.meetingId === meetingId);
  const isLocked = (meetingId: string) => opsOfMeeting(meetingId).some(opMarksPublished);
  const isSending = (meetingId: string) => opsOfMeeting(meetingId).some(opLocksDraft);
  const reservedItemIds = (meetingId: string): ReadonlySet<string> => {
    const ids = new Set<string>();
    const orig = snapshots.get(meetingId);
    if (orig) for (const it of orig.draft.items) ids.add(it.id);
    for (const [key, snap] of updateSnapshots) {
      if (key.startsWith(`update:${meetingId}:`)) {
        for (const it of snap.draft.items) ids.add(it.id);
      }
    }
    return ids;
  };

  function pump() {
    if (timer !== null) return;
    timer = setInterval(tick, Math.max(20, stepMs / 2));
  }

  function due(op: OutboxOp, now: number): boolean {
    if (op.state !== "queued") return false;
    if (op.nextAttemptUnixMs !== null && op.nextAttemptUnixMs > now) return false;
    if (offlineGroups.has(group(op.target))) return false;
    if (op.afterId !== null && ops.find((o) => o.id === op.afterId)?.state !== "done") return false;
    // A comment on the issue of an item waits until that issue exists.
    if (op.kind === "comment_correction") {
      const payload = payloads.get(op.id);
      if (payload?.kind === "correction" && payload.correction.item !== null) {
        const made = ops.find(
          (o) => o.meetingId === op.meetingId && o.opKey === `issue:${payload.correction.item}`,
        );
        if (made && (made.state === "queued" || made.state === "running")) return false;
      }
    }
    // A Discord edit after a correction waits for the original Discord post to finish.
    if (
      op.kind === "edit_discord" &&
      ops.some(
        (o) =>
          o.meetingId === op.meetingId &&
          o.kind === "post_discord" &&
          (o.state === "queued" || o.state === "running"),
      )
    )
      return false;
    // The message links the issues, so it waits for the issue operations of its meeting.
    if (
      op.kind === "post_discord" &&
      ops.some(
        (o) =>
          o.meetingId === op.meetingId &&
          o.target === "issues" &&
          (o.state === "queued" || o.state === "running"),
      )
    )
      return false;
    return true;
  }

  function tick() {
    const running = ops.find((o) => o.state === "running");
    if (running) {
      finish(running);
      return;
    }
    const now = deps.now();
    const next = ops.find((o) => due(o, now));
    if (next) {
      next.state = "running";
      next.updatedUnixMs = now;
      emit();
      return;
    }
    if (!ops.some((o) => o.state === "queued")) {
      if (timer !== null) clearInterval(timer);
      timer = null;
    }
  }

  function settle(op: OutboxOp, patch: Partial<OutboxOp>) {
    Object.assign(op, patch, { updatedUnixMs: deps.now() });
    emit();
  }

  function finish(op: OutboxOp) {
    try {
      const result = perform(op);
      offlineGroups.delete(group(op.target));
      settle(op, { state: "done", result, lastError: null, nextAttemptUnixMs: null });
    } catch (e) {
      const fault = e as Fault;
      if (fault.offline) {
        offlineGroups.add(group(op.target));
        const attempts = op.attempts + 1;
        const wait = Math.min(BACKOFF_MS * 2 ** (attempts - 1), BACKOFF_MAX_MS);
        settle(op, {
          state: "queued",
          attempts,
          lastError: `Could not reach ${offlineHost(group(op.target))}: the network is offline.`,
          nextAttemptUnixMs: deps.now() + wait,
        });
      } else {
        settle(op, {
          state: "failed",
          attempts: op.attempts + 1,
          lastError: fault.message,
          nextAttemptUnixMs: null,
        });
      }
    }
  }

  drafts.onStatusDecision((meetingId, proposalId, decision) => {
    for (const o of opsOfMeeting(meetingId)) {
      const p = payloads.get(o.id);
      const approved = decision === "approved";
      if (p?.kind === "status" && p.proposalId === proposalId) {
        const stale =
          o.state === "queued" || (o.state === "failed" && o.opKey.startsWith("status-update:"));
        if (stale && !p.reverse !== approved)
          settle(o, { state: "cancelled", nextAttemptUnixMs: null });
      } else if (p?.kind === "report-update" && (o.state === "queued" || o.state === "failed")) {
        // A waiting commit loses the topic change the decision no longer asks for.
        const topics = p.topics?.filter(
          (t) => t.proposalId !== proposalId || !t.reverse === approved,
        );
        payloads.set(o.id, { ...p, topics });
      } else if (p?.kind === "commit" && o.state === "queued" && o.attempts === 0 && !approved) {
        const frozen = snapshots
          .get(meetingId)
          ?.draft.statusProposals?.find((s) => s.id === proposalId && !s.target.startsWith("#"));
        if (frozen) frozen.decision = "proposed";
      }
    }
  });

  // ----- what the fake servers do -----
  const refuse = (message: string): never => {
    throw { offline: false, message } satisfies Fault;
  };
  const unreachable = (): never => {
    throw { offline: true } satisfies Fault;
  };

  function perform(op: OutboxOp): OpResult {
    if (world.offline) return unreachable();
    const payload = payloads.get(op.id)!;
    const snap = snapshots.get(op.meetingId)!;
    switch (payload.kind) {
      case "commit":
        return commit(op, snap);
      case "issue":
        return createIssue(op, snap, payload);
      case "status":
        return setIssueState(snap, payload);
      case "notion":
        return exportNotion(op, snap, payload);
      case "discord":
        return payload.bot !== null
          ? postBot(op, snap, payload.bot)
          : post(op, snap, payload.reference);
      case "discord-update":
        return postDiscordUpdate(op, snap, payload);
      case "report-update":
        return reportUpdateFile(op, snap, payload);
      case "correction":
        if (op.kind === "commit_correction") return correctionFile(op, snap, payload);
        if (op.kind === "edit_discord") return correctionDiscordEdit(op, snap, payload);
        return correctionComment(op, snap, payload);
    }
  }

  const reportUrl = (snap: Snapshot, folder: string) =>
    `${webBase(snap.api)}/${snap.github}/blob/main/${folder}/report.md`;

  function commit(op: OutboxOp, snap: Snapshot): OpResult {
    const repo = cycles.repoOf(snap.cycleId);
    // Folder: `<path>/<cycle>/<date>`, then `-2`, `-3` when a commit has it already.
    const taken = new Set(
      ops
        .filter((o) => o.kind === "commit_meeting" && o.state === "done" && o.id !== op.id)
        .map((o) => o.result?.folder),
    );
    const path = cycles.cycle(snap.cycleId)?.targets.github?.path ?? "meetings";
    const base = `${path}/${snap.cycleId}/${snap.draft.date}`;
    let folder = base;
    for (let n = 2; taken.has(folder); n += 1) folder = `${base}-${n}`;
    for (const p of snap.draft.statusProposals ?? []) {
      const wanted = p.status === "done" ? "closed" : "open";
      if (
        p.decision === "approved" &&
        cycles.topics(snap.cycleId).some((t) => t.id === p.target && t.status === wanted)
      )
        topicUnchanged.add(`${op.meetingId}:${p.id}`);
    }
    const merge = mergeTopics(snap);
    cycles.setTopics(snap.cycleId, merge.topics);
    const pushed = repo.remote !== null;
    return {
      folder,
      commit: fakeSha(`${op.meetingId}:${folder}`),
      branch: "main",
      pushed,
      already_published: false,
      local: "updated",
      local_note: null,
      report_url: pushed && snap.github ? reportUrl(snap, folder) : null,
      topics: merge.summary,
    };
  }

  /**
   * The `topics.yaml` merge: last write wins per topic. Topics this meeting added or changed
   * replace the remote's; a topic the remote also changed since the last pull is a conflict
   * (ours is kept, both versions are reported). Topics only the remote touched are kept. Pure:
   * nothing is written, so the plan can show it before the commit does it.
   */
  function topicsMerge(draft: Draft, cycleId: string) {
    const local = cycles.topics(cycleId);
    const remote = world.remoteTopics ?? local;
    const ours = new Map<string, Topic>();
    for (const item of draft.items) {
      if (item.type === "topic" && item.relatesTo === null)
        ours.set(`${draft.meetingId}-${item.id}`, {
          id: `${draft.meetingId}-${item.id}`,
          text: item.text,
          status: "open",
          openedIn: draft.date,
        });
    }
    for (const p of draft.statusProposals ?? []) {
      if (p.decision !== "approved" || p.target.startsWith("#")) continue;
      const base = local.find((t) => t.id === p.target);
      // A topic already in that state keeps who closed it.
      if (!base || base.status === (p.status === "done" ? "closed" : "open")) continue;
      const rest: Topic = { ...base };
      delete rest.closedIn;
      ours.set(p.target, {
        ...rest,
        status: p.status === "done" ? "closed" : "open",
        ...(p.status === "done" ? { closedIn: draft.date } : {}),
      });
    }
    const conflicts: TopicConflictDetail[] = [];
    const merged = remote.map((t) => {
      const mine = ours.get(t.id);
      if (!mine) return t;
      const before = local.find((x) => x.id === t.id);
      if (before && JSON.stringify(before) !== JSON.stringify(t))
        conflicts.push({
          id: t.id,
          theirs: { text: t.text, status: t.status },
          ours: { text: mine.text, status: mine.status },
        });
      return mine;
    });
    const added: Topic[] = [];
    for (const [id, t] of ours) {
      if (!remote.some((x) => x.id === id)) {
        merged.push(t);
        added.push(t);
      }
    }
    const changed = merged.filter((t) => {
      const r = remote.find((x) => x.id === t.id);
      return r !== undefined && JSON.stringify(r) !== JSON.stringify(t);
    });
    return { remote, merged, conflicts, added, changed };
  }

  function mergeTopics(snap: Snapshot): {
    topics: Topic[];
    summary: NonNullable<OpResult["topics"]>;
  } {
    const m = topicsMerge(snap.draft, snap.cycleId);
    // What the colleague had is now in the local clone too, and the remote has our change.
    world.remoteTopics = structuredClone(m.merged);
    return {
      topics: m.merged,
      summary: {
        added: m.added.length,
        changed: m.changed.length,
        removed: 0,
        conflicts: m.conflicts.map((c) => c.id),
        conflict_details: m.conflicts,
      },
    };
  }

  /** `topics.yaml` before and after for the plan, per topic. */
  function topicsPlan(draft: Draft, cycleId: string, remote: boolean): TopicsPlan {
    const m = topicsMerge(draft, cycleId);
    const view = (t: Topic): PlannedTopicView => ({
      text: t.text,
      status: t.status,
      openedIn: t.openedIn,
      closedIn: t.closedIn ?? null,
    });
    const overrides = (id: string) => m.conflicts.some((c) => c.id === id);
    const changes: TopicDelta[] = [
      ...m.added.map((t): TopicDelta => ({
        id: t.id,
        change: "added",
        before: null,
        after: view(t),
        overridesRemote: overrides(t.id),
      })),
      ...m.changed.map((t): TopicDelta => ({
        id: t.id,
        change: "changed",
        before: view(m.remote.find((x) => x.id === t.id)!),
        after: view(t),
        overridesRemote: overrides(t.id),
      })),
    ];
    return {
      againstRemote: remote,
      changes,
      unchanged: m.merged.length - m.added.length - m.changed.length,
    };
  }

  function createIssue(
    op: OutboxOp,
    snap: Snapshot,
    p: Extract<Payload, { kind: "issue" }>,
  ): OpResult {
    if (!tokens.has(apiHost(snap.api ?? DEFAULT_API) ?? ""))
      return refuse(
        `No GitHub token is stored for ${apiHost(snap.api ?? DEFAULT_API)}: add it in the publishing settings, then retry.`,
      );
    // The marker scan: an issue made from this item exists already (retry or update in place).
    const existing = world.issues.find((i) => i.meeting === op.meetingId && i.item === p.itemId);
    if (existing) {
      if (p.snapshot || op.opKey.startsWith("issue-update:")) {
        existing.title = p.title;
        existing.assignee = p.assignee;
        existing.due = p.due;
        existing.details = p.details ?? null;
      }
      return { number: existing.number, url: issueUrl(snap.github!, existing.number, snap.api) };
    }
    const issue: FakeIssue = {
      number: world.nextIssue++,
      title: p.title,
      assignee: p.assignee,
      state: "open",
      meeting: op.meetingId,
      item: p.itemId,
      due: p.due,
      details: p.details ?? null,
    };
    world.issues.push(issue);
    return { number: issue.number, url: issueUrl(snap.github!, issue.number, snap.api) };
  }

  function setIssueState(snap: Snapshot, p: Extract<Payload, { kind: "status" }>): OpResult {
    if (!tokens.has(apiHost(snap.api ?? DEFAULT_API) ?? ""))
      return refuse(
        `No GitHub token is stored for ${apiHost(snap.api ?? DEFAULT_API)}: add it in the publishing settings, then retry.`,
      );
    const issue = world.issues.find((i) => i.number === p.number);
    if (!issue) return refuse(`Issue #${p.number} was not found in ${snap.github}.`);
    const wanted = p.open ? "open" : "closed";
    const changed = issue.state !== wanted;
    issue.state = wanted;
    if (changed && p.reverse)
      world.comments.push({
        issue: issue.number,
        text: `The approval of this change was withdrawn after the meeting of ${snap.draft.date}.`,
      });
    return { number: issue.number, url: issueUrl(snap.github!, issue.number, snap.api), changed };
  }

  function exportNotion(
    op: OutboxOp,
    snap: Snapshot,
    p: Extract<Payload, { kind: "notion" }>,
  ): OpResult {
    const notion = cycles.cycle(snap.cycleId)?.targets.notion;
    if (!notion)
      return refuse(
        "This project has no Notion target: add one in the project settings, then retry.",
      );
    const commitOp = ops.find(
      (o) => o.meetingId === op.meetingId && o.kind === "commit_meeting" && o.state === "done",
    );
    const task: NotionTask = {
      ...p.task,
      meetingUrl: commitOp?.result?.report_url ?? p.task.meetingUrl,
    };
    const refKey = `${op.meetingId}:${p.itemId}`;
    const known = notionRefs.get(refKey) ?? null;
    const res = integrations.notion.export(notion, task, known);
    if ("error" in res) return refuse(res.error);
    notionRefs.set(refKey, res.pageId);
    return {
      page_id: res.pageId,
      url: res.outcome === "removed" ? undefined : res.url,
      created: res.outcome === "created",
      updated: res.outcome === "updated",
      removed: res.outcome === "removed",
      duplicates: res.duplicates,
    };
  }

  function post(op: OutboxOp, snap: Snapshot, reference: string): OpResult {
    if (!targetSecrets.has(reference))
      return refuse(
        "No Discord webhook is stored for this project: add it in the publishing settings.",
      );
    const links = ops
      .filter(
        (o) => o.meetingId === op.meetingId && o.kind === "create_issue" && o.state === "done",
      )
      .map((o) => `#${o.result?.number}`);
    const commitOp = ops.find(
      (o) => o.meetingId === op.meetingId && o.kind === "commit_meeting" && o.state === "done",
    );
    const lines = [snap.chat.trimEnd()];
    if (commitOp?.result?.report_url) lines.push("", `Full report: ${commitOp.result.report_url}`);
    if (links.length > 0) lines.push(`Issues: ${links.join(", ")}`);
    world.discord.push({ reference, content: lines.join("\n") });
    return { sent_chunks: 1 };
  }

  function postBot(op: OutboxOp, snap: Snapshot, bot: DiscordBotTarget): OpResult {
    const refused = integrations.bot.refusal(bot);
    if (refused) return refuse(refused);
    const links = ops
      .filter(
        (o) => o.meetingId === op.meetingId && o.kind === "create_issue" && o.state === "done",
      )
      .map((o) => `#${o.result?.number}`);
    const commitOp = ops.find(
      (o) => o.meetingId === op.meetingId && o.kind === "commit_meeting" && o.state === "done",
    );
    const summaryLines = [snap.chat.trimEnd()];
    if (commitOp?.result?.report_url)
      summaryLines.push("", `Full report: ${commitOp.result.report_url}`);
    if (!bot.thread && links.length > 0) summaryLines.push(`Issues: ${links.join(", ")}`);
    const baseSummary = summaryLines.join("\n");
    const first = integrations.bot.post(bot.channel, baseSummary, null);
    const messageIds = [first.id];
    let threadId: string | null = null;
    if (bot.thread) {
      const title = `Meeting ${snap.draft.cycle} ${snap.draft.date}`;
      const thread = integrations.bot.openThread(bot.channel, first.id, title);
      threadId = thread.id;
      const details: string[] = [];
      if (links.length > 0) details.push(`Issues: ${links.join(", ")}`);
      if (snap.screenshots > 0)
        details.push(
          snap.screenshots === 1
            ? "1 screenshot attached."
            : `${snap.screenshots} screenshots attached.`,
        );
      if (details.length > 0) {
        const follow = integrations.bot.post(bot.channel, details.join("\n"), threadId);
        messageIds.push(follow.id);
      }
    }
    discordPosts.set(op.meetingId, {
      channelId: bot.channel,
      threadId,
      messageIds,
      baseSummary,
    });
    return {
      sent_chunks: messageIds.length,
      channel_id: bot.channel,
      thread_id: threadId,
      message_ids: messageIds,
    };
  }

  function correctionDiscordEdit(
    op: OutboxOp,
    snap: Snapshot,
    p: Extract<Payload, { kind: "correction" }>,
  ): OpResult {
    const bot = cycles.cycle(snap.cycleId)?.targets.discord?.bot;
    if (!bot)
      return { edited: false, replied: false, skipped: "Discord is not configured in bot mode" };
    const stored = discordPosts.get(op.meetingId);
    if (!stored || stored.messageIds.length === 0)
      return {
        edited: false,
        replied: false,
        skipped: "no Discord post is recorded for this meeting",
      };
    const refused = integrations.bot.refusal(bot);
    if (refused) return refuse(refused);
    const all = corrections.get(op.meetingId)?.list ?? [p.correction];
    const notes = all.map((c) => `- (${c.date}) ${c.text}`).join("\n");
    const updated = `${stored.baseSummary}\n\nCorrections:\n${notes}`;
    const ok = integrations.bot.edit(stored.messageIds[0], updated);
    if (!ok)
      return {
        edited: false,
        replied: false,
        skipped: "the Discord message was deleted",
      };
    if (stored.threadId) {
      const reply = `Correction (${p.correction.date}): ${p.correction.text}`;
      integrations.bot.post(stored.channelId, reply, stored.threadId);
      return { edited: true, replied: true, thread_id: stored.threadId };
    }
    return { edited: true, replied: false };
  }

  /** Defuses `<@` mentions and `@everyone` / `@here` in untrusted text (zero-width space). */
  function defuseDiscordText(text: string): string {
    return text.replace(/<@/g, "<\u200b@").replace(/@(everyone|here)/gi, "@\u200b$1");
  }

  /** Reduces relative or empty Markdown links `[label](target)` to their label. */
  function dropRelativeLinks(text: string): string {
    return text.replace(/\[([^\][\n]*)\]\(([^()\n]*)\)/g, (whole, label: string, target: string) =>
      /^https?:\/\//i.test(target.trim()) ? whole : label,
    );
  }

  /** Untrusted title, summary or date as one plain line (mirrors `safe_inline` in Rust). */
  function safeInline(text: string): string {
    const oneLine = text.trim().replace(/\s+/g, " ");
    return defuseDiscordText(dropRelativeLinks(oneLine).replace(/\*\*/g, ""));
  }

  function formatDiscordTaskBullet(
    item: DraftItem,
    participants: {
      id: string;
      name: string;
      discord?: { userId?: string | null; roleId?: string | null } | null;
    }[],
  ): string {
    const text = defuseDiscordText(item.text.trim().replace(/\s+/g, " "));
    const meta: string[] = [];
    if (item.assignEveryone) {
      meta.push("Everyone");
    } else {
      const ids =
        item.assignees && item.assignees.length > 0
          ? item.assignees
          : item.assignee
            ? [item.assignee]
            : [];
      const labels: string[] = ids.map((id) => {
        const person = participants.find((p) => p.id === id);
        if (person?.discord?.userId) return `<@${person.discord.userId}>`;
        if (person?.discord?.roleId) return `<@&${person.discord.roleId}>`;
        return `@${person?.name ?? id}`;
      });
      if (item.assigneeName?.trim()) labels.push(`@${item.assigneeName.trim()}`);
      if (labels.length > 0) meta.push(labels.join(", "));
    }
    if (item.due) meta.push(`due ${item.due}`);
    const line = meta.length > 0 ? `- ${text} (${meta.join(", ")})` : `- ${text}`;
    return dropRelativeLinks(line).replace(/@(everyone|here)/gi, "@\u200b$1");
  }

  function renderDiscordUpdateChangelog(
    meetingId: string,
    baselineDraft: Draft,
    currentDraft: Draft,
    participants: {
      id: string;
      name: string;
      discord?: { userId?: string | null; roleId?: string | null } | null;
    }[],
    title: string,
    meetingLine: string,
    reportChanged: boolean,
    reportLink: string | null,
  ): string {
    const pl = currentDraft.language === "pl";
    const issueByItem = new Map<string, { number: number; url: string }>();
    for (const o of ops) {
      if (o.meetingId !== meetingId || o.kind !== "create_issue" || o.state !== "done") continue;
      const pload = payloads.get(o.id);
      if (pload?.kind !== "issue") continue;
      const num = o.result?.number;
      const url = o.result?.url;
      if (typeof num === "number" && typeof url === "string") {
        issueByItem.set(pload.itemId, { number: num, url });
      }
    }
    const formatIssue = (ref: { number: number; url: string }) =>
      /^https?:\/\//.test(ref.url.trim())
        ? `[#${ref.number}](${ref.url.trim()})`
        : `#${ref.number}`;

    const baseTasks = new Map(
      baselineDraft.items.filter((i) => i.type === "task").map((i) => [i.id, i]),
    );
    const currTasks = new Map(
      currentDraft.items.filter((i) => i.type === "task").map((i) => [i.id, i]),
    );
    const added: DraftItem[] = [];
    const updated: DraftItem[] = [];
    for (const item of currentDraft.items.filter((i) => i.type === "task")) {
      const prev = baseTasks.get(item.id);
      if (!prev) added.push(item);
      else if (itemSignature(prev) !== itemSignature(item)) updated.push(item);
    }
    const removed: DraftItem[] = baselineDraft.items.filter(
      (i) => i.type === "task" && !currTasks.has(i.id),
    );

    const sections: string[] = [`**${safeInline(title)}**\n${safeInline(meetingLine)}`];

    if (added.length > 0) {
      const lines = [pl ? "**Dodane zadania**" : "**Added tasks**"];
      for (const item of added) {
        let line = formatDiscordTaskBullet(item, participants);
        const ref = issueByItem.get(item.id);
        if (ref) line += ` ${formatIssue(ref)}`;
        lines.push(line);
      }
      sections.push(lines.join("\n"));
    }

    if (updated.length > 0) {
      const lines = [pl ? "**Zaktualizowane zadania**" : "**Updated tasks**"];
      for (const item of updated) {
        let line = formatDiscordTaskBullet(item, participants);
        const ref = issueByItem.get(item.id);
        if (ref) line += ` ${formatIssue(ref)}`;
        lines.push(line);
      }
      sections.push(lines.join("\n"));
    }

    if (removed.length > 0) {
      const lines = [pl ? "**Usunięte zadania**" : "**Removed tasks**"];
      for (const item of removed) {
        let line = formatDiscordTaskBullet(item, participants);
        const ref = issueByItem.get(item.id);
        if (ref) {
          const link = formatIssue(ref);
          line += pl
            ? ` (zgłoszenie ${link} pozostaje otwarte na GitHubie)`
            : ` (issue ${link} stays open on GitHub)`;
        }
        lines.push(line);
      }
      sections.push(lines.join("\n"));
    }

    const otherLines: string[] = [];
    const nonTaskSig = (d: Draft) =>
      JSON.stringify(d.items.filter((i) => i.type !== "task").map((i) => [i.id, itemSignature(i)]));
    const otherChanged =
      baselineDraft.date !== currentDraft.date ||
      baselineDraft.summary !== currentDraft.summary ||
      JSON.stringify(baselineDraft.sections) !== JSON.stringify(currentDraft.sections) ||
      baselineDraft.mode !== currentDraft.mode ||
      nonTaskSig(baselineDraft) !== nonTaskSig(currentDraft);
    if (baselineDraft.date !== currentDraft.date) {
      otherLines.push(
        pl
          ? `- Zmieniono datę: ${safeInline(baselineDraft.date)} -> ${safeInline(currentDraft.date)}`
          : `- Date changed: ${safeInline(baselineDraft.date)} -> ${safeInline(currentDraft.date)}`,
      );
    }
    if (baselineDraft.summary !== currentDraft.summary) {
      const s = currentDraft.summary.trim();
      if (!s) {
        otherLines.push(pl ? "- Usunięto podsumowanie" : "- Summary cleared");
      } else {
        const safe = safeInline(s);
        otherLines.push(pl ? `- Podsumowanie: ${safe}` : `- Summary: ${safe}`);
      }
    }
    const nonTaskTypes: [DraftItem["type"], string, string][] = [
      ["decision", "Decisions updated", "Zaktualizowano decyzje"],
      ["topic", "Open topics updated", "Zaktualizowano otwarte tematy"],
      ["note", "Notes updated", "Zaktualizowano notatki"],
      ["idea", "Ideas updated", "Zaktualizowano pomysły"],
      ["budget", "Budgets updated", "Zaktualizowano budżety"],
    ];
    for (const [kind, enLabel, plLabel] of nonTaskTypes) {
      const b = baselineDraft.items
        .filter((i) => i.type === kind)
        .map((i) => `${i.id}:${itemSignature(i)}`);
      const c = currentDraft.items
        .filter((i) => i.type === kind)
        .map((i) => `${i.id}:${itemSignature(i)}`);
      if (JSON.stringify(b) !== JSON.stringify(c)) {
        otherLines.push(`- ${pl ? plLabel : enLabel}`);
      }
    }
    if (
      JSON.stringify(baselineDraft.sections) !== JSON.stringify(currentDraft.sections) ||
      baselineDraft.mode !== currentDraft.mode
    ) {
      otherLines.push(pl ? "- Zaktualizowano sekcje" : "- Sections updated");
    }
    if (otherChanged && otherLines.length === 0) {
      // Only the order of the items, or who or when of a note, changed.
      otherLines.push(
        pl ? "- Zmieniono kolejność lub szczegóły pozycji" : "- Items reordered or edited",
      );
    }
    const reportLine = pl ? "Zaktualizowano treść raportu" : "Report text updated";
    // A report edit alone is a sentence of its own; next to other changes it is a bullet.
    const reportAlone = reportChanged && otherLines.length === 0 && sections.length === 1;
    if (reportChanged && !reportAlone) otherLines.push(`- ${reportLine}`);
    if (otherLines.length > 0) {
      sections.push([pl ? "**Inne zmiany**" : "**Other changes**", ...otherLines].join("\n"));
    }

    if (sections.length === 1) {
      sections.push(
        reportAlone
          ? `${reportLine}.`
          : pl
            ? "Spotkanie zostało zaktualizowane."
            : "Meeting updated.",
      );
    }

    if (reportLink && /^https?:\/\//.test(reportLink.trim())) {
      const label = pl ? "Zaktualizowany raport" : "Updated report";
      sections.push(`[${label}](${reportLink.trim()})`);
    }

    return sections.join("\n\n");
  }

  function postDiscordUpdate(
    op: OutboxOp,
    snap: Snapshot,
    p: Extract<Payload, { kind: "discord-update" }>,
  ): OpResult {
    const updateSnap = updateSnapshots.get(p.snapshot) ?? snap;
    const baselineSnap =
      p.baselineSnapshot === undefined
        ? null
        : p.baselineSnapshot === null
          ? snap
          : (updateSnapshots.get(p.baselineSnapshot) ?? null);
    const reportUpdateOp = ops.find(
      (o) =>
        o.meetingId === op.meetingId && o.opKey === `report-update:${p.seq}` && o.state === "done",
    );
    const commitOp = ops.find(
      (o) => o.meetingId === op.meetingId && o.kind === "commit_meeting" && o.state === "done",
    );
    const link = reportUpdateOp?.result?.url ?? commitOp?.result?.report_url ?? null;
    const participants = cycles.cycle(snap.cycleId)?.participants ?? [];
    let content: string;
    if (baselineSnap) {
      content = renderDiscordUpdateChangelog(
        op.meetingId,
        baselineSnap.draft,
        updateSnap.draft,
        participants,
        p.title,
        p.meetingLine,
        Boolean(p.reportChanged),
        link,
      );
    } else {
      const lines = [`**${p.title}**`, p.meetingLine, "", updateSnap.chat.trimEnd()];
      if (link) {
        const label =
          updateSnap.draft.language === "pl" ? "Zaktualizowany raport" : "Updated report";
        lines.push("", `[${label}](${link})`);
      }
      content = lines.join("\n");
    }
    if (p.bot !== null) {
      const refused = integrations.bot.refusal(p.bot);
      if (refused) return refuse(refused);
      const stored = discordPosts.get(op.meetingId);
      const channelId = stored?.channelId ?? p.bot.channel;
      const threadId = stored?.threadId ?? null;
      const posted = integrations.bot.post(channelId, content, threadId);
      let edited = false;
      let deleted = false;
      if (p.bot.editOnCorrection && stored && stored.messageIds.length > 0) {
        const summaryLines = [updateSnap.chat.trimEnd()];
        if (link) summaryLines.push("", `Full report: ${link}`);
        const ok = integrations.bot.edit(stored.messageIds[0], summaryLines.join("\n"));
        if (ok) edited = true;
        else deleted = true;
      }
      return {
        sent_chunks: 1,
        messages: 1,
        dest: threadId ?? channelId,
        thread_id: threadId,
        edited,
        deleted,
        message_ids: [posted.id],
      };
    }
    if (!targetSecrets.has(p.reference))
      return refuse(
        "No Discord webhook is stored for this project: add it in the publishing settings.",
      );
    world.discord.push({ reference: p.reference, content });
    return { sent_chunks: 1, messages: 1 };
  }

  function correctionFile(
    op: OutboxOp,
    snap: Snapshot,
    p: Extract<Payload, { kind: "correction" }>,
  ): OpResult {
    const commitOp = ops.find(
      (o) => o.meetingId === op.meetingId && o.kind === "commit_meeting" && o.state === "done",
    );
    const folder = commitOp?.result?.folder;
    if (!folder)
      return refuse("The meeting is not in the repository yet: publish it first, then retry.");
    const done = ops.filter(
      (o) =>
        o.meetingId === op.meetingId &&
        o.kind === "commit_correction" &&
        !o.opKey.startsWith("report-update:") &&
        o.state === "done" &&
        o.id !== op.id,
    ).length;
    const file = done === 0 ? "corrections.md" : `corrections-${done + 1}.md`;
    const path = `${folder}/${file}`;
    world.correctionFiles.push({ meeting: op.meetingId, path, text: p.correction.text });
    const pushed = cycles.repoOf(snap.cycleId).remote !== null;
    return {
      file,
      path,
      commit: fakeSha(`${op.meetingId}:${path}`),
      branch: "main",
      pushed,
      already_published: false,
      local: "updated",
      local_note: null,
      url:
        pushed && snap.github ? `${webBase(snap.api)}/${snap.github}/blob/main/${path}` : undefined,
    };
  }

  function reportUpdateFile(
    op: OutboxOp,
    snap: Snapshot,
    p: Extract<Payload, { kind: "report-update" }>,
  ): OpResult {
    const commitOp = ops.find(
      (o) => o.meetingId === op.meetingId && o.kind === "commit_meeting" && o.state === "done",
    );
    const folder = commitOp?.result?.folder;
    if (!folder)
      return refuse("The meeting is not in the repository yet: publish it first, then retry.");
    const writeReport = p.writeReport !== false;
    const file = !writeReport
      ? "meeting.json"
      : p.seq === 1
        ? "report-update.md"
        : `report-update-${p.seq}.md`;
    const path = `${folder}/${file}`;
    if (writeReport) world.correctionFiles.push({ meeting: op.meetingId, path, text: p.markdown });
    if (p.topics?.length) {
      const published = snapshots.get(op.meetingId)!.draft.date;
      const topics = cycles.topics(snap.cycleId).map((t): Topic => {
        const change = p.topics!.find((c) => c.target === t.id);
        if (!change) return t;
        const open = change.reverse === (change.status === "done");
        if (!change.reverse) {
          const key = `${op.meetingId}:${change.proposalId}`;
          if ((t.status === "open") === open) {
            topicUnchanged.add(key);
            return t;
          }
          topicUnchanged.delete(key);
        }
        // A topic is reopened only when this meeting is still the one that closed it.
        if (open && change.reverse && t.closedIn !== published) return t;
        const rest: Topic = { ...t };
        delete rest.closedIn;
        return open
          ? { ...rest, status: "open" }
          : { ...rest, status: "closed", closedIn: published };
      });
      cycles.setTopics(snap.cycleId, topics);
      world.remoteTopics = structuredClone(topics);
      deps.onCyclesChanged?.();
    }
    const pushed = cycles.repoOf(snap.cycleId).remote !== null;
    return {
      file,
      path,
      commit: fakeSha(`${op.meetingId}:${path}`),
      branch: "main",
      pushed,
      already_published: false,
      local: "updated",
      local_note: null,
      url:
        pushed && snap.github ? `${webBase(snap.api)}/${snap.github}/blob/main/${path}` : undefined,
      // An update without a snapshot (the report only) does not touch `meeting.json`.
      ...(p.snapshot ? { meeting_json: "updated" as const } : {}),
    };
  }

  function correctionComment(
    op: OutboxOp,
    snap: Snapshot,
    p: Extract<Payload, { kind: "correction" }>,
  ): OpResult {
    if (!tokens.has(apiHost(snap.api ?? DEFAULT_API) ?? ""))
      return refuse(
        `No GitHub token is stored for ${apiHost(snap.api ?? DEFAULT_API)}: add it in the publishing settings, then retry.`,
      );
    let number: number | null = p.correction.issue ? Number(p.correction.issue.slice(1)) : null;
    if (number === null && p.correction.item !== null) {
      const made = ops.find(
        (o) =>
          o.meetingId === op.meetingId &&
          o.opKey === `issue:${p.correction.item}` &&
          o.state === "done",
      );
      number = made?.result?.number ?? null;
    }
    if (number === null) return { skipped: "no issue was made for this item" };
    const issue = world.issues.find((i) => i.number === number);
    if (!issue) return refuse(`Issue #${number} was not found in ${snap.github}.`);
    const marker = `correction ${op.meetingId} ${p.correction.id}`;
    const already = world.comments.some((c) => c.issue === number && c.text.includes(marker));
    if (!already) world.comments.push({ issue: number, text: `${p.correction.text}\n${marker}` });
    return { number, commented: !already };
  }

  // ----- the issues as the clone knows them -----
  function refreshIssues(repoId: string) {
    if (world.offline) return;
    const repo = cycles.listRepos().find((r) => r.id === repoId);
    if (!repo?.githubRepo) return;
    caches.set(repoId, { asOf: MOCK_TODAY, issues: structuredClone(world.issues) });
  }

  const taskOf = (i: FakeIssue, repo: string, api: string | null): CycleTask => ({
    number: i.number,
    title: i.title,
    assignee: i.assignee,
    url: issueUrl(repo, i.number, api),
    meeting: i.meeting,
    archived: i.state === "closed" && archivedIssues.has(i.number),
  });

  // ----- planning -----
  /** A remote or a linked GitHub repository: without one nothing can go to GitHub. */
  const isGithubConfigured = (cycleId: string) => {
    const info = repoInfo(cycleId);
    return Boolean(info.repo.remote || info.github);
  };
  const targetViews = (cycleId: string): PublishTargetView[] => {
    const cycle = cycles.cycle(cycleId);
    const githubConfigured = isGithubConfigured(cycleId);
    const discordConfigured = isDiscordConfigured(
      cycle?.targets.discord,
      targetSecrets.has(cycle?.targets.discord?.webhook?.trim() ?? ""),
    );
    const notionConfigured = Boolean(cycle?.targets.notion?.database?.trim());
    const global = cycles.globalPublishRules();
    const github = resolvePublishRule(cycle?.targets.github?.publish, global.github);
    const discord = cycle?.targets.discord
      ? resolvePublishRule(cycle.targets.discord.publish, global.discord)
      : null;
    const notion = cycle?.targets.notion
      ? resolvePublishRule(cycle.targets.notion.publish, global.notion)
      : null;
    return [
      {
        target: "github",
        mode: github.mode,
        source: github.source,
        global: global.github,
        available: githubConfigured && github.mode !== "off",
        configured: githubConfigured,
      },
      {
        target: "discord",
        mode: discord?.mode ?? null,
        source: discord?.source ?? "global",
        global: global.discord,
        available: discordConfigured && discord !== null && discord.mode !== "off",
        configured: discordConfigured,
      },
      {
        target: "notion",
        mode: notion?.mode ?? null,
        source: notion?.source ?? "global",
        global: global.notion,
        available: notionConfigured && notion !== null && notion.mode !== "off",
        configured: notionConfigured,
      },
    ];
  };

  const parseTargets = (names: string[]): PublishTargetName[] => {
    const out: PublishTargetName[] = [];
    for (const n of names) {
      if (n !== "github" && n !== "discord" && n !== "notion")
        fail("invalid", `${n} is not a target (github, discord or notion)`);
      if (!out.includes(n)) out.push(n);
    }
    return out;
  };

  function repoInfo(cycleId: string) {
    const repo = cycles.repoOf(cycleId);
    const github = repo.githubRepo ?? null;
    const api = repo.githubApi ?? null;
    const key = github
      ? `${apiHost(api ?? DEFAULT_API) === "api.github.com" ? "github.com" : apiHost(api ?? DEFAULT_API)}/${github}`
      : null;
    const isConfirmed = key !== null && confirmed.has(key);
    // Offline and unconfirmed, the visibility cannot be read.
    const visibility: RepoVisibility = !repo.remote
      ? "private"
      : !github || (world.offline && !isConfirmed)
        ? "unknown"
        : world.visibility;
    return { repo, github, api, key, confirmed: isConfirmed, visibility };
  }

  /** Approvals of projects that publish nowhere: when, and what was approved. */
  const approvals = new Map<string, { at: number; content: string }>();
  const approvalContent = (view: DraftView) => JSON.stringify([view.draft, view.reportMarkdown]);

  function localApproval(meetingId: string, view: DraftView): LocalApproval | null {
    const cycleId = view.draft.cycle;
    const publishes = !isInboxCycle(cycleId) && targetViews(cycleId).some((t) => t.available);
    if (publishes || opsOfMeeting(meetingId).some((o) => o.state !== "cancelled")) return null;
    const approved = approvals.get(meetingId);
    return {
      approvedUnixMs: approved?.at ?? null,
      changed: approved !== undefined && approved.content !== approvalContent(view),
      folder: deps.localFolder?.(cycleId).trim() || null,
      disconnected: targetViews(cycleId)
        .filter(
          (t) =>
            !isInboxCycle(cycleId) &&
            !t.configured &&
            t.mode !== "off" &&
            cycles.cycle(cycleId)?.targets[t.target],
        )
        .map((t) => t.target),
    };
  }

  async function approveMeeting(meetingId: string): Promise<ApproveResult> {
    const view = await drafts.methods.getDraft(meetingId);
    if (view.hasNewDraft)
      fail(
        "new_draft_pending",
        "A newer draft waits for a decision: accept it or keep yours, then publish.",
      );
    const approval = localApproval(meetingId, view);
    if (!approval)
      fail("publishes", "this project publishes its meetings: publish the meeting instead");
    approvals.set(meetingId, { at: deps.now(), content: approvalContent(view) });
    return {
      plan: await plan(meetingId),
      copiedTo: approval!.folder ? `${approval!.folder}\\approved\\${meetingId}` : null,
      folderProblem: null,
    };
  }

  async function plan(meetingId: string, names: string[] = []): Promise<PublishPlan> {
    const view: DraftView = await drafts.methods.getDraft(meetingId);
    const draft = view.draft;
    const cycleId = draft.cycle;
    const info = repoInfo(cycleId);
    const cycle = cycles.cycle(cycleId);
    const targets = targetViews(cycleId);
    const wanted =
      names.length === 0
        ? (["github", "discord", "notion"] as PublishTargetName[])
        : parseTargets(names);
    const allowed = (t: PublishTargetName) =>
      wanted.includes(t) && targets.find((x) => x.target === t)!.available;
    const issuesOn = cycle?.targets.github?.issues !== false;
    const notes: string[] = [];
    const blocks: PlanBlock[] = [];
    const summary: PlanSummary = {
      commit: false,
      pushes: false,
      files: [],
      issues: [],
      statuses: [],
      topicsAdded: [],
      topicsSet: [],
      discord: false,
      discordMode: null,
      discordThread: false,
      notion: [],
      proposalsPending: (draft.statusProposals ?? []).filter((p) => p.decision === "proposed")
        .length,
    };
    if (allowed("github")) {
      summary.commit = true;
      summary.pushes = info.repo.remote !== null;
      const shots = deps.screenshotCount(meetingId);
      summary.files = [
        "meeting.json",
        "report.md",
        "transcript.md",
        ...Array.from({ length: shots }, (_, i) => `img/${String(i + 1).padStart(4, "0")}.png`),
      ];
      if (info.github && issuesOn) {
        const people = cycle?.participants ?? [];
        for (const item of draft.items.filter((i) => i.type === "task")) {
          const login = people.find((p) => p.id === item.assignee)?.github ?? null;
          if (item.assignee === null && item.assigneeName?.trim()) {
            notes.push(
              `task ${item.id} is assigned to "${item.assigneeName.trim()}" (not in project people): the GitHub issue will be created unassigned`,
            );
          }
          summary.issues.push({
            itemId: item.id,
            title: item.text,
            assignee: login,
            due: item.due,
            hasDetails: Boolean(item.details),
          });
        }
        const described = summary.issues.filter((i) => i.hasDetails).length;
        if (described > 0 && info.visibility !== "private")
          notes.push(
            described === 1
              ? "1 issue includes a description from the meeting"
              : `${described} issues include a description from the meeting`,
          );
        // Once the commit is out, status changes are sent by "Update published..." only.
        const committed = opsOfMeeting(meetingId).some(
          (o) => o.opKey === "commit" && o.state === "done" && o.result?.pushed !== false,
        );
        for (const p of committed ? [] : (draft.statusProposals ?? [])) {
          if (p.decision === "approved" && p.target.startsWith("#"))
            summary.statuses.push({
              proposalId: p.id,
              target: p.target,
              open: p.status === "open",
            });
        }
      } else if (!info.github) {
        notes.push(
          "This repository is not linked to a GitHub repository, so only the files are committed. Set the repository as owner/name in the publishing settings to create issues.",
        );
      }
      for (const item of draft.items) {
        if (item.type === "topic" && item.relatesTo === null) summary.topicsAdded.push(item.text);
      }
      for (const p of draft.statusProposals ?? []) {
        if (p.decision === "approved" && !p.target.startsWith("#"))
          summary.topicsSet.push({ id: p.target, open: p.status === "open" });
      }
      if (summary.topicsAdded.length > 0 || summary.topicsSet.length > 0) {
        if (world.topicsUnknown) {
          notes.push(
            "topics.yaml could not be compared with the repository: the topics are listed by name only",
          );
        } else {
          summary.topics = topicsPlan(draft, cycleId, info.repo.remote !== null);
          if (info.repo.remote === null)
            notes.push(
              "topics.yaml is compared with this clone only: the repository has no remote.",
            );
        }
      }
      if (info.repo.remote !== null && !info.confirmed && info.visibility !== "private") {
        blocks.push({
          code: "public_repo_unconfirmed",
          message: `The repository is ${info.visibility}, so what is published is visible to everybody: confirm publishing to it first.`,
          visibility: info.visibility,
        });
      }
    }
    if (allowed("notion")) {
      const notion = cycle?.targets.notion;
      if (notion) {
        if (!targetSecrets.has(notion.token))
          blocks.push({
            code: "notion_token_missing",
            message:
              "No Notion integration token is stored for this project: add it in the publishing settings.",
            visibility: null,
          });
        for (const item of draft.items.filter((i) => i.type === "task")) {
          const existingId = notionRefs.get(`${meetingId}:${item.id}`) ?? null;
          summary.notion.push({
            itemId: item.id,
            title: item.text,
            existingUrl: existingId ? integrations.notion.pageUrl(existingId) : null,
          });
        }
      }
    }
    if (allowed("discord")) {
      const discord = cycle?.targets.discord;
      if (discord?.bot) {
        if (!targetSecrets.has(discord.bot.token))
          blocks.push({
            code: "discord_bot_token_missing",
            message:
              "No Discord bot token is stored for this project: add it in the publishing settings.",
            visibility: null,
          });
        summary.discord = true;
        summary.discordMode = "bot";
        summary.discordThread = discord.bot.thread;
      } else {
        summary.discord = true;
        summary.discordMode = "webhook";
        summary.discordThread = false;
      }
    }
    if (!summary.commit && !summary.discord && summary.notion.length === 0)
      blocks.push({
        code: "nothing_to_publish",
        message: "There is nothing to publish with the rules of this project.",
        visibility: null,
      });
    const mine = opsOfMeeting(meetingId);
    const botTokenMissing = Boolean(
      cycle?.targets.discord?.bot && !targetSecrets.has(cycle.targets.discord.bot.token),
    );
    const notConnected: PublishTargetName[] = targets
      .filter((t) => t.mode === "auto" || t.mode === "on-approval")
      .filter((t) => !t.configured || (t.target === "discord" && botTokenMissing))
      .map((t) => t.target);
    const discordPreview = await buildDiscordPreview(meetingId, summary, info, mine);
    const locked = isLocked(meetingId);
    const update = locked ? buildUpdatePlan(meetingId, view).preview : null;
    return {
      meetingId,
      cycleId,
      targets,
      notConnected,
      discordPreview,
      summary,
      blocks,
      notes,
      repo: {
        key: info.key,
        github: info.github,
        hasRemote: info.repo.remote !== null,
        visibility: info.visibility,
        confirmed: info.confirmed,
      },
      locked,
      newDraftPending: view.hasNewDraft,
      ops: structuredClone(mine),
      update,
      approval: localApproval(meetingId, view),
    };
  }

  async function buildDiscordPreview(
    meetingId: string,
    summary: PlanSummary,
    info: ReturnType<typeof repoInfo>,
    mine: OutboxOp[],
  ): Promise<DiscordPreview | null> {
    if (
      !summary.discord ||
      mine.some((o) => o.kind === "post_discord" && o.state !== "failed" && o.state !== "cancelled")
    ) {
      return null;
    }
    const view = await drafts.methods.getDraft(meetingId);
    const cycleId = view.draft.cycle;
    const cycle = cycles.cycle(cycleId);
    const discord = cycle?.targets.discord;
    if (!discord) return null;
    let mode: "webhook" | "bot";
    let destination: string;
    let thread = false;
    if (discord.bot) {
      if (!targetSecrets.has(discord.bot.token)) return null;
      mode = "bot";
      destination = `#${discord.bot.channel.trim().replace(/^#/, "")}`;
      thread = discord.bot.thread;
    } else if (discord.webhook?.trim()) {
      const masked = targetSecrets.get(discord.webhook.trim());
      if (!masked) return null;
      mode = "webhook";
      destination = masked;
    } else {
      return null;
    }
    const commitOp = mine.find(
      (o) => o.kind === "commit_meeting" && o.state === "done" && o.result?.pushed !== false,
    );
    const existingReportUrl = commitOp?.result?.report_url ?? "";
    const reportLinkPending =
      !existingReportUrl && summary.commit && summary.pushes && Boolean(info.github);
    const meetingsPath = cycle?.targets.github?.path ?? "meetings";
    const reportLink =
      existingReportUrl ||
      (reportLinkPending && info.github
        ? `${webBase(info.api)}/${info.github}/blob/<branch>/${meetingsPath}/${cycleId}/<folder>/report.md`
        : "");
    const chat = await drafts.methods.renderReport(meetingId, "chat");
    const links = mine
      .filter((o) => o.kind === "create_issue" && o.state === "done" && o.result?.number)
      .map((o) => `#${o.result!.number}`);
    const summaryLines = [chat.trimEnd()];
    if (reportLink) summaryLines.push("", `Full report: ${reportLink}`);
    if (!thread && links.length > 0) summaryLines.push(`Issues: ${links.join(", ")}`);
    const messages = [summaryLines.join("\n")];
    if (thread) {
      const details: string[] = [];
      if (links.length > 0) details.push(`Issues: ${links.join(", ")}`);
      const shots = deps.screenshotCount(meetingId);
      if (shots > 0)
        details.push(shots === 1 ? "1 screenshot attached." : `${shots} screenshots attached.`);
      if (details.length > 0) messages.push(details.join("\n"));
    }
    return {
      mode,
      destination,
      text: messages.join("\n\n"),
      messages,
      thread,
      reportLinkPending,
    };
  }

  // ----- meeting updates (N-14) -----
  const itemSignature = (item: DraftItem) =>
    JSON.stringify({
      type: item.type,
      text: item.text,
      assignees: item.assignEveryone
        ? []
        : item.assignees && item.assignees.length > 0
          ? item.assignees
          : item.assignee
            ? [item.assignee]
            : [],
      assignEveryone: Boolean(item.assignEveryone),
      assigneeName: item.assignEveryone ? null : (item.assigneeName ?? null),
      due: item.due ?? null,
      section: item.section ?? null,
    });

  function isUpdateOpRecord(op: OutboxOp): boolean {
    if (
      op.opKey.startsWith("report-update:") ||
      op.opKey.startsWith("discord-update:") ||
      op.opKey.startsWith("issue-update:") ||
      op.opKey.startsWith("status-update:")
    ) {
      return true;
    }
    const p = payloads.get(op.id);
    return (
      (op.kind === "create_issue" || op.kind === "export_notion") &&
      Boolean(p && "snapshot" in p && p.snapshot)
    );
  }

  function isOriginalPubOp(op: OutboxOp): boolean {
    if (isUpdateOpRecord(op)) return false;
    if (op.opKey.startsWith("notion:") && /:r\d+$/.test(op.opKey)) return false;
    return (
      op.opKey === "commit" ||
      op.opKey === "discord" ||
      op.opKey.startsWith("issue:") ||
      op.opKey.startsWith("status:") ||
      op.opKey.startsWith("notion:")
    );
  }

  function updateSeqOfKey(key: string): number {
    for (const prefix of ["report-update:", "discord-update:", "issue-update:", "status-update:"]) {
      if (key.startsWith(prefix)) {
        const rest = key.slice(prefix.length);
        const n = Number(rest.split(":")[0]);
        return Number.isFinite(n) ? n : 0;
      }
    }
    return 0;
  }

  function checkUpdateBusy(mine: OutboxOp[]): {
    code: "update_in_progress" | "publication_in_progress" | "publishing_now";
    message: string;
  } | null {
    if (mine.some((o) => o.state === "running" && isUpdateOpRecord(o))) {
      return {
        code: "update_in_progress",
        message: "an update is already being sent; wait for it to finish",
      };
    }
    if (mine.some((o) => o.state === "running" && isOriginalPubOp(o))) {
      return {
        code: "publication_in_progress",
        message: "the meeting is still being published; wait for it to finish",
      };
    }
    if (mine.some((o) => o.state === "running")) {
      return {
        code: "publishing_now",
        message: "something is being sent for this meeting; wait for it to finish",
      };
    }
    if (mine.some((o) => o.state === "queued" && isOriginalPubOp(o))) {
      return {
        code: "publication_in_progress",
        message: "the meeting is still being published; wait for it to finish",
      };
    }
    return null;
  }

  interface PlannedUpdateOp {
    kind: OpKind;
    target: OpTarget;
    opKey: string;
    label: string;
    payload: Payload;
    afterReport?: boolean;
  }

  /** `settled` ignores queued updates: a new update cancels them and plans them again. */
  function sentStatuses(meetingId: string, settled: boolean): Map<string, SentStatus> {
    const sent = new Map<string, SentStatus>();
    const live = opsOfMeeting(meetingId)
      .filter((o) => o.state !== "cancelled" && o.state !== "failed")
      .sort((a, b) => a.id - b.id);
    for (const o of live) {
      if (settled && o.state === "queued" && isUpdateOpRecord(o)) continue;
      const p = payloads.get(o.id);
      if (p?.kind === "commit") {
        // Topics travel with the commit of the publication, frozen at Publish.
        for (const s of snapshots.get(meetingId)?.draft.statusProposals ?? [])
          if (s.decision === "approved" && !s.target.startsWith("#"))
            sent.set(s.id, {
              applied: true,
              changed: !topicUnchanged.has(`${meetingId}:${s.id}`),
            });
      } else if (p?.kind === "report-update") {
        for (const t of p.topics ?? [])
          sent.set(t.proposalId, {
            applied: !t.reverse,
            changed: !topicUnchanged.has(`${meetingId}:${t.proposalId}`),
          });
      } else if (p?.kind === "status") {
        const id = STATUS_KEY.exec(o.opKey)![1];
        sent.set(id, { applied: !p.reverse, changed: o.result?.changed !== false });
      }
    }
    return sent;
  }

  /** The status changes whose decision differs from what was sent, and why others are not. */
  function statusChanges(meetingId: string, draft: Draft, settled: boolean) {
    const mine = opsOfMeeting(meetingId);
    const sent = sentStatuses(meetingId, settled);
    const info = repoInfo(draft.cycle);
    const github = targetViews(draft.cycle).find((t) => t.target === "github")!;
    const commitDone = mine.some(
      (o) => o.opKey === "commit" && o.state === "done" && o.result?.pushed !== false,
    );
    const issuesOn = cycles.cycle(draft.cycle)?.targets.github?.issues !== false;
    const anyIssueDone = mine.some((o) => o.kind === "create_issue" && o.state === "done");
    const changes: StatusChange[] = [];
    const notes: string[] = [];
    for (const p of draft.statusProposals ?? []) {
      const issue = p.target.startsWith("#");
      const name = issue ? `issue ${p.target}` : `topic ${p.target}`;
      const before = sent.get(p.id);
      const approved = p.decision === "approved";
      if (approved === (before?.applied ?? false)) continue;
      if (!approved && !before!.changed) {
        const state = p.status === "done" ? "closed" : "open";
        notes.push(`${name}: it was already ${state} before this meeting`);
        continue;
      }
      if (mine.some((o) => o.opKey === `status:${p.id}` && o.state === "failed")) {
        notes.push(`${name}: retry or cancel it in the outbox first`);
        continue;
      }
      const possible = issue
        ? github.available && issuesOn && Boolean(info.github) && (commitDone || anyIssueDone)
        : github.available && commitDone;
      if (!possible) {
        notes.push(`${name}: GitHub is not available for this meeting, so nothing is sent`);
        continue;
      }
      changes.push({ proposalId: p.id, target: p.target, status: p.status, reverse: !approved });
    }
    return { changes, notes };
  }

  /** `reverse` of a `done` change opens again; of a reopening it closes. */
  const opensTarget = (c: StatusChange) => c.reverse === (c.status === "done");

  function buildUpdatePlan(
    meetingId: string,
    view: DraftView,
  ): {
    preview: UpdatePreview | null;
    seq: number;
    meetingLine: string;
    plannedOps: PlannedUpdateOp[];
    cancelIds: number[];
  } {
    const origSnap = snapshots.get(meetingId);
    if (!origSnap) {
      return { preview: null, seq: 1, meetingLine: "", plannedOps: [], cancelIds: [] };
    }
    const mine = opsOfMeeting(meetingId);
    const liveSnapOp = mine
      .filter(
        (o) =>
          isUpdateOpRecord(o) &&
          (o.state === "queued" || o.state === "running" || o.state === "done"),
      )
      .filter((o) => {
        const p = payloads.get(o.id);
        return Boolean(p && "snapshot" in p && p.snapshot);
      })
      .sort((a, b) => b.id - a.id)[0];
    const liveSnapPayload = liveSnapOp ? payloads.get(liveSnapOp.id) : undefined;
    const baseSnapKey =
      liveSnapPayload && "snapshot" in liveSnapPayload ? liveSnapPayload.snapshot : undefined;
    const baselineSnap = (baseSnapKey ? updateSnapshots.get(baseSnapKey) : undefined) ?? origSnap;

    // Also account for legacy report-only updates (no snapshot field).
    const legacyReportOp = mine
      .filter(
        (o) =>
          o.opKey.startsWith("report-update:") &&
          (o.state === "queued" || o.state === "running" || o.state === "done"),
      )
      .sort((a, b) => updateSeqOfKey(b.opKey) - updateSeqOfKey(a.opKey))[0];
    const legacyPayload = legacyReportOp ? payloads.get(legacyReportOp.id) : undefined;
    const baselineReport =
      legacyReportOp &&
      legacyPayload?.kind === "report-update" &&
      !legacyPayload.snapshot &&
      (!liveSnapOp || legacyReportOp.id > liveSnapOp.id)
        ? legacyPayload.markdown
        : baselineSnap.markdown;

    const currentDraft = view.draft;
    const baseDraft = baselineSnap.draft;
    const baseTasks = new Map(
      baseDraft.items.filter((i) => i.type === "task").map((i) => [i.id, itemSignature(i)]),
    );
    const currTasks = new Map(
      currentDraft.items.filter((i) => i.type === "task").map((i) => [i.id, itemSignature(i)]),
    );
    const tasksAdded: string[] = [];
    const tasksChanged: string[] = [];
    for (const item of currentDraft.items.filter((i) => i.type === "task")) {
      const prev = baseTasks.get(item.id);
      if (prev === undefined) tasksAdded.push(item.id);
      else if (prev !== currTasks.get(item.id)) tasksChanged.push(item.id);
    }
    // Outside `itemSignature`: a description is not shown in Discord, Notion or the report.
    const baseDetails = new Map(baseDraft.items.map((i) => [i.id, i.details ?? null]));
    const taskDetailsChanged = currentDraft.items
      .filter(
        (i) =>
          i.type === "task" && baseTasks.has(i.id) && baseDetails.get(i.id) !== (i.details ?? null),
      )
      .map((i) => i.id);
    const tasksRemoved: string[] = [];
    for (const item of baseDraft.items.filter((i) => i.type === "task")) {
      if (!currTasks.has(item.id)) tasksRemoved.push(item.id);
    }
    const baseOther = baseDraft.items
      .filter((i) => i.type !== "task")
      .map((i) => `${i.id}:${itemSignature(i)}`);
    const currOther = currentDraft.items
      .filter((i) => i.type !== "task")
      .map((i) => `${i.id}:${itemSignature(i)}`);
    const otherChanged =
      baseDraft.date !== currentDraft.date ||
      baseDraft.summary !== currentDraft.summary ||
      JSON.stringify(baseDraft.sections) !== JSON.stringify(currentDraft.sections) ||
      baseDraft.mode !== currentDraft.mode ||
      JSON.stringify(baseOther) !== JSON.stringify(currOther);
    const reportChanged = view.reportEdited && baselineReport !== view.reportMarkdown;

    /** Something a reader of the report, Discord or Notion can see. */
    const visiblyDiffers =
      reportChanged ||
      tasksChanged.length > 0 ||
      tasksAdded.length > 0 ||
      tasksRemoved.length > 0 ||
      otherChanged;
    const differs = visiblyDiffers || taskDetailsChanged.length > 0;
    const unsentStatuses = statusChanges(meetingId, currentDraft, false);
    const statusesChanged = unsentStatuses.changes.map((c) => c.proposalId);

    const superseded = mine.filter(
      (o) => isUpdateOpRecord(o) && (o.state === "queued" || o.state === "failed"),
    );
    // Only the report file follows the people, as in the real `update::build`.
    const peopleChanged =
      !view.reportEdited &&
      baselineReport !== view.reportMarkdown &&
      JSON.stringify(baselineSnap.headerPeople) !== JSON.stringify(view.headerPeople);
    const carry =
      differs ||
      peopleChanged ||
      statusesChanged.length > 0 ||
      superseded.some((o) => o.state === "failed");
    const carried = {
      report: false,
      meetingJson: false,
      discord: false,
      issuesUpdated: [] as string[],
      issuesCreated: [] as string[],
      notion: [] as string[],
    };
    if (carry) {
      for (const o of superseded) {
        if (o.opKey.startsWith("report-update:")) {
          const sp = payloads.get(o.id);
          // A failed update of `meeting.json` alone must not add a report file later.
          if (sp?.kind === "report-update") {
            if (sp.writeReport !== false) carried.report = true;
            if (sp.snapshot) carried.meetingJson = true;
          }
        } else if (o.opKey.startsWith("discord-update:")) carried.discord = true;
        else if (o.opKey.startsWith("issue-update:")) {
          const itemId = o.opKey.split(":")[2];
          if (itemId && currTasks.has(itemId) && !carried.issuesUpdated.includes(itemId))
            carried.issuesUpdated.push(itemId);
        } else if (o.kind === "create_issue") {
          const itemId = o.opKey.slice("issue:".length);
          if (itemId && currTasks.has(itemId) && !carried.issuesCreated.includes(itemId))
            carried.issuesCreated.push(itemId);
        } else if (o.kind === "export_notion") {
          const itemId = o.opKey.slice("notion:".length).split(":")[0];
          if (itemId && currTasks.has(itemId) && !carried.notion.includes(itemId))
            carried.notion.push(itemId);
        }
      }
    }
    const pendingOps =
      carried.report ||
      carried.meetingJson ||
      carried.discord ||
      carried.issuesUpdated.length > 0 ||
      carried.issuesCreated.length > 0 ||
      carried.notion.length > 0;
    const diff: UpdateDiff = {
      reportChanged,
      tasksChanged,
      taskDetailsChanged,
      tasksAdded,
      tasksRemoved,
      otherChanged,
      statusesChanged,
      peopleChanged,
      pendingOps,
    };

    const seq = Math.max(0, ...mine.map((o) => updateSeqOfKey(o.opKey))) + 1;
    const baseTitle =
      currentDraft.language === "pl"
        ? `Aktualizacja spotkania z ${currentDraft.date}`
        : `Update to the meeting from ${currentDraft.date}`;
    const origDate = origSnap.draft.date;
    const title =
      origDate && origDate !== currentDraft.date
        ? `${baseTitle} (published as ${origDate})`
        : baseTitle;
    const cycleId = currentDraft.cycle;
    const cycle = cycles.cycle(cycleId);
    const word = currentDraft.language === "pl" ? "Spotkanie" : "Meeting";
    const mline = `${cycle?.name ?? cycleId} - ${word} ${cycleId} ${currentDraft.date}`;
    const busy = checkUpdateBusy(mine);

    const plannedOps: PlannedUpdateOp[] = [];
    const lines: UpdateTargetLine[] = [];
    const targetsOut: PublishTargetName[] = [];
    const notes: string[] = [];
    const blocks: PlanBlock[] = [];
    const pushTarget = (t: PublishTargetName) => {
      if (!targetsOut.includes(t)) targetsOut.push(t);
    };

    const hasChanges = differs || peopleChanged || pendingOps || statusesChanged.length > 0;
    if (!hasChanges) {
      return {
        preview: {
          unsentChanges: false,
          diff,
          title,
          targets: [],
          lines: [],
          blocks: [],
          notes: unsentStatuses.notes,
          busyCode: busy?.code ?? null,
          busyMessage: busy?.message ?? null,
        },
        seq,
        meetingLine: mline,
        plannedOps: [],
        cancelIds: [],
      };
    }

    const info = repoInfo(cycleId);
    const tViews = targetViews(cycleId);
    const targetView = (t: PublishTargetName) => tViews.find((x) => x.target === t)!;
    const commitDone = mine.some(
      (o) => o.opKey === "commit" && o.state === "done" && o.result?.pushed !== false,
    );
    const commitFailed = mine.some((o) => o.opKey === "commit" && o.state === "failed");
    const anyIssueDone = mine.some((o) => o.kind === "create_issue" && o.state === "done");
    const discordDone = mine.some((o) => o.opKey === "discord" && o.state === "done");
    const discordFailed = mine.some((o) => o.opKey === "discord" && o.state === "failed");
    const notionDone =
      mine.some((o) => o.kind === "export_notion" && o.state === "done") ||
      [...notionRefs.keys()].some((k) => k.startsWith(`${meetingId}:`));
    const notionFailed =
      !notionDone && mine.some((o) => o.kind === "export_notion" && o.state === "failed");

    const tasksAffected =
      tasksChanged.length > 0 || tasksAdded.length > 0 || tasksRemoved.length > 0;
    const snapKey = `update:${meetingId}:${seq}`;
    // Planned against what really went out, so a cancelled queued update is planned again.
    const statuses = statusChanges(meetingId, currentDraft, true);
    notes.push(...statuses.notes);
    const topicChanges = statuses.changes.filter((c) => !c.target.startsWith("#"));

    // GitHub report
    const ghView = targetView("github");
    if (commitFailed) {
      notes.push(
        "GitHub was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)",
      );
    } else if (
      commitDone &&
      (reportChanged ||
        tasksAffected ||
        otherChanged ||
        peopleChanged ||
        carried.report ||
        carried.meetingJson ||
        taskDetailsChanged.length > 0 ||
        topicChanges.length > 0)
    ) {
      const writeReport =
        reportChanged || tasksAffected || otherChanged || peopleChanged || carried.report;
      if (!ghView.available) {
        notes.push(
          ghView.configured
            ? "github is off in project settings: the updated report stays on this computer"
            : "connect a GitHub repository first: the updated report stays on this computer",
        );
      } else {
        const stem = seq === 1 ? "report-update" : `report-update-${seq}`;
        plannedOps.push({
          kind: "commit_correction",
          target: "github",
          opKey: `report-update:${seq}`,
          label: writeReport
            ? "Add the updated report to the repository"
            : "Update meeting.json in the repository",
          payload: {
            kind: "report-update",
            seq,
            markdown: view.reportMarkdown,
            title,
            meetingLine: mline,
            snapshot: snapKey,
            writeReport,
            topics: topicChanges,
          },
        });
        pushTarget("github");
        const what = writeReport ? `Add ${stem}.md and update` : "Update";
        lines.push({
          target: "github",
          line: `${what} meeting.json in the repository${info.repo.remote !== null ? " and push" : ""}`,
        });
        for (const c of topicChanges)
          lines.push({
            target: "github",
            line: `${opensTarget(c) ? "Reopen" : "Close"} topic ${c.target}`,
          });
      }
    }

    // GitHub issues
    const issuesOn = cycle?.targets.github?.issues !== false;
    const issuesEligible =
      (commitDone || anyIssueDone) && ghView.available && issuesOn && Boolean(info.github);
    if (
      issuesEligible &&
      (tasksAffected ||
        taskDetailsChanged.length > 0 ||
        carried.issuesUpdated.length > 0 ||
        carried.issuesCreated.length > 0)
    ) {
      const updatedTitles: string[] = [];
      const createdTitles: string[] = [];
      const people = cycle?.participants ?? [];
      for (const item of currentDraft.items.filter((i) => i.type === "task")) {
        const isChanged =
          tasksChanged.includes(item.id) ||
          taskDetailsChanged.includes(item.id) ||
          carried.issuesUpdated.includes(item.id);
        const isAdded = tasksAdded.includes(item.id) || carried.issuesCreated.includes(item.id);
        if (!isChanged && !isAdded) continue;
        const origKey = `issue:${item.id}`;
        const origOp = mine.find((o) => o.opKey === origKey);
        const origDone = origOp?.state === "done";
        const login = people.find((p) => p.id === item.assignee)?.github ?? null;
        if (origDone && isChanged) {
          updatedTitles.push(item.text);
          plannedOps.push({
            kind: "create_issue",
            target: "issues",
            opKey: `issue-update:${seq}:${item.id}`,
            label: `Update the issue: ${item.text}`,
            payload: {
              kind: "issue",
              itemId: item.id,
              title: item.text,
              assignee: login,
              due: item.due,
              details: item.details,
              snapshot: snapKey,
            },
            afterReport: true,
          });
        } else if (
          !origDone &&
          (isAdded || carried.issuesCreated.includes(item.id)) &&
          commitDone
        ) {
          createdTitles.push(item.text);
          plannedOps.push({
            kind: "create_issue",
            target: "issues",
            opKey: origKey,
            label: `Create the issue: ${item.text}`,
            payload: {
              kind: "issue",
              itemId: item.id,
              title: item.text,
              assignee: login,
              due: item.due,
              details: item.details,
              snapshot: snapKey,
            },
            afterReport: true,
          });
        }
      }
      if (updatedTitles.length > 0) {
        pushTarget("github");
        lines.push({
          target: "issues",
          line:
            updatedTitles.length === 1
              ? `Update 1 GitHub issue: ${updatedTitles[0]}`
              : `Update ${updatedTitles.length} GitHub issues`,
        });
      }
      if (createdTitles.length > 0) {
        pushTarget("github");
        lines.push({
          target: "issues",
          line:
            createdTitles.length === 1
              ? `Create 1 GitHub issue: ${createdTitles[0]}`
              : `Create ${createdTitles.length} GitHub issues`,
        });
      }
    }
    if (commitDone || anyIssueDone) {
      for (const removedId of tasksRemoved) {
        const doneOp = mine
          .filter(
            (o) =>
              o.kind === "create_issue" &&
              o.state === "done" &&
              (o.opKey === `issue:${removedId}` || o.opKey.endsWith(`:${removedId}`)),
          )
          .sort((a, b) => b.id - a.id)[0];
        const num = doneOp?.result?.number;
        if (num) notes.push(`issue #${num} stays open on GitHub`);
      }
    }

    for (const c of statuses.changes.filter((x) => x.target.startsWith("#"))) {
      const number = Number(c.target.slice(1));
      const open = opensTarget(c);
      const line = `${open ? "Reopen" : "Close"} issue #${number}`;
      const comment = currentDraft.statusProposals!.find((p) => p.id === c.proposalId)!.comment;
      plannedOps.push({
        kind: "set_issue_state",
        target: "issues",
        opKey: `status-update:${seq}:${c.proposalId}`,
        label: line,
        payload: {
          kind: "status",
          proposalId: c.proposalId,
          number,
          open,
          comment: c.reverse ? null : comment,
          reverse: c.reverse,
        },
      });
      pushTarget("github");
      lines.push({ target: "issues", line });
    }

    // Notion
    const notionView = targetView("notion");
    if (notionFailed) {
      notes.push(
        "Notion was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)",
      );
    } else if (notionDone && (tasksAffected || carried.notion.length > 0)) {
      const notion = cycle?.targets.notion;
      if (!notionView.available || !notion) {
        notes.push(
          notionView.configured
            ? "notion is off in project settings: Notion is not updated"
            : "configure a Notion database first: Notion is not updated",
        );
      } else if (!targetSecrets.has(notion.token)) {
        blocks.push({
          code: "notion_token_missing",
          message:
            "No Notion integration token is stored for this project: add it in the publishing settings.",
          visibility: null,
        });
      } else {
        let updated = 0;
        let added = 0;
        const tempSnap: Snapshot = { ...origSnap, draft: currentDraft };
        for (const item of currentDraft.items.filter((i) => i.type === "task")) {
          const isChanged = tasksChanged.includes(item.id) || carried.notion.includes(item.id);
          const isAdded = tasksAdded.includes(item.id);
          if (!isChanged && !isAdded) continue;
          const task = buildNotionTask(tempSnap, item.id);
          if (!task) continue;
          const baseKey = `notion:${item.id}`;
          let opKey = baseKey;
          if (mine.some((o) => o.opKey === baseKey)) {
            let run = 2;
            while (mine.some((o) => o.opKey === `${baseKey}:r${run}`)) run += 1;
            opKey = `${baseKey}:r${run}`;
          }
          plannedOps.push({
            kind: "export_notion",
            target: "notion",
            opKey,
            label: isChanged
              ? `Update the task in Notion: ${item.text}`
              : `Export the task to Notion: ${item.text}`,
            payload: { kind: "notion", itemId: item.id, task, snapshot: snapKey },
          });
          if (isChanged) updated += 1;
          else added += 1;
        }
        if (updated + added > 0) {
          pushTarget("notion");
          const total = updated + added;
          const line =
            added === 0
              ? `Update ${updated} ${updated === 1 ? "task" : "tasks"} in Notion`
              : updated === 0
                ? `Export ${added} new ${added === 1 ? "task" : "tasks"} to Notion`
                : `Update ${total} tasks in Notion`;
          lines.push({ target: "notion", line });
        }
        for (const removedId of tasksRemoved) {
          notes.push(`Notion page for removed task ${removedId} stays in Notion`);
        }
      }
    }

    // Discord
    const discordView = targetView("discord");
    if (discordFailed) {
      notes.push(
        "Discord was not published: retry or cancel it in the outbox first (a retry sends the version approved at Publish)",
      );
    } else if (discordDone && (visiblyDiffers || carried.discord)) {
      // The newest really delivered update that has a snapshot: an operation that did nothing
      // (`skipped`, Discord was not configured when it ran) delivered nothing.
      const discordBaselineSnapshot =
        mine
          .filter(
            (o) =>
              o.opKey.startsWith("discord-update:") &&
              o.state === "done" &&
              !(o.result && "skipped" in o.result),
          )
          .sort((a, b) => b.id - a.id)
          .map((o) => {
            const dp = payloads.get(o.id);
            return dp && "snapshot" in dp && dp.snapshot ? dp.snapshot : null;
          })
          .find((snapshot) => snapshot !== null) ?? null;
      const discordReportChanged =
        reportChanged ||
        superseded.some((o) => {
          if (!o.opKey.startsWith("discord-update:")) return false;
          const sp = payloads.get(o.id);
          return sp?.kind === "discord-update" && Boolean(sp.reportChanged);
        });
      const discord = cycle?.targets.discord;
      if (!discordView.available || !discord) {
        notes.push(
          discordView.configured
            ? "discord is off in project settings: Discord is not updated"
            : "configure a Discord webhook or bot channel first: Discord is not updated",
        );
      } else if (discord.bot) {
        if (!targetSecrets.has(discord.bot.token)) {
          blocks.push({
            code: "discord_bot_token_missing",
            message:
              "No Discord bot token is stored for this project: add it in the publishing settings.",
            visibility: null,
          });
        } else {
          plannedOps.push({
            kind: "edit_discord",
            target: "discord",
            opKey: `discord-update:${seq}`,
            label: "Post the meeting update to Discord",
            payload: {
              kind: "discord-update",
              seq,
              snapshot: snapKey,
              baselineSnapshot: discordBaselineSnapshot,
              reportChanged: discordReportChanged,
              title,
              meetingLine: mline,
              reference: "",
              bot: structuredClone(discord.bot),
            },
            afterReport: true,
          });
          pushTarget("discord");
          lines.push({
            target: "discord",
            line: discord.bot.editOnCorrection
              ? "Post update to Discord and edit the summary message"
              : "Post update message to Discord",
          });
        }
      } else if (discord.webhook && targetSecrets.has(discord.webhook.trim())) {
        plannedOps.push({
          kind: "edit_discord",
          target: "discord",
          opKey: `discord-update:${seq}`,
          label: "Post the meeting update to Discord",
          payload: {
            kind: "discord-update",
            seq,
            snapshot: snapKey,
            baselineSnapshot: discordBaselineSnapshot,
            reportChanged: discordReportChanged,
            title,
            meetingLine: mline,
            reference: discord.webhook.trim(),
            bot: null,
          },
          afterReport: true,
        });
        pushTarget("discord");
        lines.push({ target: "discord", line: "Post update message to Discord" });
      }
    }

    // Public-repo gate
    const toRepo = plannedOps.some((o) => o.target === "github" || o.target === "issues");
    if (toRepo && info.repo.remote !== null && !info.confirmed && info.visibility !== "private") {
      blocks.push({
        code: "public_repo_unconfirmed",
        message: `The repository is ${info.visibility}, so what is published is visible to everybody: confirm publishing to it first.`,
        visibility: info.visibility,
      });
    }

    const cancelIds = superseded.map((o) => o.id);
    return {
      preview: {
        unsentChanges: hasChanges && plannedOps.length > 0,
        diff,
        title,
        targets: targetsOut,
        lines,
        blocks,
        notes,
        busyCode: busy?.code ?? null,
        busyMessage: busy?.message ?? null,
      },
      seq,
      meetingLine: mline,
      plannedOps,
      cancelIds,
    };
  }

  async function publishMeetingUpdate(meetingId: string): Promise<MeetingUpdateResult> {
    const view = await drafts.methods.getDraft(meetingId);
    const cycleId = view.draft.cycle;
    if (cycleId === "_inbox")
      fail("inbox", "Meetings of the Inbox stay on this computer and are not published.");
    if (!isLocked(meetingId))
      fail("not_published", "The meeting is not published yet: publish it first.");
    const built = buildUpdatePlan(meetingId, view);
    const preview = built.preview;
    if (!preview) fail("not_published", "The meeting is not published yet: publish it first.");
    if (preview!.busyCode) fail(preview!.busyCode, preview!.busyMessage ?? "Busy.");
    if (preview!.blocks.length > 0) fail(preview!.blocks[0].code, preview!.blocks[0].message);
    if (built.plannedOps.length === 0) {
      return {
        queued: 0,
        upToDate: true,
        targets: [],
        title: preview!.title,
        notes: preview!.notes,
        plan: await plan(meetingId),
      };
    }
    const info = repoInfo(cycleId);
    const snapKey = `update:${meetingId}:${built.seq}`;
    updateSnapshots.set(snapKey, {
      draft: structuredClone(view.draft),
      cycleId,
      github: info.github,
      api: info.api,
      markdown: view.reportMarkdown,
      headerPeople: view.headerPeople,
      chat: await drafts.methods.renderReport(meetingId, "chat"),
      screenshots: 0,
    });
    const now = deps.now();
    for (const id of built.cancelIds) {
      const o = ops.find((x) => x.id === id);
      if (o && (o.state === "queued" || o.state === "failed")) {
        o.state = "cancelled";
        o.nextAttemptUnixMs = null;
        o.updatedUnixMs = now;
      }
    }
    const mine = opsOfMeeting(meetingId);
    const commitId =
      mine.find((o) => o.kind === "commit_meeting" && o.state !== "cancelled")?.id ?? null;
    const prevReportId =
      mine
        .filter(
          (o) =>
            o.opKey.startsWith("report-update:") && (o.state === "running" || o.state === "done"),
        )
        .sort((a, b) => updateSeqOfKey(b.opKey) - updateSeqOfKey(a.opKey))[0]?.id ?? null;

    let reportOpId: number | null = null;
    let queued = 0;
    for (const planned of built.plannedOps) {
      const afterId = planned.opKey.startsWith("report-update:")
        ? (prevReportId ?? commitId)
        : planned.afterReport
          ? reportOpId
          : null;
      const res = queue(
        meetingId,
        planned.kind,
        planned.target,
        planned.opKey,
        planned.label,
        planned.payload,
        afterId,
      );
      if (planned.opKey.startsWith("report-update:")) reportOpId = res.op.id;
      if (res.created) queued += 1;
    }
    if (queued > 0) {
      pump();
      emit();
    }
    return {
      queued,
      upToDate: queued === 0,
      targets: preview!.targets,
      title: preview!.title,
      notes: preview!.notes,
      plan: await plan(meetingId),
    };
  }

  // ----- corrections -----
  const githubRule = (cycleId: string) =>
    resolvePublishRule(
      cycles.cycle(cycleId)?.targets.github?.publish,
      cycles.globalPublishRules().github,
    ).mode;

  function correctionsView(meetingId: string): Corrections {
    const entry = corrections.get(meetingId);
    const cycleId = entry?.cycleId ?? "";
    const mine = opsOfMeeting(meetingId);
    const find = (key: string) => mine.find((o) => o.opKey === key && o.state !== "cancelled");
    const step = (o: OutboxOp | undefined): CorrectionStep | null =>
      o
        ? {
            opId: o.id,
            state: o.state === "cancelled" ? "queued" : o.state,
            attempts: o.attempts,
            nextAttemptUnixMs: o.nextAttemptUnixMs,
            lastError: o.lastError,
            result: o.result,
          }
        : null;
    const list = (entry?.list ?? []).map((c): Correction => {
      const file = find(`correction:${c.id}`);
      const comment = find(`correction-issue:${c.id}`);
      const discordEdit = find(`discord-edit:${c.id}`);
      const primary = file ?? discordEdit;
      const state: CorrectionState = !primary
        ? "local"
        : primary.state === "done"
          ? "published"
          : primary.state === "failed"
            ? "failed"
            : primary.state === "running"
              ? "running"
              : "queued";
      return {
        ...c,
        state,
        file: step(file),
        comment: step(comment),
        discordEdit: step(discordEdit),
        fileName: state === "published" ? (file?.result?.file ?? null) : null,
        url: state === "published" ? (file?.result?.url ?? null) : null,
        canDelete: !file && !comment && !discordEdit,
      };
    });
    return {
      meetingId,
      cycleId,
      locked: isLocked(meetingId),
      inRepository: mine.some((o) => o.kind === "commit_meeting" && o.state !== "cancelled"),
      rule: githubRule(cycleId),
      corrections: list,
    };
  }

  async function listCorrections(meetingId: string): Promise<Corrections> {
    const view = await drafts.methods.getDraft(meetingId);
    if (!corrections.has(meetingId))
      corrections.set(meetingId, { cycleId: view.draft.cycle, list: [] });
    return correctionsView(meetingId);
  }

  /** Plans and queues one correction, with the checks of the real backend. */
  function queueCorrection(meetingId: string, c: StoredCorrection, explicit: boolean): number {
    const entry = corrections.get(meetingId)!;
    const cycleId = entry.cycleId;
    const rule = githubRule(cycleId);
    if (rule === "off" || !isGithubConfigured(cycleId)) {
      if (explicit)
        fail("nothing_to_publish", "There is nothing to publish with the rules of this project.");
      return 0;
    }
    if (!explicit && rule !== "auto") return 0;
    const mine = opsOfMeeting(meetingId);
    const commit = mine.find((o) => o.kind === "commit_meeting" && o.state !== "cancelled");
    if (!commit)
      fail(
        "not_in_repository",
        "The meeting is not in the repository: publish it to GitHub first, then its corrections can follow.",
      );
    const info = repoInfo(cycleId);
    if (info.repo.remote !== null && !info.confirmed && info.visibility !== "private")
      fail(
        "public_repo_unconfirmed",
        `The repository is ${info.visibility}, so what is published is visible to everybody: confirm publishing to it first.`,
      );
    const snap = snapshots.get(meetingId)!;
    const payload: Payload = { kind: "correction", correction: c, meetingDate: snap.draft.date };
    let queued = 0;
    const count = (r: { created: boolean }) => void (r.created && (queued += 1));
    const file = queue(
      meetingId,
      "commit_correction",
      "github",
      `correction:${c.id}`,
      `Add the correction ${c.id} to the repository`,
      payload,
      commit.id,
    );
    count(file);
    const about = c.issue ?? c.item;
    if (about && info.github && cycles.cycle(cycleId)?.targets.github?.issues !== false)
      count(
        queue(
          meetingId,
          "comment_correction",
          "issues",
          `correction-issue:${c.id}`,
          "Comment the correction on its issue",
          payload,
          file.op.id,
        ),
      );
    const bot = cycles.cycle(cycleId)?.targets.discord?.bot;
    const posted = mine.find((o) => o.kind === "post_discord" && o.state !== "cancelled");
    if (bot && bot.editOnCorrection && (posted || discordPosts.has(meetingId))) {
      count(
        queue(
          meetingId,
          "edit_discord",
          "discord",
          `discord-edit:${c.id}`,
          "Update the Discord summary with the correction",
          payload,
          file.op.id,
        ),
      );
    }
    if (queued > 0) {
      pump();
      emit();
    }
    return queued;
  }

  async function addCorrection(
    meetingId: string,
    text: string,
    item?: string,
    issue?: string,
    date?: string,
  ): Promise<Corrections> {
    const view = await drafts.methods.getDraft(meetingId);
    if (!isLocked(meetingId))
      fail(
        "not_published",
        "Only a published meeting has corrections: edit the draft of this one instead.",
      );
    const entry =
      corrections.get(meetingId) ??
      (() => {
        const e = { cycleId: view.draft.cycle, list: [] as StoredCorrection[] };
        corrections.set(meetingId, e);
        return e;
      })();
    const itemId = item?.trim() || null;
    if (itemId !== null && !view.draft.items.some((i) => i.id === itemId))
      fail("not_found", `The meeting has no item ${itemId}.`);
    const issueText = issue?.trim().replace(/^#/, "") ?? "";
    if (issueText !== "" && !/^[1-9]\d*$/.test(issueText))
      fail("invalid", `${issue} is not an issue number (use #12).`);
    const day = date?.trim() || MOCK_TODAY;
    const problem = correctionProblem(text, day);
    if (problem) fail("invalid", problem);
    const highest = Math.max(0, ...entry.list.map((c) => Number(c.id.slice(1))));
    const correction: StoredCorrection = {
      id: `c${highest + 1}`,
      date: day,
      text: text.trim(),
      item: itemId,
      issue: issueText === "" ? null : `#${issueText}`,
    };
    entry.list.push(correction);
    if (githubRule(entry.cycleId) === "auto") {
      try {
        queueCorrection(meetingId, correction, false);
      } catch {
        // A write that cannot go out yet is not an error of writing it.
      }
    }
    return correctionsView(meetingId);
  }

  async function publishCorrections(
    meetingId: string,
    ids: string[] = [],
  ): Promise<PublishedCorrections> {
    await listCorrections(meetingId);
    const entry = corrections.get(meetingId)!;
    const view = correctionsView(meetingId);
    const wanted = entry.list.filter((c) =>
      ids.length === 0
        ? view.corrections.some((v) => v.id === c.id && v.state === "local")
        : ids.includes(c.id),
    );
    if (wanted.length === 0)
      fail(
        ids.length === 0 ? "nothing_to_publish" : "not_found",
        ids.length === 0
          ? "Every correction is queued or published already."
          : "No such correction.",
      );
    let queued = 0;
    for (const c of wanted) queued += queueCorrection(meetingId, c, true);
    return { corrections: correctionsView(meetingId), queued, notes: [] };
  }

  /** The real backend's `publish_report_update`: the whole report as a new file, no note. */
  async function publishReportUpdate(meetingId: string): Promise<ReportUpdateResult> {
    const view = await drafts.methods.getDraft(meetingId);
    const cycleId = view.draft.cycle;
    if (cycleId === "_inbox")
      fail("inbox", "Meetings of the Inbox stay on this computer and are not published.");
    if (!isLocked(meetingId))
      fail(
        "not_published",
        "The meeting is not published yet: publish it, the edited report goes with it.",
      );
    const report = view.reportMarkdown;
    const mine = opsOfMeeting(meetingId);
    const seqOf = (o: OutboxOp) => Number(o.opKey.slice("report-update:".length));
    const isUpdate = (o: OutboxOp) =>
      o.kind === "commit_correction" && o.opKey.startsWith("report-update:");
    const everQueued = mine.filter(isUpdate);
    const updates = everQueued.filter((o) => o.state !== "cancelled");
    const newest = updates.sort((a, b) => seqOf(a) - seqOf(b))[updates.length - 1];
    // Without a hand edit and without an earlier update there is nothing the user wrote.
    if (!newest && !view.reportEdited) return { queued: 0, upToDate: true, notes: [] };
    if (!newest && snapshots.get(meetingId)?.markdown === report)
      return { queued: 0, upToDate: true, notes: [] };
    // The real command sends nothing and says why when the repository cannot take the file.
    const rule = githubRule(cycleId);
    if (rule === "off" || !isGithubConfigured(cycleId))
      return {
        queued: 0,
        upToDate: true,
        notes: [
          rule === "off"
            ? "GitHub is off in project settings: the updated report stays on this computer."
            : "This meeting was not published to a repository: the updated report stays on this computer.",
        ],
      };
    const commit = mine.find((o) => o.kind === "commit_meeting" && o.state !== "cancelled");
    if (!commit)
      return {
        queued: 0,
        upToDate: true,
        notes: ["The meeting is not in the repository: publish it to GitHub first."],
      };
    const lastPayload = newest ? payloads.get(newest.id) : undefined;
    if (
      newest &&
      newest.state !== "failed" &&
      lastPayload?.kind === "report-update" &&
      lastPayload.markdown === report
    )
      return { queued: 0, upToDate: true, notes: [] };
    const info = repoInfo(cycleId);
    if (info.repo.remote !== null && !info.confirmed && info.visibility !== "private")
      fail(
        "public_repo_unconfirmed",
        `The repository is ${info.visibility}, so what is published is visible to everybody: confirm publishing to it first.`,
      );
    // Keys are never reused; an update that did not go out is replaced by the newer one.
    const seq = Math.max(0, ...everQueued.map(seqOf)) + 1;
    for (const o of updates)
      if (o.state === "queued" || o.state === "failed") {
        o.state = "cancelled";
        o.nextAttemptUnixMs = null;
        o.updatedUnixMs = deps.now();
      }
    const waitFor = updates
      .filter((o) => o.state === "running" || o.state === "done")
      .sort((a, b) => seqOf(a) - seqOf(b))
      .pop();
    const queuedOp = queue(
      meetingId,
      "commit_correction",
      "github",
      `report-update:${seq}`,
      "Add the updated report to the repository",
      { kind: "report-update", seq, markdown: report },
      waitFor?.id ?? commit!.id,
    );
    if (queuedOp.created) {
      pump();
      emit();
    }
    return { queued: queuedOp.created ? 1 : 0, upToDate: !queuedOp.created, notes: [] };
  }

  async function deleteCorrection(meetingId: string, id: string): Promise<Corrections> {
    await listCorrections(meetingId);
    const entry = corrections.get(meetingId)!;
    const shown = correctionsView(meetingId).corrections.find((c) => c.id === id);
    if (!shown) fail("not_found", "No such correction.");
    if (!shown!.canDelete)
      fail(
        "correction_queued",
        "This correction was queued for publishing: it is part of the record and stays.",
      );
    entry.list = entry.list.filter((c) => c.id !== id);
    return correctionsView(meetingId);
  }

  function queue(
    meetingId: string,
    kind: OpKind,
    target: OpTarget,
    opKey: string,
    label: string,
    payload: Payload,
    afterId: number | null,
    forceRequeue = false,
  ): { op: OutboxOp; created: boolean } {
    const now = deps.now();
    const existing = ops.find((o) => o.meetingId === meetingId && o.opKey === opKey);
    if (existing) {
      if (existing.state !== "cancelled" && !forceRequeue) return { op: existing, created: false };
      if (existing.state === "running") return { op: existing, created: false };
      // A cancelled operation (or a Notion re-export) is revived: same row, fresh state.
      Object.assign(existing, {
        state: "queued" as OpState,
        attempts: 0,
        lastError: null,
        nextAttemptUnixMs: null,
        result: null,
        label,
        afterId,
        updatedUnixMs: now,
      });
      payloads.set(existing.id, payload);
      return { op: existing, created: true };
    }
    const op: OutboxOp = {
      id: nextId++,
      meetingId,
      target,
      kind,
      opKey,
      label,
      state: "queued",
      attempts: 0,
      nextAttemptUnixMs: null,
      lastError: null,
      result: null,
      afterId,
      createdUnixMs: now,
      updatedUnixMs: now,
    };
    ops.push(op);
    payloads.set(op.id, payload);
    return { op, created: true };
  }

  function buildNotionTask(snap: Snapshot, itemId: string): NotionTask | null {
    const item = snap.draft.items.find((i) => i.id === itemId && i.type === "task");
    if (!item) return null;
    const cycle = cycles.cycle(snap.cycleId);
    const assignee =
      item.assignee !== null
        ? (cycle?.participants.find((p) => p.id === item.assignee)?.name ?? item.assignee)
        : null;
    return {
      key: `bbb:v1:${snap.cycleId}:${snap.draft.meetingId}:${item.id}`,
      title: item.text,
      assignee,
      due: item.due,
      meetingUrl: null,
      cycleName: cycle?.name ?? snap.cycleId,
    };
  }

  async function publish(meetingId: string, names: string[]): Promise<PublishResult> {
    const view = await drafts.methods.getDraft(meetingId);
    if (view.hasNewDraft)
      fail(
        "new_draft_pending",
        "A newer draft waits for a decision: accept it or keep yours, then publish.",
      );
    const wanted = parseTargets(names);
    if (wanted.length === 0) fail("invalid", "Choose where to publish.");
    const preview = await plan(meetingId, wanted);
    const block = preview.blocks[0];
    if (block) fail(block.code, block.message);
    // The draft, its report and the chat text are frozen now; later edits cannot change them.
    if (!isLocked(meetingId) || !snapshots.has(meetingId)) {
      const info = repoInfo(view.draft.cycle);
      snapshots.set(meetingId, {
        draft: structuredClone(view.draft),
        cycleId: view.draft.cycle,
        github: info.github,
        api: info.api,
        markdown: view.reportMarkdown,
        headerPeople: view.headerPeople,
        chat: await drafts.methods.renderReport(meetingId, "chat"),
        screenshots: deps.screenshotCount(meetingId),
      });
    }
    const snap = snapshots.get(meetingId)!;
    // Until a commit is queued, decisions made since an earlier Publish (Discord only) count.
    if (
      !opsOfMeeting(meetingId).some((o) => o.kind === "commit_meeting" && o.state !== "cancelled")
    )
      snap.draft.statusProposals = structuredClone(view.draft.statusProposals);
    let queued = 0;
    const count = (r: { created: boolean }) => void (r.created && (queued += 1));
    let commitId: number | null =
      ops.find(
        (o) => o.meetingId === meetingId && o.kind === "commit_meeting" && o.state !== "cancelled",
      )?.id ?? null;
    if (preview.summary.commit) {
      const r = queue(
        meetingId,
        "commit_meeting",
        "github",
        "commit",
        "Add the report and transcript to the repository",
        { kind: "commit" },
        null,
      );
      count(r);
      commitId = r.op.id;
    }
    for (const i of preview.summary.issues) {
      count(
        queue(
          meetingId,
          "create_issue",
          "issues",
          `issue:${i.itemId}`,
          `Create the issue: ${i.title}`,
          {
            kind: "issue",
            itemId: i.itemId,
            title: i.title,
            assignee: i.assignee,
            due: i.due,
            details: snap.draft.items.find((x) => x.id === i.itemId)?.details,
          },
          commitId,
        ),
      );
    }
    const proposals = view.draft.statusProposals ?? [];
    for (const s of preview.summary.statuses) {
      const p = proposals.find((x) => x.id === s.proposalId)!;
      const number = Number(s.target.slice(1));
      count(
        queue(
          meetingId,
          "set_issue_state",
          "issues",
          `status:${s.proposalId}`,
          `${s.open ? "Reopen" : "Close"} issue #${number}`,
          { kind: "status", proposalId: s.proposalId, number, open: s.open, comment: p.comment },
          commitId,
        ),
      );
    }
    for (const n of preview.summary.notion) {
      const task = buildNotionTask(snap, n.itemId);
      if (!task) continue;
      count(
        queue(
          meetingId,
          "export_notion",
          "notion",
          `notion:${n.itemId}`,
          `Export to Notion: ${n.title}`,
          { kind: "notion", itemId: n.itemId, task },
          commitId,
        ),
      );
    }
    if (preview.summary.discord) {
      const discord = cycles.cycle(view.draft.cycle)?.targets.discord;
      const reference = discord?.webhook ?? "";
      const bot = discord?.bot ? structuredClone(discord.bot) : null;
      count(
        queue(
          meetingId,
          "post_discord",
          "discord",
          "discord",
          bot ? "Post the summary to Discord (bot)" : "Post the summary to Discord",
          { kind: "discord", reference, bot },
          commitId,
        ),
      );
    }
    pump();
    emit();
    return { plan: await plan(meetingId, wanted), queued };
  }

  async function reexportNotion(meetingId: string): Promise<PublishResult> {
    if (!isLocked(meetingId))
      fail("not_published", "Publish the meeting before re-exporting tasks to Notion.");
    const view = await drafts.methods.getDraft(meetingId);
    const cycle = cycles.cycle(view.draft.cycle);
    if (!cycle?.targets.notion)
      fail(
        "no_target",
        "This project has no Notion target: add one in the project settings first.",
      );
    const preview = await plan(meetingId, ["notion"]);
    const block = preview.blocks[0];
    if (block) fail(block.code, block.message);
    if (!snapshots.has(meetingId)) {
      const info = repoInfo(view.draft.cycle);
      snapshots.set(meetingId, {
        draft: structuredClone(view.draft),
        cycleId: view.draft.cycle,
        github: info.github,
        api: info.api,
        markdown: view.reportMarkdown,
        headerPeople: view.headerPeople,
        chat: await drafts.methods.renderReport(meetingId, "chat"),
        screenshots: deps.screenshotCount(meetingId),
      });
    }
    const snap = snapshots.get(meetingId)!;
    const commitId =
      ops.find(
        (o) => o.meetingId === meetingId && o.kind === "commit_meeting" && o.state !== "cancelled",
      )?.id ?? null;
    let queued = 0;
    for (const n of preview.summary.notion) {
      const task = buildNotionTask(snap, n.itemId);
      if (!task) continue;
      const r = queue(
        meetingId,
        "export_notion",
        "notion",
        `notion:${n.itemId}`,
        `Export to Notion: ${n.title}`,
        { kind: "notion", itemId: n.itemId, task },
        commitId,
        true,
      );
      if (r.created) queued += 1;
    }
    pump();
    emit();
    return { plan: await plan(meetingId, ["notion"]), queued };
  }

  // ----- secrets -----
  const apiOrDefault = (api?: string): string => {
    const a = (api ?? "").trim();
    return a === "" ? DEFAULT_API : a;
  };
  const hostOf = (api?: string): string =>
    apiHost(apiOrDefault(api)) ?? fail("invalid", "the API address must start with https://");

  function secretKindOf(ref: string): SecretKind | null {
    for (const c of cycles.listCycles()) {
      const t = cycles.cycle(c.id)?.targets;
      if (t?.discord?.webhook?.trim() === ref) return "discord";
      if (t?.discord?.bot?.token.trim() === ref) return "discord-bot";
      if (t?.notion?.token.trim() === ref) return "notion";
    }
    return referenceKindByName(ref);
  }

  const methods: PublishMethods = {
    publishingSecrets: async (): Promise<PublishingSecrets> => {
      const hosts = new Map<string, string>([[apiHost(DEFAULT_API)!, DEFAULT_API]]);
      for (const r of cycles.listRepos()) {
        const host = r.githubApi ? apiHost(r.githubApi) : null;
        if (host && r.githubApi) hosts.set(host, r.githubApi);
      }
      const seen = new Set<string>();
      const targets: PublishingSecrets["targets"] = [];
      const addTarget = (reference: string | undefined, cycleId: string, kind: SecretKind) => {
        const ref = reference?.trim();
        if (!ref || !CREDENTIAL_REFERENCE.test(ref) || seen.has(ref)) return;
        seen.add(ref);
        targets.push({
          reference: ref,
          cycleId,
          kind,
          set: targetSecrets.has(ref),
          masked: targetSecrets.get(ref) ?? null,
        });
      };
      for (const c of cycles.listCycles()) {
        const t = cycles.cycle(c.id)?.targets;
        addTarget(t?.discord?.webhook, c.id, "discord");
        addTarget(t?.discord?.bot?.token, c.id, "discord-bot");
        addTarget(t?.notion?.token, c.id, "notion");
      }
      return {
        github: [...hosts].map(([host, api]) => ({ host, api, tokenSet: tokens.has(host) })),
        targets,
      };
    },
    setGithubToken: async (token, api) => {
      const problem = tokenProblem(token);
      if (problem) fail("invalid", problem);
      tokens.add(hostOf(api));
    },
    clearGithubToken: async (api) => void tokens.delete(hostOf(api)),
    githubConnectStatus: async () => ({ configured: deviceFlow.configured }),
    githubDeviceStart: async () => {
      if (!deviceFlow.configured)
        fail(
          "not_configured",
          "GitHub sign-in is not configured in this build: use a token instead",
        );
      if (world.offline) fail("github", "Could not reach github.com: the network is offline.");
      deviceFlow.running = true;
      deviceFlow.script ??= defaultDeviceScript();
      return {
        userCode: "WDJB-MJHT",
        verificationUri: "https://github.com/login/device",
        interval: 1,
        expiresIn: 900,
      };
    },
    githubDevicePoll: async (): Promise<GithubDevicePoll> => {
      if (!deviceFlow.running)
        fail("not_found", "no GitHub connection is in progress: start again");
      const next = deviceFlow.script?.shift() ?? { state: "pending" as const };
      if (next.state === "connected") tokens.add(apiHost(DEFAULT_API)!);
      if (next.state === "connected" || next.state === "denied" || next.state === "expired") {
        deviceFlow.running = false;
        deviceFlow.script = null;
      }
      return next;
    },
    githubDeviceCancel: async () => {
      deviceFlow.running = false;
      deviceFlow.script = null;
    },
    testGithubAccess: async (cycleId) => {
      const info = repoInfo(cycleId);
      const host = apiHost(info.api ?? DEFAULT_API);
      const base = {
        ok: false,
        repo: info.github,
        host,
        tokenSet: false,
        login: null,
        visibility: null,
        canPush: null,
        hasIssues: null,
      };
      if (!info.github)
        return {
          ...base,
          message:
            "This repository is not linked to a GitHub repository: its address is not on github.com, so set the repository as owner/name.",
        };
      if (!host || !tokens.has(host))
        return { ...base, message: `No GitHub token is stored for ${host}.` };
      if (world.offline)
        return {
          ...base,
          tokenSet: true,
          message: `Could not reach ${host}: the network is offline.`,
        };
      return {
        ...base,
        ok: true,
        tokenSet: true,
        login: "demo-bot",
        visibility: world.visibility,
        canPush: true,
        hasIssues: true,
        message: "Connected to " + info.github + " as demo-bot",
      };
    },
    setGithubRepo: async (repoId, githubRepo, githubApi) => {
      const before = cycles.listRepos().find((r) => r.id === repoId);
      const name = (githubRepo ?? "").trim();
      const api = (githubApi ?? "").trim().replace(/\/+$/, "");
      const old = before ? githubIdentity(before) : null;
      const next = before
        ? githubIdentity({ ...before, githubRepo: name || null, githubApi: api || null })
        : null;
      const wellFormed = name === "" || /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(name);
      // Any change of the effective repository (also A to nothing) forgets the old issue state.
      const switching = wellFormed && old !== null && next !== old;
      if (switching) deps.repoGuard?.assertIdle(repoId);
      const saved = cycles.setGithubRepo(repoId, githubRepo, githubApi);
      if (switching) forgetRepoState(repoId);
      return saved;
    },
    previewGithubRepoChange: async (repoId, githubRepo, githubApi, creating) => {
      const before = cycles.listRepos().find((r) => r.id === repoId);
      if (!before) return fail("not_found", "this project repository is not registered");
      const name = (githubRepo ?? "").trim();
      const api = (githubApi ?? "").trim().replace(/\/+$/, "");
      const old = githubIdentity(before);
      const next = githubIdentity({ ...before, githubRepo: name || null, githubApi: api || null });
      const clears = old !== null && (creating === true || next !== old);
      return { clears, forgottenTicks: clears ? (deps.repoGuard?.tickCount(repoId) ?? 0) : 0 };
    },
    createProjectGithubRepo: async (cycleId, github) => {
      const repo = cycles.repoOf(cycleId);
      if (repo.kind === "clone")
        fail(
          "invalid",
          "a new GitHub repository can only be created for projects created in the app",
        );
      // Refused before anything is sent, like the backend.
      deps.repoGuard?.assertIdle(repo.id);
      const name = github.name.trim();
      const owner = (github.owner ?? "").trim();
      const nothing = (reason: GithubFallbackReason, message: string): GithubRepoOutcome => ({
        status: "local_only",
        reason,
        message,
        repo: null,
        url: null,
        linked: false,
      });
      const badPart = (p: string) => !/^[A-Za-z0-9_.-]+$/.test(p) || /^\.+$/.test(p);
      if (badPart(name) || name.endsWith(".git") || (owner !== "" && badPart(owner)))
        return nothing(
          "invalid_name",
          "The GitHub repository name may contain only letters, digits, - _ and ., so nothing was created.",
        );
      if (!github.confirmed)
        return nothing(
          "not_confirmed",
          "The GitHub repository was not confirmed, so nothing was created.",
        );
      const host = apiHost(DEFAULT_API);
      if (!host || !tokens.has(host))
        return nothing(
          "no_token",
          "GitHub is not connected, so no repository was created. Connect GitHub in Settings > Connectors and try again.",
        );
      const full = `${owner || "demo-user"}/${name}`;
      if (world.offline)
        return nothing(
          "failed",
          "GitHub could not be reached (cannot reach api.github.com). The project was not changed.",
        );
      if (projectRepos.has(full.toLowerCase()))
        return nothing(
          "failed",
          `${owner ? `the organization ${owner}` : "your GitHub account"} already has a repository named ${name}, or GitHub does not accept that name. The project was not changed.`,
        );
      projectRepos.add(full.toLowerCase());
      const replaced = githubIdentity(repo) !== null;
      cycles.setGithubRepo(repo.id, full, "");
      if (replaced) forgetRepoState(repo.id);
      return {
        status: "created",
        reason: null,
        message: `Created the private GitHub repository ${full} and linked it to the project.`,
        repo: full,
        url: `https://github.com/${full}`,
        linked: true,
      };
    },
    setTargetSecret: async (reference, value) => {
      const ref = reference.trim();
      if (!CREDENTIAL_REFERENCE.test(ref))
        fail("invalid", "A reference is written cred:name (letters, digits, . _ / -).");
      const kind = secretKindOf(ref);
      if (kind === "discord") {
        const parts = parseWebhook(value);
        if (typeof parts === "string") fail("invalid_webhook", `Not a Discord webhook: ${parts}`);
        targetSecrets.set(ref, maskWebhook(parts));
        emit();
        return;
      }
      if (kind === "discord-bot") {
        const problem = botTokenProblem(value);
        if (problem) fail("invalid_bot_token", problem);
        targetSecrets.set(ref, maskBotToken(value));
        emit();
        return;
      }
      if (kind === "notion") {
        const problem = notionTokenProblem(value);
        if (problem) fail("invalid_notion_token", problem);
        targetSecrets.set(ref, maskNotionToken(value));
        emit();
        return;
      }
      if (value.trim() === "" || hasControlChars(value))
        fail("invalid", "This value is not acceptable.");
      targetSecrets.set(ref, "value stored");
      emit();
    },
    clearTargetSecret: async (reference) => {
      targetSecrets.delete(reference.trim());
      emit();
    },
    testDiscordWebhook: async (reference) => {
      if (!targetSecrets.has(reference.trim()))
        return { ok: false, message: "No webhook is stored for this reference.", name: null };
      if (world.offline)
        return {
          ok: false,
          message: "Could not reach discord.com: the network is offline.",
          name: null,
        };
      return { ok: true, message: "The webhook exists.", name: "Nomad updates" };
    },
    ...integrations.methods,
    setNotionMapping: async (cycleId, dataSource, properties) => {
      const saved = await integrations.methods.setNotionMapping(cycleId, dataSource, properties);
      deps.onCyclesChanged?.();
      return saved;
    },
    setParticipantDiscord: async (cycleId, participantId, discord) => {
      const saved = await integrations.methods.setParticipantDiscord(
        cycleId,
        participantId,
        discord,
      );
      deps.onCyclesChanged?.();
      return saved;
    },
    reexportNotion,

    publishPlan: (meetingId, targets) => plan(meetingId, targets ?? []),
    publishMeeting: (meetingId, targets) => publish(meetingId, targets),
    approveMeeting,
    confirmPublicRepo: async (cycleId): Promise<PublicRepoConfirmation> => {
      const info = repoInfo(cycleId);
      if (info.key) confirmed.add(info.key);
      return { key: info.key, visibility: info.visibility, released: 0 };
    },
    outboxState: async () => state(),
    retryOutboxOp: async (id) => {
      const now = deps.now();
      const retry = (o: OutboxOp) => {
        if (o.state === "failed")
          Object.assign(o, {
            state: "queued",
            attempts: 0,
            lastError: null,
            nextAttemptUnixMs: null,
          });
        else if (o.state === "queued") o.nextAttemptUnixMs = now;
        else fail("invalid", `the operation ${o.id} is not waiting`);
        o.updatedUnixMs = now;
      };
      if (id === undefined) {
        for (const o of ops) if (o.state === "failed" || o.state === "queued") retry(o);
      } else {
        const op = ops.find((o) => o.id === id) ?? fail("invalid", `no operation ${id}`);
        retry(op);
      }
      offlineGroups.clear();
      pump();
      emit();
      return state();
    },
    cancelOutboxOp: async (id) => {
      const op =
        ops.find((o) => o.id === id) ?? fail("not_found", "This operation does not exist.");
      if (op.state === "running") fail("busy", "The operation is running; wait for it to finish.");
      if (op.state === "done" || op.state === "cancelled")
        fail("invalid", "Only a waiting or failed operation can be cancelled.");
      // Only a waiting or failed operation gets here, and those never lock the draft.
      settle(op, { state: "cancelled" });
      return state();
    },
    cycleTasks: async (cycleId): Promise<CycleTasks> => {
      const repo = cycles.repoOf(cycleId);
      const cache = caches.get(repo.id) ?? null;
      const github = repo.githubRepo ?? null;
      const api = repo.githubApi ?? null;
      const issues = cache?.issues ?? [];
      // As the application: an issue ticked off here is done before GitHub has closed it.
      const isDone = (i: FakeIssue) =>
        i.state === "closed" || (deps.isTicked?.(cycleId, `#${i.number}`) ?? false);
      return {
        cycleId,
        repo: github,
        asOf: cache?.asOf ?? null,
        open: github ? issues.filter((i) => !isDone(i)).map((i) => taskOf(i, github, api)) : [],
        done: github ? issues.filter(isDone).map((i) => taskOf(i, github, api)) : [],
      };
    },
    listCorrections,
    addCorrection,
    publishCorrections,
    publishMeetingUpdate,
    publishReportUpdate,
    deleteCorrection,
    onOutboxChanged: (cb): Promise<Unsubscribe> => {
      const entry = { cb };
      listeners.add(entry);
      return Promise.resolve(() => void listeners.delete(entry));
    },
  };

  const hooks: MockHooks = {
    ...integrations.hooks,
    setGithubConnect: ({ configured, script }) => {
      if (configured !== undefined) deviceFlow.configured = configured;
      if (script) deviceFlow.script = structuredClone(script);
    },
    setOffline: (offline) => {
      world.offline = offline;
      if (!offline) {
        // The network is back: what waited for it runs at the next tick.
        offlineGroups.clear();
        const now = deps.now();
        for (const o of ops)
          if (o.state === "queued" && o.lastError !== null) o.nextAttemptUnixMs = now;
        pump();
      }
      emit();
    },
    closeIssue: (n) => {
      const i = world.issues.find((x) => x.number === n);
      if (i) i.state = "closed";
    },
    archiveIssue: (n) => {
      const i = world.issues.find((x) => x.number === n);
      if (!i) return;
      i.state = "closed";
      archivedIssues.add(n);
    },
    reopenIssue: (n) => {
      const i = world.issues.find((x) => x.number === n);
      if (i) i.state = "open";
      archivedIssues.delete(n);
    },
    setVisibility: (v) => void (world.visibility = v),
    failOp: (id) => {
      const op = ops.find((o) => o.id === id);
      if (op) settle(op, { state: "failed", lastError: "made to fail", nextAttemptUnixMs: null });
    },
    issues: () => structuredClone(world.issues),
    discordPosts: () => structuredClone(world.discord),
    nextContext: (cycleId) => {
      const cache = caches.get(cycles.repoOf(cycleId).id);
      return (cache?.issues ?? [])
        .filter((i) => i.meeting !== null && i.state === "open")
        .map((i) => ({ text: i.title, issue: `#${i.number}` }));
    },
    remoteTopics: () => structuredClone(world.remoteTopics ?? []),
    setTopicsUnknown: (unknown) => void (world.topicsUnknown = unknown),
    issueComments: (n) => world.comments.filter((c) => c.issue === n).map((c) => c.text),
    correctionFiles: () => world.correctionFiles.map(({ path, text }) => ({ path, text })),
    nextCorrections: (cycleId) => {
      const out: { text: string; item: string | null; issue: string | null; date: string }[] = [];
      for (const [meetingId, entry] of corrections) {
        if (entry.cycleId !== cycleId) continue;
        const items = snapshots.get(meetingId)?.draft.items ?? [];
        for (const c of entry.list)
          out.push({
            text: c.text,
            item: items.find((i) => i.id === c.item)?.text ?? null,
            issue: c.issue,
            date: c.date,
          });
      }
      return out.sort((a, b) => b.date.localeCompare(a.date));
    },
  };

  return { methods, hooks, isLocked, isSending, reservedItemIds, refreshIssues };
}
