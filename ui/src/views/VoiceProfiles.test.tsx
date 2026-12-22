import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { VoiceProfiles } from "./VoiceProfiles";

const css = readFileSync(resolve(process.cwd(), "src/styles.css"), "utf8");

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;
const origCreateObjectURL = URL.createObjectURL;
const origRevokeObjectURL = URL.revokeObjectURL;

async function flush(ticks = 6) {
  for (let i = 0; i < ticks; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

beforeEach(() => {
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  URL.createObjectURL = origCreateObjectURL;
  URL.revokeObjectURL = origRevokeObjectURL;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("VoiceProfiles sample clip playback", () => {
  it("wraps WAV bytes into an audio/wav Blob, plays via blob: URL, and stops with error on audio.onerror", async () => {
    const createObjectURL = vi.fn((blob: Blob) => {
      expect(blob).toBeInstanceOf(Blob);
      expect(blob.type).toBe("audio/wav");
      return "blob:http://localhost/sample-wav";
    });
    const revokeObjectURL = vi.fn();
    URL.createObjectURL = createObjectURL;
    URL.revokeObjectURL = revokeObjectURL;

    const play = vi.fn(() => Promise.resolve());
    const pause = vi.fn();
    const createdAudio: {
      src: string;
      onended: (() => void) | null;
      onerror: (() => void) | null;
      play: typeof play;
      pause: typeof pause;
    }[] = [];
    class MockAudio {
      src: string;
      onended: (() => void) | null = null;
      onerror: (() => void) | null = null;
      play = play;
      pause = pause;
      constructor(src: string) {
        this.src = src;
        createdAudio.push(this);
      }
    }
    vi.stubGlobal("Audio", MockAudio);

    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "listAllVoiceProfiles").mockResolvedValue([
      {
        id: "p1",
        name: "Alice",
        cycleId: "c1",
        projects: ["Demo"],
        sampleCount: 2,
        hasSampleClip: true,
        updatedUnixMs: 1700000000000,
      },
    ]);
    vi.spyOn(backend, "voiceProfileSampleClip").mockResolvedValue([82, 73, 70, 70]);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <VoiceProfiles />
        </BackendProvider>,
      );
    });
    await flush();

    const playBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Play sample for Alice"]',
    );
    expect(playBtn).not.toBeNull();

    await act(async () => {
      playBtn!.click();
    });
    await flush();

    expect(createObjectURL).toHaveBeenCalledTimes(1);
    expect(createdAudio).toHaveLength(1);
    expect(createdAudio[0].src).toMatch(/^blob:/);
    expect(play).toHaveBeenCalledTimes(1);

    const stopBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Stop sample for Alice"]',
    );
    expect(stopBtn).not.toBeNull();

    act(() => {
      createdAudio[0].onerror?.();
    });

    expect(pause).toHaveBeenCalledTimes(1);
    expect(revokeObjectURL).toHaveBeenCalledWith("blob:http://localhost/sample-wav");
    expect(
      host.querySelector<HTMLButtonElement>('button[aria-label="Play sample for Alice"]'),
    ).not.toBeNull();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain(
      "Sample clip could not be played.",
    );
  });
});

