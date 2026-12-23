// Hand-edited report texts must not be lost, overwrite a newer text or be sent late.

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import type { Backend } from "../ipc/backend";
import { createMockBackend } from "../ipc/mock";
import { createMockDrafts } from "../ipc/mock-drafts";
import type { DraftView } from "../ipc/types";
import { DraftEditor } from "./DraftEditor";
import { type AutosavedText, type FailedSaves, useAutosavedText } from "./useAutosavedText";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.useFakeTimers();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

async function advance(ms = 0) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

const view = (patch: Partial<DraftView> = {}): DraftView => ({
  draft: {
    meetingId: "m1",
    cycle: "NOMAD",
    date: "2026-11-13",
    language: "en",
    mode: "fixed",
    template: null,
    meetingType: null,
    sections: [],
    summary: "Summary.",
    items: [],
    warnings: [],
  },
  reportMarkdown: "# Report",
  hasNewDraft: false,
  participants: [],
  headerPeople: [],
  recorderUnnamed: false,
  transcriptPresent: false,
  reportWarning: null,
  reportEdited: false,
  neutralEdited: false,
  locked: false,
  ...patch,
});

function button(name: string) {
  const found = [...host.querySelectorAll("button")].find((b) => b.textContent?.trim() === name);
  if (!found) throw new Error(`no button "${name}"`);
  return found;
}

async function click(name: string) {
  await act(async () => button(name).click());
  await advance();
}

const area = () => host.querySelector("textarea")!;

async function type(value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(area(), value);
    area().dispatchEvent(new Event("input", { bubbles: true }));
  });
}

/** The editor on its rendered report, over a draft the test controls. */
async function openReport(initial: DraftView) {
  const backend = createMockBackend();
  const getDraft = vi.spyOn(backend, "getDraft").mockResolvedValue(initial);
  const save = vi.spyOn(backend, "saveReportMarkdown").mockImplementation(async (_, text) => {
    return { ...initial, reportMarkdown: text, reportEdited: true };
  });
  const listeners: ((id: string) => void)[] = [];
  backend.onDraftChanged = async (cb) => {
    listeners.push(cb);
    return () => {};
  };
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <DraftEditor meetingId="m1" onOpenTranscript={() => {}} onOpenQueue={() => {}} />
      </BackendProvider>,
    );
  });
  await advance();
  await click("Rendered report");
  return { backend, getDraft, save, changed: () => listeners.forEach((cb) => cb("m1")) };
}

const newer = view({ hasNewDraft: true });
const accepted = view({ reportMarkdown: "# New report" });

describe("accepting a newer draft", () => {
  it("is not overwritten by what was typed just before", async () => {
    const { backend, save } = await openReport(newer);
    const accept = vi.spyOn(backend, "acceptNewDraft").mockResolvedValue(accepted);
    await type("# Typed");
    await click("Accept new draft");
    await advance(1000);
    expect(save).toHaveBeenCalledTimes(1);
    expect(save.mock.invocationCallOrder[0]).toBeLessThan(accept.mock.invocationCallOrder[0]);
    expect(area().value).toBe("# New report");
  });

  it("drops an edit that could not be saved", async () => {
    const { backend, save } = await openReport(newer);
    vi.spyOn(backend, "acceptNewDraft").mockResolvedValue(accepted);
    save.mockRejectedValue({ code: "io", message: "disk full" });
    await type("# Typed");
    await advance(500);
    await click("Accept new draft");
    expect(area().value).toBe("# New report");
    save.mockClear();
    await click("Items");
    expect(save).not.toHaveBeenCalled();
  });
});

