import { useState } from "react";
import { dueLabel, plural, sourceLabel, taskDismissKey } from "../briefing";
import type { Briefing, BriefingTask, CycleTask } from "../ipc/types";

import { ExternalLink } from "../views/ExternalLink";

type BriefingTopic = Briefing["topics"][number];

export const TASKS_INITIAL_LIMIT = 5;
export const DONE_INITIAL_LIMIT = 10;
export const TOPICS_INITIAL_LIMIT = 5;

export interface TaskWithOwner {
  task: BriefingTask;
  assignee: string;
}

/** Allow only http/https URLs before rendering external anchor hrefs. */
export function isSafeHttpUrl(url: string | null | undefined): url is string {
  if (!url) return false;
  try {
    const parsed = new URL(url);
    return parsed.protocol === "https:" || parsed.protocol === "http:";
  } catch {
    return false;
  }
}

/** Sort open briefing tasks by urgency: overdue first, then earliest due date, then text. */
export function sortTasksByUrgency(briefing: Briefing): TaskWithOwner[] {
  const items: TaskWithOwner[] = [];
  for (const g of briefing.groups) {
    for (const task of g.tasks) {
      items.push({ task, assignee: g.name });
    }
  }
  return items.sort((a, b) => {
    if (a.task.overdue !== b.task.overdue) return a.task.overdue ? -1 : 1;
    if (a.task.due !== b.task.due) {
      if (a.task.due === null) return 1;
      if (b.task.due === null) return -1;
      return a.task.due.localeCompare(b.task.due);
    }
    return a.task.text.localeCompare(b.task.text);
  });
}

/** Task-only summary chip text (no open topics count): e.g. `7 open tasks, 2 overdue`. */
export function tasksSummaryLine(openCount: number, overdueCount: number): string {
  const tasks = plural(openCount, "open task", "open tasks");
  const overdue = overdueCount > 0 ? `, ${overdueCount} overdue` : "";
  return `${tasks}${overdue}`;
}

export { taskDismissKey };

function dismissedStorageKey(cycleId: string): string {
  return `bbb.dismissedTasks.${cycleId}`;
}

export function loadDismissedTasks(cycleId: string): Set<string> {
  try {
    const raw = window.localStorage.getItem(dismissedStorageKey(cycleId));
    if (!raw) return new Set();
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(parsed.filter((v): v is string => typeof v === "string"));
  } catch {
    return new Set();
  }
}

export function saveDismissedTasks(cycleId: string, keys: ReadonlySet<string>): void {
  try {
    if (keys.size === 0) {
      window.localStorage.removeItem(dismissedStorageKey(cycleId));
    } else {
      window.localStorage.setItem(dismissedStorageKey(cycleId), JSON.stringify([...keys]));
    }
  } catch {
    // Ignore storage errors (e.g., private mode / quota).
  }
}

/** Numbered open topics list with "addressed" checkboxes, initial limit, and collapsible overflow. */
export function TopicList({
  topics,
  initialLimit = TOPICS_INITIAL_LIMIT,
  onToggleAddressed,
  offline = false,
}: {
  topics: BriefingTopic[];
  initialLimit?: number;
  onToggleAddressed?: (topicId: string, addressed: boolean) => void;
  /** The last update failed, so an empty list may only mean that nothing could be loaded. */
  offline?: boolean;
}) {
  if (topics.length === 0) {
    return (
      <p className="empty">
        {offline
          ? "Could not load discussion topics while offline."
          : "No open discussion topics right now."}
      </p>
    );
  }
  const top = topics.slice(0, initialLimit);
  const extra = topics.slice(initialLimit);
  const renderTopic = (t: BriefingTopic, idx: number) => (
    <li key={t.id} className="cycle-row">
      <span className="task-index" aria-hidden="true">
        {idx + 1}.
      </span>
      <label className="check task-check">
        <input
          type="checkbox"
          checked={false}
          aria-label={`Mark "${t.text}" as addressed`}
          onChange={(e) => onToggleAddressed?.(t.id, e.target.checked)}
        />
      </label>
      <div className="cycle-main">
        <span className="cycle-name">{t.text}</span>
        <span className="person-meta">Raised in meeting {t.openedIn}</span>
      </div>
    </li>
  );

  return (
    <>
      <ol className="cycle-rows" aria-label="Open topics">
        {top.map((t, i) => renderTopic(t, i))}
      </ol>
      {extra.length > 0 && (
        <details className="brief-done">
          <summary>
            Show {extra.length} more {extra.length === 1 ? "topic" : "topics"}
          </summary>
          <ol className="cycle-rows" start={initialLimit + 1} aria-label="More open topics">
            {extra.map((t, i) => renderTopic(t, initialLimit + i))}
          </ol>
        </details>
      )}
    </>
  );
}

