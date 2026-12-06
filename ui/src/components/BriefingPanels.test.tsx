import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type { BriefingTask, Topic } from "../ipc/types";
import { BriefingTaskRow, CollapsibleDoneList, TopicList } from "./BriefingPanels";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

function topic(n: number): Topic {
  return { id: `t${n}`, text: `Topic ${n}`, status: "open", openedIn: "2026-01-01" };
}

function doneTask(n: number): BriefingTask {
  return {
    id: `d${n}`,
    text: `Done ${n}`,
    due: null,
    overdue: false,
    source: "meeting",
    issue: null,
    url: null,
    meeting: null,
  };
}

describe("TopicList", () => {
  it("shows five topics and puts the rest under a numbered overflow list", () => {
    act(() =>
      root.render(<TopicList topics={Array.from({ length: 8 }, (_, i) => topic(i + 1))} />),
    );
    const main = host.querySelector('ol[aria-label="Open topics"]')!;
    expect(main.querySelectorAll("li")).toHaveLength(5);
    const summary = host.querySelector("details summary")!;
    expect(summary.textContent).toBe("Show 3 more topics");
    const more = host.querySelector('ol[aria-label="More open topics"]')!;
    expect(more.querySelectorAll("li")).toHaveLength(3);
    expect(more.querySelector(".task-index")!.textContent).toBe("6.");
  });

  it("reports a ticked addressed checkbox with the topic id", () => {
    const calls: [string, boolean][] = [];
    act(() =>
      root.render(
        <TopicList
          topics={[topic(1), topic(2)]}
          onToggleAddressed={(id, addressed) => calls.push([id, addressed])}
        />,
      ),
    );
    const boxes = host.querySelectorAll<HTMLInputElement>('input[type="checkbox"]');
    expect(boxes).toHaveLength(2);
    act(() => boxes[1].click());
    expect(calls).toEqual([[topic(2).id, true]]);
  });
});

describe("CollapsibleDoneList", () => {
  const render = (count: number, resetKey: string) =>
    root.render(
      <CollapsibleDoneList
        items={Array.from({ length: count }, (_, i) => doneTask(i + 1))}
        ariaLabel="Done list"
        resetKey={resetKey}
        renderItem={(t, idx) => (
          <BriefingTaskRow
            key={t.id}
            item={{ task: t, assignee: "A" }}
            index={idx}
            today="2026-01-01"
            done
          />
        )}
      />,
    );

  it("paginates by ten and resets when the project changes", () => {
    act(() => render(25, "A"));
    expect(host.querySelectorAll("li")).toHaveLength(10);
    const more = () =>
      Array.from(host.querySelectorAll("button")).find(
        (b) => b.textContent === "Show 15 more done",
      );
    act(() => more()!.click());
    expect(host.querySelectorAll("li")).toHaveLength(20);
    act(() => render(25, "B"));
    expect(host.querySelectorAll("li")).toHaveLength(10);
  });

  it("labels the done checkbox as reopening the task", () => {
    act(() => render(1, "A"));
    expect(host.querySelector("input[type=checkbox]")!.getAttribute("aria-label")).toBe(
      'Mark "Done 1" as open',
    );
  });
});
