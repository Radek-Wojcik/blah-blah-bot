import { useEffect, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { BackButton } from "../components/BackButton";
import { formatDateTimeUtc, formatDuration } from "../format";
import { useRecordingState } from "../hooks";
import { lookupProjectName, neutralSummaryFileName, useSaveNote } from "../note-export";
import type { JobState, MeetingDetails } from "../ipc/types";
import type { ContinueTarget } from "../navigation";
import { DECIDE_STATUS_TAG, DECIDE_STATUS_TITLE, needsStatusDecision } from "../publish";
import {
  canShowContinueButton,
  jobNeedsAbortPrompt,
  isContinuationGapLong,
  jobStateLabel,
} from "../processing";
import { DraftEditor } from "./DraftEditor";
import { ExternalLink } from "./ExternalLink";
import { Modal } from "./Modal";
import { isSafeHttpUrl } from "./ProjectDetail";
import { SpeakersView } from "./Speakers";
import { TranscriptView } from "./Transcript";

export type MeetingDetailTab = "draft" | "transcript" | "speakers";

export interface MeetingDetailViewProps {
  meetingId: string;
  initialTab?: MeetingDetailTab;
  highlightMs?: number | null;
  onTabChange?: (tab: MeetingDetailTab) => void;
  onBack: () => void;
  onOpenQueue: () => void;
  onContinueMeeting?: (target: ContinueTarget) => void;
}

/**
 * Tabbed meeting workspace combining Draft & Report, Transcript, and Speakers views, plus a
 * one-click local Markdown (.md) export button in the header.
 */
export function MeetingDetailView({
  meetingId,
  initialTab = "draft",
  highlightMs = null,
  onTabChange,
  onBack,
  onOpenQueue,
  onContinueMeeting,
}: MeetingDetailViewProps) {
  const backend = useBackend();
  const recording = useRecordingState();
  const [tab, setTab] = useState<MeetingDetailTab>(initialTab);
  const [prevInitialTab, setPrevInitialTab] = useState<MeetingDetailTab>(initialTab);
  const [jumpMs, setJumpMs] = useState<number | null>(highlightMs);
  const [details, setDetails] = useState<MeetingDetails | null>(null);
  const [continuePrompt, setContinuePrompt] = useState<{
    step: "abort" | "gap";
    abortProcessing: boolean;
  } | null>(null);
  const note = useSaveNote(meetingId);
  const noteBusy = useRef(false);

  if (prevInitialTab !== initialTab) {
    setPrevInitialTab(initialTab);
    setTab(initialTab);
  }

  const selectTab = (next: MeetingDetailTab) => {
    setTab(next);
    onTabChange?.(next);
  };

  useEffect(() => {
    let cancelled = false;
    let lastJobState: JobState | null | undefined = undefined;
    const load = () => {
      void backend
        .getMeeting(meetingId)
        .then((d) => {
          if (!cancelled) {
            lastJobState = d.summary.job ?? null;
            setDetails(d);
          }
        })
        .catch(() => undefined);
    };
    load();
    let offMeetings: (() => void) | undefined;
    let offOutbox: (() => void) | undefined;
    let offQueue: (() => void) | undefined;
    let offDraft: (() => void) | undefined;
    void backend.onMeetingsChanged(load).then((u) => {
      if (cancelled) u();
      else offMeetings = u;
    });
    void backend.onOutboxChanged(load).then((u) => {
      if (cancelled) u();
      else offOutbox = u;
    });
    // Deciding a status change only changes the draft.
    void backend
      .onDraftChanged((id) => {
        if (id === meetingId) load();
      })
      .then((u) => {
        if (cancelled) u();
        else offDraft = u;
      });
    void backend
      .onQueueChanged((q) => {
        const nextJobState = q.jobs.find((j) => j.meetingId === meetingId)?.state ?? null;
        if (lastJobState === undefined || nextJobState !== lastJobState) {
          lastJobState = nextJobState;
          load();
        }
      })
      .then((u) => {
        if (cancelled) u();
        else offQueue = u;
      });
    return () => {
      cancelled = true;
      offMeetings?.();
      offOutbox?.();
      offQueue?.();
      offDraft?.();
    };
  }, [backend, meetingId]);

  const summary = details?.summary;
  const heading = summary?.shortTitle?.trim() || summary?.title || meetingId;
  const downloadNote = async () => {
    if (noteBusy.current) return;
    noteBusy.current = true;
    try {
      const projectName = await lookupProjectName(backend, summary?.cycleId);
      // The same date the draft editor uses (`draft.date`, the local meeting date); without a
      // draft fall back to the local date of the start time.
      let date = "";
      try {
        date = (await backend.getDraft(meetingId)).draft.date;
      } catch {
        date = summary ? localIsoDate(summary.startedUnixMs) : "";
      }
      await note.save(neutralSummaryFileName(projectName, date));
    } finally {
      noteBusy.current = false;
    }
  };
  const safeReportUrl = isSafeHttpUrl(summary?.reportUrl) ? summary.reportUrl : null;

  return (
    <>
      <div className="page-head">
        <div className="page-head-start">
          <BackButton label="Back" onClick={onBack} />
          <div>
            <h2>
              <span className="glitch" data-text={heading}>
                {heading}
              </span>
            </h2>
            {summary && (
              <p className="card-when" style={{ margin: "4px 0 0" }}>
                {formatDateTimeUtc(summary.startedUnixMs)} UTC
                {summary.durationMs !== null && ` · ${formatDuration(summary.durationMs)}`}
                {summary.shortTitle &&
                  summary.shortTitle !== summary.title &&
                  ` · ${summary.title}`}
                {summary.job && (
                  <>
                    {" "}
                    <span className={`badge badge-job-${summary.job}`}>
                      {jobStateLabel(summary.job)}
                    </span>
                  </>
                )}
                {summary.needsReprocess && (
                  <>
                    {" "}
                    <span
                      className="badge badge-warn"
                      title="New continued audio was added to this meeting. Reprocess to update the transcript and report."
                    >
                      Needs reprocess
                    </span>
                  </>
                )}
                {summary.speakersConfirmationNeeded && (
                  <>
                    {" "}
                    <button
                      type="button"
                      className="badge badge-warn badge-warn-btn"
                      title="Automatic publishing is waiting because some speakers are not confirmed above the recognition threshold. Click to open Speakers."
                      onClick={() => selectTab("speakers")}
                    >
                      <span aria-hidden="true">&#9888;</span> Action needed: confirm speakers
                    </button>
                  </>
                )}
                {needsStatusDecision(summary) && (
                  <>
                    {" "}
                    <button
                      type="button"
                      className="badge badge-warn badge-warn-btn"
                      title={DECIDE_STATUS_TITLE}
                      onClick={() => selectTab("draft")}
                    >
                      <span aria-hidden="true">&#9888;</span> {DECIDE_STATUS_TAG}
                    </button>
                  </>
                )}
                {summary.skipTasks && (
                  <>
                    {" "}
                    <span
                      className="badge"
                      title="Tasks are not created or published for this recording."
                    >
                      No tasks
                    </span>
                  </>
                )}
              </p>
            )}
          </div>
        </div>

        <span className="head-actions">
          {summary &&
            summary.cycleId &&
            onContinueMeeting &&
            canShowContinueButton(summary, false) && (
              <button
                type="button"
                className="btn btn-small"
                disabled={recording.status === "recording"}
                title="Continue recording into this meeting"
                aria-label="Continue recording into this meeting"
                onClick={() => {
                  if (jobNeedsAbortPrompt(summary.job)) {
                    setContinuePrompt({ step: "abort", abortProcessing: false });
                  } else if (isContinuationGapLong(summary)) {
                    setContinuePrompt({ step: "gap", abortProcessing: false });
                  } else {
                    onContinueMeeting({
                      meetingId: summary.id,
                      title: heading,
                      cycleId: summary.cycleId!,
                      abortProcessing: false,
                    });
                  }
                }}
              >
                <span aria-hidden="true">&#9654;</span> Continue
              </button>
            )}
          {safeReportUrl && (
            <ExternalLink className="btn btn-small" href={safeReportUrl}>
              View on GitHub
            </ExternalLink>
          )}
          <button
            type="button"
            className="btn btn-small btn-record"
            disabled={note.saving}
            onClick={() => void downloadNote()}
          >
            {note.saving ? "Saving…" : "Download note (.md)"}
          </button>
        </span>
      </div>

      {summary?.audioWarning && (
        <p className="pick-warning" role="status">
          {summary.audioWarning}
        </p>
      )}
      {continuePrompt && summary && summary.cycleId && onContinueMeeting && (
        <Modal
          title={
            continuePrompt.step === "abort"
              ? "Stop processing and continue recording?"
              : "Continue recording into an older meeting?"
          }
          onClose={() => setContinuePrompt(null)}
        >
          <p className="section-hint">
            {continuePrompt.step === "abort" ? (
              <>
                <strong>{heading}</strong> is currently being processed. Stop processing safely and
                continue recording? The combined recording will be processed from the beginning once
                you stop.
              </>
            ) : (
              <>
                More than 24 hours have passed since <strong>{heading}</strong> ended. Are you sure
                you want to continue recording into this meeting instead of starting a new one?
              </>
            )}
          </p>
          <div className="actions">
            <button
              type="button"
              className="btn btn-small btn-ghost"
              onClick={() => setContinuePrompt(null)}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-small btn-record"
              onClick={() => {
                const { step, abortProcessing } = continuePrompt;
                if (step === "abort" && isContinuationGapLong(summary)) {
                  setContinuePrompt({ step: "gap", abortProcessing: true });
                  return;
                }
                setContinuePrompt(null);
                onContinueMeeting({
                  meetingId: summary.id,
                  title: heading,
                  cycleId: summary.cycleId!,
                  abortProcessing: step === "abort" ? true : abortProcessing,
                });
              }}
            >
              {continuePrompt.step === "abort" ? "Stop and continue" : "Continue anyway"}
            </button>
          </div>
        </Modal>
      )}
      {note.savedPath && (
        <p className="valid-note" role="status">
          Saved note to {note.savedPath}
        </p>
      )}
      {note.error && (
        <p className="error" role="alert">
          {note.error}
        </p>
      )}

      <div className="pane-toggle" role="tablist" aria-label="Meeting sections">
        <button
          type="button"
          role="tab"
          aria-selected={tab === "draft"}
          className={tab === "draft" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          onClick={() => selectTab("draft")}
        >
          Draft &amp; Report
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "transcript"}
          className={tab === "transcript" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          onClick={() => selectTab("transcript")}
        >
          Transcript
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "speakers"}
          className={tab === "speakers" ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"}
          onClick={() => selectTab("speakers")}
        >
          Speakers
        </button>
      </div>

      {tab === "draft" && (
        <DraftEditor
          meetingId={meetingId}
          onOpenTranscript={(atMs) => {
            setJumpMs(atMs);
            selectTab("transcript");
          }}
          onOpenQueue={onOpenQueue}
        />
      )}
      {tab === "transcript" && (
        <TranscriptView
          meetingId={meetingId}
          highlightMs={jumpMs}
          onOpenSpeakers={() => selectTab("speakers")}
        />
      )}
      {tab === "speakers" && (
        <SpeakersView meetingId={meetingId} onOpenTranscript={() => selectTab("transcript")} />
      )}
    </>
  );
}

function localIsoDate(unixMs: number): string {
  const d = new Date(unixMs);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}
