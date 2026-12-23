import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import type { Backend } from "../ipc/backend";
import type { ModelsProgress } from "../ipc/types";
import { createMockBackend } from "../ipc/mock";
import { Main } from "./Main";
import { SettingsView, type SettingsTab } from "./Settings";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

async function flush(ticks = 6) {
  for (let i = 0; i < ticks; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

async function mount(backend: Backend, initialTab?: SettingsTab) {
  await act(async () => {
    root.render(
      <BackendProvider value={backend}>
        <SettingsView initialTab={initialTab} />
      </BackendProvider>,
    );
  });
  await flush();
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

function setSelectValue(select: HTMLSelectElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!;
  setter.call(select, value);
  select.dispatchEvent(new Event("change", { bubbles: true }));
}

async function clickTab(label: string) {
  const tabs = Array.from(host.querySelectorAll<HTMLButtonElement>('[role="tab"]'));
  const target = tabs.find((b) => b.textContent?.trim() === label);
  if (!target) throw new Error(`Tab not found: ${label}`);
  await act(async () => {
    target.click();
  });
  await flush();
}

function buttonByText(text: string, container: ParentNode = host): HTMLButtonElement {
  const found = Array.from(container.querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent?.trim() === text,
  );
  if (!found) throw new Error(`Button not found: ${text}`);
  return found;
}

function inputByLabel(labelPrefix: string, container: ParentNode = host): HTMLInputElement {
  const label = Array.from(container.querySelectorAll<HTMLLabelElement>("label")).find((l) =>
    l.textContent?.trim().startsWith(labelPrefix),
  );
  const input =
    (label?.htmlFor
      ? host.querySelector<HTMLInputElement>(`#${CSS.escape(label.htmlFor)}`)
      : null) ?? label?.querySelector("input");
  if (!input) throw new Error(`Input not found for label: ${labelPrefix}`);
  return input;
}

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

describe("SettingsView", () => {
  it("switches across all 6 tabs and renders each section cleanly", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await mount(backend);

    expect(host.querySelector(".settings-shell")).not.toBeNull();
    expect(host.querySelectorAll('[role="tab"]').length).toBe(6);
    expect(host.textContent).toContain("Auto-detect models on disk");

    await clickTab("Connectors");
    expect(host.textContent).toContain("GitHub Token");
    expect(host.textContent).toContain("Hugging Face Token");
    expect(host.textContent).toContain("External / Cloud LLM API Keys");
    expect(host.textContent).toContain("no global Discord webhook here");
    expect(host.textContent).toContain("309237746688");
    expect(host.textContent).toContain("Install Link");
    expect(host.textContent).toContain("None");
    expect(host.querySelector('input[placeholder*="discord.com/api/webhooks"]')).toBeNull();

    await clickTab("When to publish");
    expect(host.textContent).toContain("When to publish");
    expect(host.textContent).toContain("Default for all projects");

    await clickTab("Preferences");
    expect(host.textContent).toContain(
      "Automatically save meeting notes & transcripts to a local folder",
    );
    expect(host.textContent).toContain("Detection");
    expect(host.textContent).toContain("Browser extension");

    await clickTab("Processing");
    expect(host.textContent).toContain("GPU guard thresholds");
    expect(host.textContent).toContain("Keep audio after processing");
    expect(host.textContent).toContain("Worker Python environment");

    await clickTab("Voice Profiles");
    expect(host.textContent).toContain("Add voice profile manually");
    expect(host.textContent).toContain("Voice profiles");
  });

  it("opens and closes HelpPopover when clicking ? buttons", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await mount(backend, "models");

    const helpBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Help: Context size"]',
    );
    expect(helpBtn).not.toBeNull();
    expect(helpBtn!.getAttribute("aria-expanded")).toBe("false");

    await act(async () => {
      helpBtn!.click();
    });
    expect(helpBtn!.getAttribute("aria-expanded")).toBe("true");
    const card = document.querySelector(".help-popover-card");
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("16384");

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(document.querySelector(".help-popover-card")).toBeNull();
  });

  it("prompts UnsavedDialog when leaving a dirty tab and supports Discard and Save", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveProcessingSettings");
    await mount(backend, "processing");

    const utilInput = inputByLabel("Max GPU utilization (%)");
    await act(async () => {
      setInputValue(utilInput, "55");
    });
    await flush();

    // UnsavedBar is visible before navigating away.
    expect(host.querySelector(".unsaved-bar")).not.toBeNull();

    // Attempting to switch tabs opens UnsavedDialog.
    await clickTab("Connectors");
    const dialog = host.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog!.textContent).toContain("You have unsaved changes");

    // Cancel keeps us on Processing with our edit intact.
    await act(async () => {
      buttonByText("Cancel", dialog!).click();
    });
    expect(host.querySelector('[role="dialog"]')).toBeNull();
    expect(inputByLabel("Max GPU utilization (%)").value).toBe("55");

    // Discard reverts changes and switches to Connectors.
    await clickTab("Connectors");
    const discardDialog = host.querySelector('[role="dialog"]')!;
    await act(async () => {
      buttonByText("Discard", discardDialog).click();
    });
    await flush();
    expect(host.textContent).toContain("GitHub Token");
    expect(saveSpy).not.toHaveBeenCalled();

    // Switch back to Processing, edit again, and Save via UnsavedDialog.
    await clickTab("Processing");
    await act(async () => {
      setInputValue(inputByLabel("Max GPU utilization (%)"), "65");
    });
    await flush();

    await clickTab("Voice Profiles");
    const saveDialog = host.querySelector('[role="dialog"]')!;
    await act(async () => {
      buttonByText("Save", saveDialog).click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledTimes(1);
    expect(saveSpy.mock.calls[0][0].gpuMaxUtilPercent).toBe(65);
    expect(host.textContent).toContain("Add voice profile manually");
  });

  it("auto-detects models on disk and populates llama-server, LLM GGUF, and vision GGUF paths", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const detectSpy = vi.spyOn(backend, "autoDetectModels").mockResolvedValue({
      llamaServerPath: "E:\\Bin\\llama-server.exe",
      llmModels: ["E:\\Models\\detected-llm.gguf"],
      visionModels: ["E:\\Models\\detected-vision.gguf"],
      defaultLocalSaveDir: "Documents\\BlahBlahBot\\notes",
    });

    await mount(backend, "models");
    await act(async () => {
      buttonByText("Auto-detect models on disk").click();
    });
    await flush();

    expect(detectSpy).toHaveBeenCalledTimes(1);
    expect(inputByLabel("llama-server executable").value).toBe("E:\\Bin\\llama-server.exe");
    expect(inputByLabel("Default language model (GGUF)").value).toBe(
      "E:\\Models\\detected-llm.gguf",
    );
    expect(inputByLabel("Vision model path (GGUF)").value).toBe("E:\\Models\\detected-vision.gguf");
  });

  it("auto-detect keeps a configured model that is among the results", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "autoDetectModels").mockResolvedValue({
      llamaServerPath: null,
      llmModels: ["E:\\Models\\a.gguf", "E:\\Models\\mine.gguf"],
      visionModels: ["E:\\Models\\a-vl.gguf", "E:\\Models\\mine-vl.gguf"],
      defaultLocalSaveDir: "Documents\\BlahBlahBot\\notes",
    });
    const settings = await backend.getProcessingSettings();
    await backend.saveProcessingSettings({
      ...settings,
      visionModelPath: "E:\\Models\\mine-vl.gguf",
      llm: settings.llm && {
        ...settings.llm,
        managed: { ...settings.llm.managed, modelPath: "E:\\Models\\mine.gguf" },
      },
    });

    await mount(backend, "models");
    await act(async () => {
      buttonByText("Auto-detect models on disk").click();
    });
    await flush();

    expect(inputByLabel("Default language model (GGUF)").value).toBe("E:\\Models\\mine.gguf");
    expect(inputByLabel("Vision model path (GGUF)").value).toBe("E:\\Models\\mine-vl.gguf");
  });

  it("auto-detect keeps a model path that differs only in case and slashes", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "autoDetectModels").mockResolvedValue({
      llamaServerPath: null,
      llmModels: ["E:\\Models\\a.gguf", "E:\\Models\\mine.gguf"],
      visionModels: [],
      defaultLocalSaveDir: "Documents\\BlahBlahBot\\notes",
    });
    const settings = await backend.getProcessingSettings();
    await backend.saveProcessingSettings({
      ...settings,
      llm: settings.llm && {
        ...settings.llm,
        managed: { ...settings.llm.managed, modelPath: "e:/models/MINE.gguf" },
      },
    });

    await mount(backend, "models");
    await act(async () => {
      buttonByText("Auto-detect models on disk").click();
    });
    await flush();

    expect(inputByLabel("Default language model (GGUF)").value).toBe("e:/models/MINE.gguf");
  });

  it("keeps the Auto-detect button when the language model settings are missing", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const original = await backend.getProcessingSettings();
    const withoutLlm = { ...original, llm: undefined };
    vi.spyOn(backend, "getProcessingSettings").mockResolvedValue(withoutLlm);

    await mount(backend, "models");

    expect(host.textContent).toContain("Auto-detect models on disk");
  });

  it("persists Local Folder Auto-Save checkbox and pre-populated folder path in Preferences", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveSettings");
    await mount(backend, "preferences");

    const dirInput = inputByLabel("Local notes folder");
    expect(dirInput.value).toBe("Documents\\BlahBlahBot\\notes");

    const checkbox = inputByLabel(
      "Automatically save meeting notes & transcripts to a local folder",
    );
    expect(checkbox.checked).toBe(false);

    await act(async () => {
      checkbox.click();
    });
    await flush();
    expect(checkbox.checked).toBe(true);

    await act(async () => {
      buttonByText("Save preferences").click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledTimes(1);
    expect(saveSpy.mock.calls[0][0].localSaveEnabled).toBe(true);
    expect(saveSpy.mock.calls[0][0].localSaveDir).toBe("Documents\\BlahBlahBot\\notes");

    const persisted = await backend.getSettings();
    expect(persisted.localSaveEnabled).toBe(true);
    expect(persisted.localSaveDir).toBe("Documents\\BlahBlahBot\\notes");
  });

  it("displays VoiceProfiles project badges, plays/stops WAV sample clips, and enrolls a new profile", async () => {
    const backend = createMockBackend({
      clockRate: 0,
      pick: { file: "C:\\Audio\\marta-22s.wav" },
    });
    const clipSpy = vi.spyOn(backend, "voiceProfileSampleClip");
    const enrollSpy = vi.spyOn(backend, "enrollVoiceProfile");
    const pickFileSpy = vi.spyOn(backend, "pickFile");

    const createObjectURL = vi.fn(() => "blob:voice-sample-1");
    const revokeObjectURL = vi.fn();
    vi.stubGlobal("URL", {
      ...URL,
      createObjectURL,
      revokeObjectURL,
    });

    const playMock = vi.fn().mockResolvedValue(undefined);
    const pauseMock = vi.fn();
    vi.stubGlobal(
      "Audio",
      vi.fn().mockImplementation(function (this: HTMLAudioElement) {
        return {
          play: playMock,
          pause: pauseMock,
          onended: null,
          onerror: null,
        } as unknown as HTMLAudioElement;
      }),
    );

    await mount(backend, "voices");

    // Project membership badges shown for mock profiles.
    const list = host.querySelector('ul[aria-label="Voice profiles"]')!;
    expect(list.textContent).toContain("Alex Demo");
    expect(list.textContent).toContain("Nomad rover");
    expect(list.textContent).not.toContain("NOMAD");

    // Play sample clip and then stop (revoking object URL cleanly).
    const playBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Play sample for Alex Demo"]',
    )!;
    await act(async () => {
      playBtn.click();
    });
    await flush();

    expect(clipSpy).toHaveBeenCalledTimes(1);
    expect(createObjectURL).toHaveBeenCalledTimes(1);
    expect(playMock).toHaveBeenCalledTimes(1);

    const stopBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Stop sample for Alex Demo"]',
    )!;
    expect(stopBtn.textContent).toBe("Stop");

    await act(async () => {
      stopBtn.click();
    });
    await flush();
    expect(pauseMock).toHaveBeenCalledTimes(1);
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:voice-sample-1");

    // Manual 15-30 s enrollment.
    const enrollForm = host.querySelector<HTMLFormElement>(
      'form[aria-label="Add voice profile manually"]',
    )!;
    const nameInput = enrollForm.querySelector<HTMLInputElement>(
      'input[aria-label="Person name"]',
    )!;
    const projectSelect = enrollForm.querySelector<HTMLSelectElement>(
      'select[aria-label="Project"]',
    )!;
    const pathInput = enrollForm.querySelector<HTMLInputElement>(
      'input[aria-label="15–30 s audio/video sample path"]',
    )!;

    await act(async () => {
      setInputValue(nameInput, "Marta Enroll");
      setSelectValue(projectSelect, "NOMAD");
    });
    // The path comes from the native file dialog (the mock answers with the preset path).
    await act(async () => {
      buttonByText("Browse…", enrollForm).click();
    });
    await flush();
    expect(pickFileSpy).toHaveBeenCalledWith(expect.objectContaining({ kind: "audio" }));
    expect(pathInput.value).toBe("C:\\Audio\\marta-22s.wav");

    await act(async () => {
      buttonByText("Enroll voice profile", enrollForm).click();
    });
    await flush();

    expect(enrollSpy).toHaveBeenCalledWith("Marta Enroll", "NOMAD", "C:\\Audio\\marta-22s.wav");
    expect(host.querySelector('ul[aria-label="Voice profiles"]')!.textContent).toContain(
      "Marta Enroll",
    );
  });

  it("persists vision model path and skip-screenshot toggle through ProcessingSettings", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveProcessingSettings");
    await mount(backend, "models");

    await act(async () => {
      setInputValue(inputByLabel("Vision model path (GGUF)"), "D:\\Models\\qwen3-vl-8b-q4.gguf");
      inputByLabel("Skip screenshot analysis").click();
    });
    await flush();

    await act(async () => {
      buttonByText("Save AI model settings").click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        visionModelPath: "D:\\Models\\qwen3-vl-8b-q4.gguf",
        skipScreenshotAnalysis: true,
      }),
    );

    // Switch away and back; settings reload from backend.
    await clickTab("Connectors");
    await clickTab("AI Models");
    expect(inputByLabel("Vision model path (GGUF)").value).toBe("D:\\Models\\qwen3-vl-8b-q4.gguf");
    expect(inputByLabel("Skip screenshot analysis").checked).toBe(true);
  });

  it("renders Connected project repositories in Preferences, pulls repos, and updates copy to Projects page", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const pullSpy = vi.spyOn(backend, "pullCycleRepo");
    await mount(backend, "preferences");

    expect(host.textContent).toContain("Connected project repositories");
    const repoList = host.querySelector('ul[aria-label="Project repositories"]')!;
    expect(repoList).not.toBeNull();
    expect(repoList.querySelectorAll("li").length).toBe(2);
    expect(repoList.textContent).toContain("State as of 2026-11-12");

    await act(async () => {
      host.querySelector<HTMLButtonElement>('button[aria-label="Pull team-cycles"]')!.click();
    });
    await flush();
    expect(pullSpy).toHaveBeenCalledWith("team-cycles");

    await clickTab("Connectors");
    expect(host.textContent).not.toContain("Cycles page");
    expect(host.textContent).toContain("Projects page");
  });

  it("guards main sidebar navigation when Settings has unsaved changes", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveProcessingSettings");

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Main />
        </BackendProvider>,
      );
    });
    await flush();

    const sidebar = host.querySelector('nav[aria-label="Main navigation"]')!;
    await act(async () => {
      buttonByText("Settings", sidebar).click();
    });
    await flush();

    await clickTab("Processing");
    await act(async () => {
      setInputValue(inputByLabel("Max GPU utilization (%)"), "52");
    });
    await flush();

    // Clicking Queue in main sidebar opens UnsavedDialog.
    await act(async () => {
      buttonByText("Queue", sidebar).click();
    });
    await flush();

    const dialog = host.querySelector('[role="dialog"]')!;
    expect(dialog).not.toBeNull();
    expect(dialog.textContent).toContain("Save your changes before leaving Settings?");

    // Cancel keeps user in Settings.
    await act(async () => {
      buttonByText("Cancel", dialog).click();
    });
    await flush();
    expect(host.querySelector("#settings-heading")).not.toBeNull();
    expect(inputByLabel("Max GPU utilization (%)").value).toBe("52");

    // Clicking Queue again and choosing Save persists and navigates to Queue.
    await act(async () => {
      buttonByText("Queue", sidebar).click();
    });
    await flush();
    const dialog2 = host.querySelector('[role="dialog"]')!;
    await act(async () => {
      buttonByText("Save", dialog2).click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledWith(expect.objectContaining({ gpuMaxUtilPercent: 52 }));
    expect(host.querySelector('ul[aria-label="Processing jobs"]')).not.toBeNull();
  });

  it("does not reveal duplicate Global rows when renaming a cycle voice profile", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await backend.renameParticipant("NOMAD:jan", "Janek Demo");

    const all = await backend.listAllVoiceProfiles();
    const names = all.map((p) => p.name);
    expect(names).not.toContain("Jan Demo");
    expect(names.filter((n) => n === "Janek Demo")).toHaveLength(1);
    expect(names.filter((n) => n === "Alex Demo")).toHaveLength(1);
  });
});