/** Single briefing task row with top-to-bottom numbering, checkbox, OPEN/DONE badge, issue #, and optional remove button. */
export function BriefingTaskRow({
  item,
  index,
  today,
  done = false,
  onToggleDone,
  onRemove,
}: {
  item: TaskWithOwner;
  index: number;
  today: string;
  done?: boolean;
  onToggleDone?: (taskKey: string, nextDone: boolean) => void;
  onRemove?: (dismissKey: string) => void;
}) {
  const { task, assignee } = item;
  const safeUrl = isSafeHttpUrl(task.url) ? task.url : null;
  const closedText =
    done && task.closedByMeeting ? `Closed by meeting ${task.closedByMeeting}` : null;
  const dismissKey = taskDismissKey(task);

  return (
    <li className={task.overdue && !done ? "cycle-row brief-overdue" : "cycle-row"}>
      <span className="task-index" aria-hidden="true">
        {index}.
      </span>
      <label className="check task-check">
        <input
          type="checkbox"
          checked={Boolean(done)}
          aria-label={done ? `Mark "${task.text}" as open` : `Mark "${task.text}" done`}
          onChange={(e) => onToggleDone?.(task.id, e.target.checked)}
        />
      </label>
      <div className="cycle-main">
        <span className="cycle-name task-name-row">
          <span className={done ? "badge badge-job-done" : "badge badge-job-running"}>
            {done ? "Done" : "Open"}
          </span>
          {task.issue !== null &&
            (safeUrl ? (
              <ExternalLink className="task-issue-num" href={safeUrl}>
                #{task.issue}
              </ExternalLink>
            ) : (
              <span className="task-issue-num">#{task.issue}</span>
            ))}
          <span className={done ? "brief-done-text" : undefined}>{task.text}</span>
        </span>
        <span className="person-meta">
          {assignee}
          {" · "}
          {done ? sourceLabel(task) : `${dueLabel(task, today)} · ${sourceLabel(task)}`}
          {closedText && ` · ${closedText}`}
        </span>
      </div>
      <div className="task-row-actions">
        {safeUrl && (
          <ExternalLink className="btn btn-small btn-ghost" href={safeUrl}>
            Issue
          </ExternalLink>
        )}
        {onRemove && (
          <button
            type="button"
            className="icon-btn task-remove-btn"
            aria-label={`Remove "${task.text}"`}
            title="Remove from list"
            onClick={() => onRemove(dismissKey)}
          >
            ×
          </button>
        )}
      </div>
    </li>
  );
}