describe("VoiceProfiles owner marking", () => {
  const OWNER_BOXES = 'input[type="checkbox"][aria-label^="This is me (owner): "]';
  const boxes = () => Array.from(host.querySelectorAll<HTMLInputElement>(OWNER_BOXES));

  async function mount(backend: ReturnType<typeof createMockBackend>) {
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <VoiceProfiles />
        </BackendProvider>,
      );
    });
    await flush();
  }

  it("toggles 'This is me (owner)' on at most one voice profile", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const spy = vi.spyOn(backend, "setOwnerVoiceProfile");
    await mount(backend);

    expect(boxes().length).toBeGreaterThanOrEqual(2);
    expect(boxes().every((b) => !b.checked)).toBe(true);
    expect(host.textContent).not.toContain("Owner");

    await act(async () => {
      boxes()[0].click();
    });
    await flush();
    expect(spy).toHaveBeenCalledTimes(1);
    const firstId = spy.mock.calls[0][0];
    expect(typeof firstId).toBe("string");
    expect(boxes()[0].checked).toBe(true);
    expect(
      boxes()
        .slice(1)
        .every((b) => !b.checked),
    ).toBe(true);
    expect(host.querySelectorAll(".badge-ok").length).toBeGreaterThanOrEqual(1);
    expect(host.textContent).toContain("Owner");

    await act(async () => {
      boxes()[1].click();
    });
    await flush();
    expect(boxes()[0].checked).toBe(false);
    expect(boxes()[1].checked).toBe(true);

    await act(async () => {
      boxes()[1].click();
    });
    await flush();
    expect(spy).toHaveBeenLastCalledWith(null);
    expect(boxes().every((b) => !b.checked)).toBe(true);
  });

  it("blocks the checkboxes while a change is in flight", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    let finish: () => void = () => {};
    vi.spyOn(backend, "setOwnerVoiceProfile").mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    await mount(backend);

    await act(async () => {
      boxes()[0].click();
    });
    expect(boxes().every((b) => b.disabled)).toBe(true);

    await act(async () => {
      finish();
    });
    await flush();
    expect(boxes().every((b) => !b.disabled)).toBe(true);
  });

  it("shows the backend error and keeps the previous owner when marking fails", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "setOwnerVoiceProfile").mockRejectedValue(new Error("boom"));
    await mount(backend);

    await act(async () => {
      boxes()[0].click();
    });
    await flush();
    expect(boxes().every((b) => !b.checked)).toBe(true);
    expect(host.textContent).toContain("boom");
    expect(boxes().every((b) => !b.disabled)).toBe(true);
  });

  it("clears the owner in the mock when the owner profile is deleted", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const before = await backend.listAllVoiceProfiles();
    const target = before[0];
    await backend.setOwnerVoiceProfile(target.id);
    expect((await backend.listAllVoiceProfiles()).some((p) => p.isOwner)).toBe(true);

    await backend.deleteParticipant(target.id);
    expect((await backend.listAllVoiceProfiles()).some((p) => p.isOwner)).toBe(false);
  });
});