describe("Keep audio after processing (global setting)", () => {
  function keepCheckbox(): HTMLInputElement {
    const box = host.querySelector<HTMLInputElement>(
      'input[type="checkbox"][aria-label="Keep audio after processing"]',
    );
    if (!box) throw new Error("the checkbox is missing");
    return box;
  }

  it("is off by default, so the audio is deleted, and explains itself in a help popover", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await mount(backend, "processing");

    expect(keepCheckbox().checked).toBe(false);
    expect(host.textContent).toContain("The audio is deleted once the meeting is processed");
    expect(host.textContent).not.toContain("Keep for N days");

    const help = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Help: Keep audio after processing"]',
    )!;
    expect(help).not.toBeNull();
    await act(async () => {
      help.click();
    });
    const text = document.querySelector(".help-popover-card")!.textContent!;
    expect(text).toContain("transcript");
    expect(text).toContain("voice sample clips");
    expect(text).toContain("report is ready");
    expect(text).toContain("several GB");
  });

  it("saves the choice as keep or delete", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveProcessingSettings");
    await mount(backend, "processing");

    await act(async () => {
      keepCheckbox().click();
    });
    await flush();
    expect(keepCheckbox().checked).toBe(true);
    expect(host.textContent).toContain("A 10 hour meeting takes several GB");
    await act(async () => {
      buttonByText("Save processing policy").click();
    });
    await flush();
    expect(saveSpy).toHaveBeenCalledTimes(1);
    expect(saveSpy.mock.calls[0][0].audioRetention).toEqual({ mode: "keep" });
    expect((await backend.getProcessingSettings()).audioRetention.mode).toBe("keep");

    await act(async () => {
      keepCheckbox().click();
    });
    await flush();
    await act(async () => {
      buttonByText("Save processing policy").click();
    });
    await flush();
    expect(saveSpy.mock.calls[1][0].audioRetention).toEqual({ mode: "delete" });
  });

  it("shows a value saved by an older version (keep for N days) as keeping the audio", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      getProcessingSettings: async () => ({
        ...(await base.getProcessingSettings()),
        audioRetention: { mode: "keepDays" as const },
      }),
    };
    const saveSpy = vi.spyOn(backend, "saveProcessingSettings");
    await mount(backend, "processing");

    expect(keepCheckbox().checked).toBe(true);
    // Nothing changed, so nothing is offered for saving.
    expect(host.querySelector(".unsaved-bar")).toBeNull();

    // Another change saves the retired value as a plain "keep".
    await act(async () => {
      setInputValue(inputByLabel("Max GPU utilization (%)"), "55");
    });
    await flush();
    await act(async () => {
      buttonByText("Save processing policy").click();
    });
    await flush();
    expect(saveSpy.mock.calls[0][0].audioRetention).toEqual({ mode: "keep" });
  });

  it("edits hotkeys via HotkeyCapture and mouse side buttons in PreferencesTab", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveSettings");
    const onBack = vi.fn();
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <SettingsView initialTab="preferences" onBack={onBack} />
        </BackendProvider>,
      );
    });
    await flush();

    // Top-left BackButton works
    await act(async () => {
      buttonByText("Back").click();
    });
    expect(onBack).toHaveBeenCalledTimes(1);

    // Capture a new Record / Stop hotkey
    const recBtn = host.querySelector<HTMLButtonElement>("#pref-record-hotkey")!;
    expect(recBtn.textContent).toBe("Ctrl+Alt+Shift+F9");
    await act(async () => {
      recBtn.click();
    });
    await act(async () => {
      recBtn.dispatchEvent(
        new KeyboardEvent("keydown", {
          code: "F9",
          key: "F9",
          ctrlKey: true,
          bubbles: true,
        }),
      );
    });
    expect(recBtn.textContent).toBe("Ctrl+F9");

    // Change mouse side buttons mode
    const select = host.querySelector<HTMLSelectElement>(
      'select[aria-label="Mouse side buttons"]',
    )!;
    await act(async () => {
      setSelectValue(select, "swapped");
    });

    await act(async () => {
      buttonByText("Save preferences").click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledTimes(1);
    expect(saveSpy.mock.calls[0][0].recordHotkey).toBe("Ctrl+F9");
    expect(saveSpy.mock.calls[0][0].mouseButtons).toBe("swapped");
  });

  it("shows removable project name badges, + project popover menu, sort control, and hides reset/merge in Voice profiles", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const cycles = await backend.listCycles();
    const nomadName = cycles.find((c) => c.id === "NOMAD")!.name;
    const p1 = await backend.enrollVoiceProfile("Dup Person", "NOMAD", "C:\\Audio\\d1.wav");
    await backend.enrollVoiceProfile("Dup Person", null, "C:\\Audio\\d2.wav");
    await mount(backend, "voices");

    expect(host.textContent).toContain("Possible duplicate name");
    expect(host.textContent).not.toContain("Reset voice");
    expect(host.textContent).not.toContain("Same person as");

    const removeBtn = host.querySelector<HTMLButtonElement>(
      `button[aria-label="Remove ${nomadName} from ${p1.name}"]`,
    )!;
    expect(removeBtn).not.toBeNull();
    await act(async () => {
      removeBtn.click();
    });
    await flush();

    // After removing NOMAD, p1 falls back to Global and + opens a portal menu with NOMAD's name.
    const addBtn = host.querySelector<HTMLButtonElement>(
      `button[aria-label="Add ${p1.name} to project"]`,
    )!;
    expect(addBtn).not.toBeNull();
    await act(async () => {
      addBtn.click();
    });
    await flush();
    const menu = document.body.querySelector("[data-project-menu-portal]");
    expect(menu).not.toBeNull();
    expect(menu!.textContent).toContain(nomadName);
    expect(menu!.textContent).not.toContain("NOMAD");

    // Sort control switches between Name and Project and reorders rows (Global stays at the end).
    const rowNames = () =>
      Array.from(host.querySelectorAll("ul[aria-label='Voice profiles'] > li .person-name")).map(
        (el) => el.textContent ?? "",
      );
    const beforeNames = rowNames();
    expect(beforeNames).toEqual(
      [...beforeNames].sort((a, b) => a.localeCompare(b, undefined, { sensitivity: "base" })),
    );

    const sortSelect = host.querySelector<HTMLSelectElement>(
      'select[aria-label="Sort voice profiles"]',
    )!;
    expect(sortSelect.value).toBe("name");
    await act(async () => {
      setSelectValue(sortSelect, "project");
    });
    await flush();
    expect(sortSelect.value).toBe("project");
    const afterProjectSort = rowNames();
    // Global profile (Dup Person after removing NOMAD) must sort after profiles with projects.
    expect(afterProjectSort[afterProjectSort.length - 1]).toBe("Dup Person");
  });

  it("collapses >3 project tags to +N and expands them on click", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const baseCycle = {
      participantsCount: 1,
      defaultMode: "auto" as const,
      valid: true,
      issues: [],
      repoId: "local",
      stateAsOf: null,
      offline: false,
    };
    vi.spyOn(backend, "listCycles").mockResolvedValue([
      { ...baseCycle, id: "P1", name: "Alpha" },
      { ...baseCycle, id: "P2", name: "Beta" },
      { ...baseCycle, id: "P3", name: "Gamma" },
      { ...baseCycle, id: "P4", name: "Delta" },
    ]);
    vi.spyOn(backend, "listAllVoiceProfiles").mockResolvedValue([
      {
        id: "p-many",
        name: "Adam Was",
        cycleId: "P1",
        projects: ["P1", "P2", "P3", "P4"],
        sampleCount: 2,
        updatedUnixMs: 1000,
        hasSampleClip: false,
      },
    ]);
    await mount(backend, "voices");

    const moreBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Show 1 more projects for Adam Was"]',
    )!;
    const tagsText = () => host.querySelector(".person-tags")!.textContent;
    expect(moreBtn).not.toBeNull();
    expect(moreBtn.textContent).toBe("+1");
    expect(tagsText()).not.toContain("Gamma");

    await act(async () => {
      moreBtn.click();
    });
    await flush();
    expect(tagsText()).toContain("Gamma");
    expect(host.querySelector('button[aria-label="Show 1 more projects for Adam Was"]')).toBeNull();
  });

  it("renders Speaker recognition threshold slider in Preferences, validates empty input, and saves it", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveSettings");
    await mount(backend, "preferences");

    const input = host.querySelector<HTMLInputElement>("#pref-speaker-threshold")!;
    expect(input).not.toBeNull();
    expect(input.value).toBe("75");

    // Empty input marks dirty and shows validation error on Save.
    await act(async () => {
      setInputValue(input, "");
    });
    await flush();
    const saveBtn = buttonByText("Save preferences") as HTMLButtonElement;
    expect(saveBtn.disabled).toBe(false);
    await act(async () => {
      saveBtn.click();
    });
    await flush();
    expect(host.textContent).toContain(
      "Speaker recognition threshold must be between 50% and 100%.",
    );
    expect(saveSpy).not.toHaveBeenCalled();

    await act(async () => {
      setInputValue(input, "82");
    });
    await flush();

    await act(async () => {
      buttonByText("Save preferences").click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledWith(
      expect.objectContaining({ speakerRecognitionThreshold: 0.82 }),
    );
  });
});