describe("the hand-edited report", () => {
  it("is saved as soon as the focus leaves it, so that publishing finds it", async () => {
    const { save } = await openReport(view());
    await type("# Typed");
    await act(async () => {
      area().focus();
      area().blur();
    });
    expect(save).toHaveBeenCalledWith("m1", "# Typed");
  });

  it("is not exported when it could not be saved", async () => {
    const { backend, save } = await openReport(view());
    const exported = vi.spyOn(backend, "saveMeetingNoteAs");
    save.mockRejectedValue({ code: "io", message: "disk full" });
    await type("# Typed");
    await click("Download note (.md)");
    expect(exported).not.toHaveBeenCalled();
  });

  it("cannot be changed while the meeting is being sent", async () => {
    await openReport(view({ locked: true, reportEdited: true }));
    expect(area().readOnly).toBe(true);
    expect(button("Reset to generated report").disabled).toBe(true);
  });

  it("stays marked as edited when an older read answers late", async () => {
    const { getDraft, changed } = await openReport(view());
    let answer: (next: DraftView) => void = () => {};
    getDraft.mockImplementationOnce(() => new Promise((resolve) => (answer = resolve)));
    getDraft.mockResolvedValue(view({ reportEdited: true, reportMarkdown: "# Typed" }));
    await act(async () => changed());
    await type("# Typed");
    await advance(500);
    await act(async () => answer(view()));
    await advance();
    expect(host.textContent).toContain("You edited this report by hand");
    expect(area().value).toBe("# Typed");
  });

  it("cannot be copied before it is loaded", async () => {
    const { backend } = await openReport(view());
    vi.spyOn(backend, "renderReport").mockReturnValue(new Promise(() => {}));
    await click("Neutral summary");
    expect(button("Copy").disabled).toBe(true);
  });
});

describe("useAutosavedText", () => {
  let hook: AutosavedText;

  function Harness(props: {
    source: string | null;
    failed: FailedSaves;
    save: (text: string) => Promise<DraftView>;
  }) {
    const text = useAutosavedText({
      meetingId: "m1",
      label: "edit",
      onViewUpdated: () => {},
      onSaveError: () => {},
      ...props,
    });
    hook = text;
    return null;
  }

  it.each(["V2", "V0"])("forgets an older failed save once %s is what was left", async (last) => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const failed: FailedSaves = new Map();
    let fail: (error: unknown) => void = () => {};
    const save = vi
      .fn<(text: string) => Promise<DraftView>>()
      .mockImplementationOnce(() => new Promise((_, reject) => (fail = reject)))
      .mockResolvedValue(view());
    await act(async () => root.render(<Harness source="V0" failed={failed} save={save} />));
    await act(async () => hook.change("V1"));
    await advance(500);
    await act(async () => hook.change(last));
    await act(async () => root.unmount());
    await act(async () => fail({ code: "io", message: "disk full" }));
    await advance();
    expect(failed.size).toBe(0);
    root = createRoot(host);
  });

  it("puts back a failed edit that emptied the text and saves it", async () => {
    const failed: FailedSaves = new Map([["m1", { text: "", message: "Not saved." }]]);
    const save = vi.fn(async () => view());
    await act(async () => root.render(<Harness source={null} failed={failed} save={save} />));
    await act(async () => root.render(<Harness source="Generated" failed={failed} save={save} />));
    expect(hook.text).toBe("");
    await advance(500);
    expect(save).toHaveBeenCalledWith("");
  });
});

describe("the mock drafts", () => {
  it("refuse to change the texts while the meeting is being sent", async () => {
    let sending = false;
    const drafts = createMockDrafts(
      { cycle: () => undefined, template: () => undefined } as never,
      () => true,
      () => false,
      () => sending,
    );
    drafts.create("m1", { cycleId: "NOMAD" } as never);
    sending = true;
    const calls: (keyof Backend & keyof typeof drafts.methods)[] = [
      "saveReportMarkdown",
      "saveNeutralSummary",
      "resetReportMarkdown",
      "resetNeutralSummary",
    ];
    for (const name of calls) {
      const call = drafts.methods[name] as (id: string, text: string) => Promise<unknown>;
      await expect(call("m1", "x")).rejects.toMatchObject({ code: "publishing_now" });
    }
  });
});
