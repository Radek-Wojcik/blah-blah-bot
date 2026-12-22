/** View-model logic of the briefing screen: wording and small calculations, no React. */
import type { Briefing, BriefingTask } from "./ipc/types";

export function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** Whole days from `from` to `to`, both `YYYY-MM-DD` (negative when `to` is earlier). */
export function daysBetween(from: string, to: string): number {
  const ms = (d: string) => {
    const [y, m, day] = d.split("-").map(Number);
    return Date.UTC(y, m - 1, day);
  };
  return Math.round((ms(to) - ms(from)) / 86_400_000);
}

/** The due date as the task row shows it: `Due 2026-11-20`, `Overdue by 3 days (2026-11-10)`, `No due date`. */
export function dueLabel(task: Pick<BriefingTask, "due" | "overdue">, today: string): string {
  if (task.due === null) return "No due date";
  if (task.overdue) {
    const days = Math.max(1, daysBetween(task.due, today));
    return `Overdue by ${plural(days, "day", "days")} (${task.due})`;
  }
  return task.due === today ? "Due today" : `Due ${task.due}`;
}

/**
 * Where a task comes from: `Issue #12`, `Meeting 2026-11-06`, `Meeting 2026-11-06 · issue #12`,
 * `Not published yet` (a task of a local draft).
 */
export function sourceLabel(task: Pick<BriefingTask, "source" | "issue" | "meeting">): string {
  if (task.source === "issue") return task.issue === null ? "Issue" : `Issue #${task.issue}`;
  if (task.source === "draft") return "Not published yet";
  const meeting = task.meeting === null ? "Meeting" : `Meeting ${task.meeting}`;
  return task.issue === null ? meeting : `${meeting} · issue #${task.issue}`;
}

/** Stable key used to hide/dismiss a task across Urgent briefing and All tasks views. */
export function taskDismissKey(task: Pick<BriefingTask, "id" | "issue">): string {
  return task.issue !== null ? `#${task.issue}` : task.id;
}

/**
 * The done tasks to list as recently done: `done` without the ones archived (done before the
 * newest processed meeting) and the dismissed ones. The full `done` list stays the source of
 * the done state of draft items.
 */
export function recentDone(
  b: Pick<Briefing, "done"> | null,
  dismissed: ReadonlySet<string>,
): BriefingTask[] {
  if (!b) return [];
  // The dismiss key is the one of `taskDismissKey` (BriefingPanels), which imports this module.
  return b.done.filter(
    (t) => !t.archived && !dismissed.has(t.issue !== null ? `#${t.issue}` : t.id),
  );
}

/** Whether the last update of the briefing did not reach the remote. */
export function updateFailed(b: Pick<Briefing, "offline" | "pull">): boolean {
  return b.offline || b.pull === "failed";
}

/**
 * The answer of a refresh, with the topics already on screen for the same project kept when the
 * refresh failed and brought none.
 */
export function keepTopics(previous: Briefing | null, next: Briefing): Briefing {
  if (!updateFailed(next) || next.topics.length > 0) return next;
  if (previous?.cycleId !== next.cycleId || previous.topics.length === 0) return next;
  return { ...next, topics: previous.topics };
}

/** `7 open tasks, 2 overdue · 3 open topics` */
export function summaryLine(b: Pick<Briefing, "openCount" | "overdueCount" | "topics">): string {
  const tasks = plural(b.openCount, "open task", "open tasks");
  const overdue = b.overdueCount > 0 ? `, ${b.overdueCount} overdue` : "";
  return `${tasks}${overdue} · ${plural(b.topics.length, "open topic", "open topics")}`;
}

export type StatusTone = "ok" | "stale";

/**
 * The line under the title: how fresh what is shown is. A clone always says "State as of <date>";
 * a failed update says why and keeps the date, an update that was skipped because of
 * uncommitted cycle edits says that.
 */
export function statusLine(
  b: Pick<Briefing, "hasRemote" | "stateAsOf" | "offline" | "error" | "pull">,
  refreshing: boolean,
): { text: string; tone: StatusTone } {
  if (!b.hasRemote) {
    const issues = b.stateAsOf ? ` Issues as of ${b.stateAsOf}.` : "";
    return { text: `Local repository, nothing to update.${issues}`, tone: "ok" };
  }
  const asOf = b.stateAsOf ? `State as of ${b.stateAsOf}` : "State as of an unknown date";
  if (updateFailed(b)) {
    const why = b.error ? `: ${b.error}` : "";
    return { text: `${asOf}. Could not update${why}`, tone: "stale" };
  }
  if (b.pull === "skippedDirty") {
    return {
      text: `${asOf}. Not updated: project files have changes that are not committed.`,
      tone: "stale",
    };
  }
  if (refreshing) return { text: `${asOf}. Updating from the remote…`, tone: "ok" };
  if (b.stateAsOf === null) return { text: "Not pulled yet.", tone: "stale" };
  const result = b.pull === "updated" ? " Updated just now." : "";
  return { text: `${asOf}.${result}`, tone: "ok" };
}