describe("Settings cards and compact Detection panel", () => {
  it("renders separate cards with topic headings in AI Models and Processing tabs", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await mount(backend, "models");

    const modelCards = Array.from(host.querySelectorAll(".panel.quiet"));
    expect(modelCards.length).toBe(4);
    expect(host.querySelectorAll("fieldset.llm-group").length).toBe(0);
    const modelHeadings = modelCards.map((c) =>
      c.querySelector("h3.sub-head")?.textContent?.trim(),
    );
    expect(modelHeadings).toEqual([
      "Language model",
      "llama-server",
      "Vision",
      "Downloadable models",
    ]);

    await clickTab("Processing");
    const procCards = Array.from(host.querySelectorAll(".panel.quiet"));
    expect(procCards.length).toBe(5);
    expect(host.querySelectorAll("fieldset.llm-group").length).toBe(0);
    const procHeadings = procCards.map((c) => c.querySelector("h3.sub-head")?.textContent?.trim());
    expect(procHeadings).toEqual([
      "Processing & Hardware Policy",
      "GPU guard thresholds",
      "Audio after processing",
      "Voice recognition thresholds",
      "Worker Python environment",
    ]);
  });

  it("uses Turn off wording and switches app state without Never in Detection", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveDetectionSettings");
    await mount(backend, "preferences");

    const section = host.querySelector('section[aria-labelledby="detection-heading"]')!;
    expect(section).not.toBeNull();
    // Watched applications list is collapsed by default and expands on click.
    expect(section.querySelector('ul[aria-label="Watched applications"]')).toBeNull();
    const toggle = section.querySelector<HTMLButtonElement>("button.collapsible-toggle")!;
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    await act(async () => {
      toggle.click();
    });
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    const list = section.querySelector('ul[aria-label="Watched applications"]')!;
    expect(list.textContent).not.toContain("Never ask");

    const turnOffZoom = section.querySelector<HTMLButtonElement>(
      'button[aria-label="Turn off Zoom"]',
    )!;
    expect(turnOffZoom).not.toBeNull();
    expect(turnOffZoom.textContent?.trim()).toBe("Turn off");

    await act(async () => {
      turnOffZoom.click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledWith(
      expect.objectContaining({ optedOut: expect.arrayContaining(["zoom"]) }),
    );
    expect(list.textContent).toContain("switched off");
    expect(list.textContent).not.toContain("switched off with Never");
    expect(section.querySelector('[data-testid="detection-state"]')?.textContent).toBe(
      "On, watching 6 applications.",
    );

    const askAgainZoom = section.querySelector<HTMLButtonElement>(
      'button[aria-label="Ask again for Zoom"]',
    )!;
    await act(async () => {
      askAgainZoom.click();
    });
    await flush();
    expect(list.textContent).not.toContain("switched off");
  });

  it("renders sensitivity presets as a segmented control and updates aria-pressed on click", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveDetectionSettings");
    await mount(backend, "preferences");

    const group = host.querySelector('[role="group"][aria-label="Detection sensitivity"]')!;
    expect(group).not.toBeNull();
    const buttons = Array.from(group.querySelectorAll<HTMLButtonElement>("button"));
    expect(buttons.map((b) => b.textContent?.trim())).toEqual(["Low", "Balanced", "High"]);
    expect(buttons[0].getAttribute("aria-pressed")).toBe("false");
    expect(buttons[1].getAttribute("aria-pressed")).toBe("true");
    expect(buttons[2].getAttribute("aria-pressed")).toBe("false");

    await act(async () => {
      buttons[2].click();
    });
    await flush();

    expect(saveSpy).toHaveBeenCalledWith(expect.objectContaining({ sensitivity: "high" }));
    expect(buttons[1].getAttribute("aria-pressed")).toBe("false");
    expect(buttons[2].getAttribute("aria-pressed")).toBe("true");
  });

  it("renders ready, older, and missing model states with Update and Download actions", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const downloadSpy = vi.fn().mockResolvedValue(undefined);
    const backend: Backend = {
      ...base,
      modelStatus: async () => [
        {
          key: "whisper-turbo",
          label: "Whisper turbo (speech recognition)",
          cached: true,
          status: "ready",
          gated: false,
          sizeMb: 1600,
        },
        {
          key: "vision",
          label: "Screenshot descriptions (vision model)",
          cached: false,
          status: "older",
          gated: false,
          sizeMb: 4800,
        },
        {
          key: "diarization",
          label: "Speaker separation (pyannote)",
          cached: false,
          status: "missing",
          gated: true,
          sizeMb: 1200,
        },
      ],
      downloadModels: downloadSpy,
    };

    await mount(backend, "models");

    const items = Array.from(host.querySelectorAll<HTMLLIElement>('ul[aria-label="Models"] li'));
    expect(items).toHaveLength(3);

    expect(items[0].textContent).toContain("Downloaded");
    expect(items[0].querySelector("button")).toBeNull();

    expect(items[1].textContent).toContain("Downloaded (older version, update?)");
    const updateBtn = items[1].querySelector<HTMLButtonElement>(
      'button[aria-label="Update Screenshot descriptions (vision model)"]',
    );
    expect(updateBtn).not.toBeNull();
    expect(updateBtn!.textContent?.trim()).toBe("Update");

    const downloadBtn = items[2].querySelector<HTMLButtonElement>(
      'button[aria-label="Download Speaker separation (pyannote)"]',
    );
    expect(downloadBtn).not.toBeNull();
    expect(downloadBtn!.textContent?.trim()).toBe("Download");

    await act(async () => {
      updateBtn!.click();
    });
    await flush();
    expect(downloadSpy).toHaveBeenCalledWith(["vision"]);
  });

  it("shows Detection save errors while watched-apps list is collapsed and keeps valid heading/aria-controls", async () => {
    const base = createMockBackend({ clockRate: 0 });
    const backend: Backend = {
      ...base,
      saveDetectionSettings: vi.fn().mockRejectedValue(new Error("Disk full")),
    };
    await mount(backend, "preferences");

    const toggle = host.querySelector<HTMLButtonElement>("button.collapsible-toggle")!;
    expect(toggle.closest("h4")).not.toBeNull();
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.hasAttribute("aria-controls")).toBe(false);

    // Trigger a save error on a top-level checkbox while the apps list is collapsed.
    const enabledBox = Array.from(host.querySelectorAll<HTMLLabelElement>("label.check"))
      .find((l) => l.textContent?.includes("Ask whether to record when a call starts"))!
      .querySelector<HTMLInputElement>("input")!;
    await act(async () => {
      enabledBox.click();
    });
    await flush();

    const alert = host.querySelector('[role="alert"]');
    expect(alert).not.toBeNull();
    expect(alert!.textContent).toContain("Disk full");

    // Expanding sets aria-controls to an existing element in the DOM.
    await act(async () => {
      toggle.click();
    });
    const controlledId = toggle.getAttribute("aria-controls");
    expect(controlledId).toBeTruthy();
    expect(document.getElementById(controlledId!)).not.toBeNull();
  });

  it("allows setting voiceSuggest above 0.75 when speakerRecognitionThreshold is raised to 0.90", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const current = await backend.getSettings();
    await backend.saveSettings({ ...current, speakerRecognitionThreshold: 0.9 });

    await mount(backend, "processing");

    const suggestInput = inputByLabel("Suggest a name from score");
    await act(async () => {
      setInputValue(suggestInput, "0.80");
    });
    await flush();

    // Render-time validation must accept 0.80 <= 0.90 without showing an error or disabling Save.
    expect(host.querySelector('[role="alert"]')).toBeNull();
    const saveBtn = buttonByText("Save processing policy");
    expect(saveBtn.disabled).toBe(false);

    await act(async () => {
      saveBtn.click();
    });
    await flush();

    expect(host.querySelector('[role="status"]')?.textContent).toContain(
      "Processing policy saved.",
    );
    const savedProc = await backend.getProcessingSettings();
    expect(savedProc.voiceSuggest).toBe(0.8);
  });

  it("N-3: does not list the removed whisper-large-v3 model in AI Models settings", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await mount(backend, "models");

    const items = Array.from(host.querySelectorAll<HTMLLIElement>('ul[aria-label="Models"] li'));
    expect(items).toHaveLength(4);
    const text = items.map((li) => li.textContent ?? "").join("\n");
    expect(text).toContain("Whisper turbo");
    expect(text).toContain("Speaker separation");
    expect(text).toContain("Screenshot descriptions");
    expect(text).not.toMatch(/large[- ]v3(?!-turbo)/i);
  });

  it("downloads the speed-up model on request", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const download = vi.spyOn(backend, "downloadModels").mockResolvedValue(undefined);
    await mount(backend, "models");

    const button = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Download Faster summaries for Gemma 4 12B"]',
    );
    expect(button).not.toBeNull();
    await act(async () => {
      button!.click();
    });
    await flush();
    expect(download).toHaveBeenCalledWith(["gemma-mtp"]);
  });

  it("keeps the bars of the other downloads apart from the speed-up model's", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    let progress: (p: ModelsProgress) => void = () => {};
    let changed: () => void = () => {};
    vi.spyOn(backend, "onModelsProgress").mockImplementation(async (cb) => {
      progress = cb;
      return () => {};
    });
    vi.spyOn(backend, "onModelsChanged").mockImplementation(async (cb) => {
      changed = cb;
      return () => {};
    });
    await mount(backend, "models");
    const bar = (name: string) =>
      host.querySelector(`[role="progressbar"][aria-label^="Download of ${name}"]`);

    await act(async () => {
      progress({ key: "vision", fraction: 0.5, message: "Downloading" });
      progress({ key: "gemma-mtp", fraction: 0.5, message: "Downloading" });
    });
    await act(async () => progress({ key: "gemma-mtp", fraction: 1, message: "Finished" }));
    await flush();
    expect(bar("Screenshot descriptions")).not.toBeNull();
    expect(bar("Faster summaries")).toBeNull();

    await act(async () => progress({ key: "gemma-mtp", fraction: 0.5, message: "Downloading" }));
    await act(async () => changed());
    await flush();
    expect(bar("Screenshot descriptions")).toBeNull();
    expect(bar("Faster summaries")).not.toBeNull();
  });

  it("shows an automatic download of the speed-up model and can cancel it", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const list = await backend.modelStatus();
    vi.spyOn(backend, "modelStatus").mockResolvedValue(
      list.map((m) => (m.key === "gemma-mtp" ? { ...m, downloading: true } : m)),
    );
    const cancel = vi.spyOn(backend, "cancelDraftDownload").mockResolvedValue(undefined);
    await mount(backend, "models");

    const button = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Cancel download of Faster summaries for Gemma 4 12B"]',
    );
    expect(button).not.toBeNull();
    await act(async () => {
      button!.click();
    });
    await flush();
    expect(cancel).toHaveBeenCalled();
  });

  it("ignores an outdated status answer about the speed-up model", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const list = await backend.modelStatus();
    const withDraft = (downloading: boolean) =>
      list.map((m) => (m.key === "gemma-mtp" ? { ...m, downloading } : m));
    let answerFirst: () => void = () => {};
    vi.spyOn(backend, "modelStatus")
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            answerFirst = () => resolve(withDraft(true));
          }),
      )
      .mockResolvedValue(withDraft(false));
    let progress: (p: ModelsProgress) => void = () => {};
    vi.spyOn(backend, "onModelsProgress").mockImplementation(async (cb) => {
      progress = cb;
      return () => {};
    });
    await mount(backend, "models");

    await act(async () => progress({ key: "gemma-mtp", fraction: 0, message: "Cancelled." }));
    await flush();
    await act(async () => answerFirst());
    await flush();

    expect(host.querySelector('button[aria-label^="Cancel download of Faster"]')).toBeNull();
    expect(host.querySelector('button[aria-label^="Download Faster"]')).not.toBeNull();
  });

  it("shows the running download when the speed-up model is busy", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const list = await backend.modelStatus();
    const status = vi.spyOn(backend, "modelStatus").mockResolvedValue(list);
    vi.spyOn(backend, "downloadModels").mockImplementation(async () => {
      status.mockResolvedValue(
        list.map((m) => (m.key === "gemma-mtp" ? { ...m, downloading: true } : m)),
      );
      throw { code: "busy", message: "a download is already running" };
    });
    await mount(backend, "models");

    await act(async () => {
      host.querySelector<HTMLButtonElement>('button[aria-label^="Download Faster"]')!.click();
    });
    await flush();

    expect(host.textContent).not.toContain("already running");
    expect(
      host.querySelector('[role="progressbar"][aria-label^="Download of Faster"]'),
    ).not.toBeNull();
  });
});