/** Single GitHub issue row in "All tasks" mode with numbering, checkbox, OPEN/DONE badge, issue #, and remove button. */
export function CycleIssueRow({
  task,
  index,
  done,
  onToggleDone,
  onRemove,
}: {
  task: CycleTask;
  index: number;
  done: boolean;
  onToggleDone?: (taskKey: string, nextDone: boolean) => void;
  onRemove?: (dismissKey: string) => void;
}) {
  const safeUrl = isSafeHttpUrl(task.url) ? task.url : null;
  const issueKey = `#${task.number}`;

  return (
    <li className="cycle-row">
      <span className="task-index" aria-hidden="true">
        {index}.
      </span>
      <label className="check task-check">
        <input
          type="checkbox"
          checked={done}
          aria-label={
            done ? `Mark issue #${task.number} as open` : `Mark issue #${task.number} done`
          }
          onChange={(e) => onToggleDone?.(issueKey, e.target.checked)}
        />
      </label>
      <div className="cycle-main">
        <span className="cycle-name task-name-row">
          <span className={done ? "badge badge-job-done" : "badge badge-job-running"}>
            {done ? "Done" : "Open"}
          </span>
          {safeUrl ? (
            <ExternalLink className="task-issue-num" href={safeUrl}>
              #{task.number}
            </ExternalLink>
          ) : (
            <span className="task-issue-num">#{task.number}</span>
          )}
          <span className={done ? "brief-done-text" : undefined}>{task.title}</span>
        </span>
        {(task.assignee || task.meeting) && (
          <span className="person-meta">
            {[task.assignee, task.meeting ? `Meeting ${task.meeting}` : null]
              .filter(Boolean)
              .join(" · ")}
          </span>
        )}
      </div>
      <div className="task-row-actions">
        {safeUrl && (
          <ExternalLink className="btn btn-small btn-ghost" href={safeUrl}>
            Issue
          </ExternalLink>
        )}
        {onRemove && (
          <button
            type="button"
            className="icon-btn task-remove-btn"
            aria-label={`Remove issue #${task.number}`}
            title="Remove from list"
            onClick={() => onRemove(issueKey)}
          >
            ×
          </button>
        )}
      </div>
    </li>
  );
}

/**
 * Collapsible Done section with a limit of 10 visible items and a scrollable container. With
 * `isArchived`, archived items move to a collapsed "Archived" block of their own below the
 * "Recently done" ones; the heading still counts all of them.
 */
export function CollapsibleDoneList<T>({
  items,
  ariaLabel,
  renderItem,
  limit = DONE_INITIAL_LIMIT,
  resetKey,
  isArchived,
  archivedAriaLabel,
}: {
  items: T[];
  ariaLabel: string;
  renderItem: (item: T, index: number) => React.ReactNode;
  limit?: number;
  /** Changing this value (e.g. the project id) collapses the list back to the first page. */
  resetKey?: string;
  isArchived?: (item: T) => boolean;
  archivedAriaLabel?: string;
}) {
  const [visibleCount, setVisibleCount] = useState(limit);
  const [archivedCount, setArchivedCount] = useState(limit);
  const [prevResetKey, setPrevResetKey] = useState(resetKey);
  if (prevResetKey !== resetKey) {
    setPrevResetKey(resetKey);
    setVisibleCount(limit);
    setArchivedCount(limit);
  }
  if (items.length === 0) return null;
  const archived = isArchived ? items.filter((item) => isArchived(item)) : [];
  const recent = isArchived ? items.filter((item) => !isArchived(item)) : items;

  const page = (list: T[], count: number, label: string, showMore: () => void) => {
    const visible = list.slice(0, count);
    const remaining = list.length - visible.length;
    return (
      <>
        <ol className="cycle-rows" aria-label={label}>
          {visible.map((item, i) => renderItem(item, i + 1))}
        </ol>
        {remaining > 0 && (
          <div className="actions" style={{ marginTop: 6 }}>
            <button type="button" className="btn btn-small btn-ghost" onClick={showMore}>
              Show {remaining} more done
            </button>
          </div>
        )}
      </>
    );
  };

  return (
    <details className="brief-done">
      <summary>Done ({items.length})</summary>
      <div className="brief-done-scroll">
        {archived.length > 0 && recent.length > 0 && <p className="brief-status">Recently done</p>}
        {recent.length > 0 &&
          page(recent, visibleCount, ariaLabel, () => setVisibleCount((n) => n + limit))}
        {archived.length > 0 && (
          <details className="brief-done">
            <summary>Archived ({archived.length})</summary>
            {page(archived, archivedCount, archivedAriaLabel ?? `Archived: ${ariaLabel}`, () =>
              setArchivedCount((n) => n + limit),
            )}
          </details>
        )}
      </div>
    </details>
  );
}