describe("VoiceProfiles action button styling (B-9) and sample limit (B-11)", () => {
  it("applies shared centered action button classes to Rename and row action buttons", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "listAllVoiceProfiles").mockResolvedValue([
      {
        id: "p1",
        name: "Alice",
        cycleId: "c1",
        projects: ["Demo"],
        sampleCount: 3,
        hasSampleClip: true,
        updatedUnixMs: 1700000000000,
      },
    ]);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <VoiceProfiles />
        </BackendProvider>,
      );
    });
    await flush();

    const renameBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Rename Alice"]');
    const playBtn = host.querySelector<HTMLButtonElement>(
      'button[aria-label="Play sample for Alice"]',
    );
    const deleteBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Delete Alice"]');
    expect(renameBtn?.className).toContain("btn btn-small btn-ghost person-action-btn");
    expect(playBtn?.className).toContain("btn btn-small person-action-btn");
    expect(deleteBtn?.className).toContain("btn btn-small btn-record person-action-btn");
  });

  it("defines the person-actions grid once, so the narrow-window media rule still wraps it", () => {
    // A second top-level rule placed after the media query would override its wrapping.
    const rule = "\n.person-actions {";
    expect(css.split(rule)).toHaveLength(2);
    const mediaAt = css.indexOf("@media (max-width: 680px)", css.indexOf(rule));
    expect(css.slice(mediaAt, mediaAt + 300)).toContain(".person-actions");
  });

  async function renderView(backend: ReturnType<typeof createMockBackend>) {
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <VoiceProfiles />
        </BackendProvider>,
      );
    });
    await flush();
  }

  const buttonByText = (text: string) =>
    Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find(
      (b) => b.textContent?.trim() === text,
    );

  it("loads and saves the 'Voice samples per person' setting (3, 4, or 5)", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const setSpy = vi.spyOn(backend, "setVoiceSamplesPerPerson");
    const onChanged = vi.fn();
    window.addEventListener("bbb:settings-changed", onChanged);
    await renderView(backend);

    const select = host.querySelector<HTMLSelectElement>(
      'select[aria-label="Voice samples per person"]',
    );
    expect(select).not.toBeNull();
    expect(select?.value).toBe("5");
    expect(Array.from(select!.options).map((o) => o.value)).toEqual(["3", "4", "5"]);
    // The text says precisely when samples are trimmed automatically.
    expect(host.textContent).toContain("trimmed automatically when a new sample is added");
    expect(host.textContent).toContain("count toward the limit but are never removed");

    await act(async () => {
      select!.value = "3";
      select!.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();

    expect(setSpy).toHaveBeenCalledWith(3);
    expect(onChanged).toHaveBeenCalled();
    expect((await backend.getSettings()).voiceSamplesPerPerson).toBe(3);
    window.removeEventListener("bbb:settings-changed", onChanged);
  });

  it("saves only the limit and does not clobber other settings", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const saveSpy = vi.spyOn(backend, "saveSettings");
    await renderView(backend);
    // Another screen changes a setting after this one loaded.
    const other = await backend.getSettings();
    await backend.saveSettings({ ...other, speakerRecognitionThreshold: 0.9 });
    saveSpy.mockClear();

    const select = host.querySelector<HTMLSelectElement>(
      'select[aria-label="Voice samples per person"]',
    )!;
    await act(async () => {
      select.value = "4";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();

    expect(saveSpy).not.toHaveBeenCalled();
    const after = await backend.getSettings();
    expect(after.voiceSamplesPerPerson).toBe(4);
    expect(after.speakerRecognitionThreshold).toBe(0.9);
  });

  it("a stale settings form cannot overwrite the limit", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const stale = await backend.getSettings();
    await backend.setVoiceSamplesPerPerson(3);
    await backend.saveSettings(stale);
    expect((await backend.getSettings()).voiceSamplesPerPerson).toBe(3);
  });

  it("Trim now asks for confirmation naming the people and counts before removing anything", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    vi.spyOn(backend, "previewVoiceTrim").mockResolvedValue({
      samples: 9,
      clips: 7,
      people: [
        { id: "p1", name: "Alice", samples: 6, clips: 5 },
        { id: "p2", name: "Bob", samples: 3, clips: 2 },
      ],
    });
    const trimSpy = vi.spyOn(backend, "trimVoiceSamples").mockResolvedValue({
      samples: 9,
      clips: 7,
      people: [],
    });
    await renderView(backend);

    await act(async () => {
      buttonByText("Trim now")!.click();
    });
    await flush();

    const dialog = document.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog!.textContent).toContain("9 automatic voice samples and 7 clip recordings");
    expect(dialog!.textContent).toContain("Alice: 6 samples, 5 clips");
    expect(dialog!.textContent).toContain("Bob: 3 samples, 2 clips");
    expect(dialog!.textContent).toContain("Manually enrolled samples are never removed");
    // Nothing is removed until the user confirms.
    expect(trimSpy).not.toHaveBeenCalled();

    // Cancel keeps everything.
    await act(async () => {
      buttonByText("Cancel")!.click();
    });
    await flush();
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(trimSpy).not.toHaveBeenCalled();

    await act(async () => {
      buttonByText("Trim now")!.click();
    });
    await flush();
    await act(async () => {
      buttonByText("Remove samples")!.click();
    });
    await flush();
    expect(trimSpy).toHaveBeenCalledWith(5);
    expect(host.textContent).toContain("Removed 9 voice samples and 7 clip recordings.");
  });

  it("hides Trim now when nothing is above the limit", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await renderView(backend);
    expect(buttonByText("Trim now")).toBeUndefined();
    expect(document.querySelector('[role="dialog"]')).toBeNull();
  });

  it("shows Trim now after lowering the limit and hides it again after the trim ran", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    let surplus = true;
    vi.spyOn(backend, "previewVoiceTrim").mockImplementation(async (limit: number) =>
      limit < 5 && surplus
        ? { samples: 2, clips: 1, people: [{ id: "p1", name: "Alice", samples: 2, clips: 1 }] }
        : { samples: 0, clips: 0, people: [] },
    );
    vi.spyOn(backend, "trimVoiceSamples").mockImplementation(async () => {
      surplus = false;
      return { samples: 2, clips: 1, people: [] };
    });
    await renderView(backend);
    expect(buttonByText("Trim now")).toBeUndefined();

    const select = host.querySelector<HTMLSelectElement>(
      'select[aria-label="Voice samples per person"]',
    );
    await act(async () => {
      select!.value = "3";
      select!.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await flush();
    expect(buttonByText("Trim now")).toBeDefined();

    await act(async () => {
      buttonByText("Trim now")!.click();
    });
    await flush();
    await act(async () => {
      buttonByText("Remove samples")!.click();
    });
    await flush();
    expect(buttonByText("Trim now")).toBeUndefined();
  });
});
