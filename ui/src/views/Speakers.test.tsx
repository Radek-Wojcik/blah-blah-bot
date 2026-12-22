import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import type { VoicesData } from "../ipc/types";
import { SpeakersView } from "./Speakers";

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

describe("SpeakersView recognition confidence (B-15)", () => {
  it("renders colour-coded confidence percentages with accessible labels and omits them for unmatched voices", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const data: VoicesData = {
      meetingId: "m-conf",
      cycleId: "NOMAD",
      allConfirmed: false,
      participants: [
        { id: "p1", name: "Alice", sampleCount: 3, speechMs: 30_000, cycleId: "NOMAD" },
        { id: "p2", name: "Bob", sampleCount: 2, speechMs: 20_000, cycleId: "NOMAD" },
        { id: "p3", name: "Carol", sampleCount: 2, speechMs: 20_000, cycleId: "NOMAD" },
      ],
      voices: [
        {
          voiceId: "sys:SPEAKER_00",
          track: "sys",
          label: "SPEAKER_00",
          speechMs: 25_000,
          decision: "auto",
          score: 0.92,
          matchedParticipantId: "p1",
          assignedParticipantId: "p1",
          assignedParticipantName: "Alice",
          confirmed: true,
          clips: [],
        },
        {
          voiceId: "sys:SPEAKER_01",
          track: "sys",
          label: "SPEAKER_01",
          speechMs: 18_000,
          decision: "auto",
          score: 0.82,
          matchedParticipantId: "p2",
          assignedParticipantId: "p2",
          assignedParticipantName: "Bob",
          confirmed: false,
          clips: [],
        },
        {
          voiceId: "sys:SPEAKER_02",
          track: "sys",
          label: "SPEAKER_02",
          speechMs: 14_000,
          decision: "suggested",
          score: 0.62,
          matchedParticipantId: "p3",
          suggestedParticipantId: "p3",
          suggestedParticipantName: "Carol",
          confirmed: false,
          clips: [],
        },
        {
          voiceId: "sys:SPEAKER_03",
          track: "sys",
          label: "SPEAKER_03",
          speechMs: 10_000,
          decision: "suggested",
          score: 0.4,
          matchedParticipantId: "p3",
          suggestedParticipantId: "p3",
          suggestedParticipantName: "Carol",
          confirmed: false,
          clips: [],
        },
        {
          voiceId: "sys:SPEAKER_04",
          track: "sys",
          label: "SPEAKER_04",
          speechMs: 10_000,
          decision: "unknown",
          score: null,
          confirmed: false,
          clips: [],
        },
        {
          // The matcher found Bob, but the user named the voice after Alice: no percentage.
          voiceId: "sys:SPEAKER_05",
          track: "sys",
          label: "SPEAKER_05",
          speechMs: 9_000,
          decision: "auto",
          score: 0.95,
          matchedParticipantId: "p2",
          assignedParticipantId: "p1",
          assignedParticipantName: "Alice",
          confirmed: true,
          clips: [],
        },
        {
          // 89.6 is shown as 90% and must be coloured as 90.
          voiceId: "sys:SPEAKER_06",
          track: "sys",
          label: "SPEAKER_06",
          speechMs: 9_000,
          decision: "auto",
          score: 0.896,
          matchedParticipantId: "p2",
          assignedParticipantId: "p2",
          assignedParticipantName: "Bob",
          confirmed: false,
          clips: [],
        },
        {
          // 89.4 is shown as 89% and stays orange.
          voiceId: "sys:SPEAKER_07",
          track: "sys",
          label: "SPEAKER_07",
          speechMs: 9_000,
          decision: "auto",
          score: 0.894,
          matchedParticipantId: "p2",
          assignedParticipantId: "p2",
          assignedParticipantName: "Bob",
          confirmed: false,
          clips: [],
        },
      ],
    };
    vi.spyOn(backend, "getMeetingVoices").mockResolvedValue(data);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <SpeakersView meetingId="m-conf" onOpenTranscript={() => {}} />
        </BackendProvider>,
      );
    });
    await flush();

    const cards = Array.from(host.querySelectorAll("article.voice"));
    expect(cards).toHaveLength(8);

    const b0 = cards[0].querySelector(".voice-confidence");
    expect(b0?.className).toContain("voice-confidence-green");
    expect(b0?.textContent).toBe("92%");
    expect(b0?.getAttribute("aria-label")).toBe("Recognition confidence 92 percent");

    const b1 = cards[1].querySelector(".voice-confidence");
    expect(b1?.className).toContain("voice-confidence-orange");
    expect(b1?.textContent).toBe("82%");
    expect(b1?.getAttribute("aria-label")).toBe("Recognition confidence 82 percent");

    const b2 = cards[2].querySelector(".voice-confidence");
    expect(b2?.className).toContain("voice-confidence-yellow");
    expect(b2?.textContent).toBe("62%");
    expect(b2?.getAttribute("aria-label")).toBe("Recognition confidence 62 percent");

    const b3 = cards[3].querySelector(".voice-confidence");
    expect(b3?.className).toContain("voice-confidence-red");
    expect(b3?.textContent).toBe("40%");
    expect(b3?.getAttribute("aria-label")).toBe("Recognition confidence 40 percent");

    expect(cards[4].querySelector(".voice-confidence")).toBeNull();
    expect(cards[5].querySelector(".voice-confidence")).toBeNull();

    const b6 = cards[6].querySelector(".voice-confidence");
    expect(b6?.textContent).toBe("90%");
    expect(b6?.className).toContain("voice-confidence-green");
    const b7 = cards[7].querySelector(".voice-confidence");
    expect(b7?.textContent).toBe("89%");
    expect(b7?.className).toContain("voice-confidence-orange");

    // The status label does not repeat the percentage.
    expect(cards[1].querySelector(".badge-voice-auto")?.textContent).toBe(
      "Recognized automatically",
    );
  });
});
