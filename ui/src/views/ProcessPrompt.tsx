import { useEffect, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { errorMessage, useRecordingState } from "../hooks";
import { type StepId, stepForCode, stepForError } from "../first-run";
import type { LlmKind } from "../ipc/types";
import { Modal } from "./Modal";
import {
  BackendChoice,
  CloudConfirmDialog,
  processOptions,
  useLlmSettings,
} from "./ProcessDialogs";

/**
 * The "Process now or later?" dialog shown after a recording stops, only while the setting
 * "after a recording stops" is "ask".
 *
 * Placement: the stop can come from the tray widget, a hotkey or (in the future) the main
 * window, and either window may be the only one that is open, so both windows render this
 * component and each watches the recording state itself. When both are open, the first
 * answer "now" closes the other dialog as soon as the job shows up in the queue; an answer
 * "later" in one window leaves the dialog of the other window until it is answered too.
 * Starting the same job twice is harmless because the backend creates a job only once.
 *
 * The prompt also asks which language model makes the draft (the local model unless the user
 * picks another). Choosing the cloud opens a confirmation of what would be sent; there is no
 * automatic fallback to it.
 */
export function ProcessPrompt(props: { onOpenSetup?: (step: StepId, reason: string) => void }) {
  const backend = useBackend();
  const recording = useRecordingState();
  const [pending, setPending] = useState<string | null>(null);
  const [autoFailed, setAutoFailed] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [pick, setPick] = useState<LlmKind | null>(null);
  const [cloud, setCloud] = useState(false);
  const [setupStep, setSetupStep] = useState<StepId | null>(null);
  const llm = useLlmSettings(pending);
  const lastRecorded = useRef<string | null>(null);

  // A transition from recording to idle is the stop of that meeting.
  useEffect(() => {
    if (recording.status === "recording") {
      lastRecorded.current = recording.meetingId;
      return;
    }
    const id = lastRecorded.current;
    lastRecorded.current = null;
    if (id === null) return;
    let cancelled = false;
    void backend.getProcessingSettings().then((s) => {
      if (!cancelled && s.processAfterRecording === "ask") {
        setAutoFailed(false);
        setError(null);
        setSetupStep(null);
        setPick(null);
        setCloud(false);
        setPending(id);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [backend, recording.status, recording.meetingId]);

  // Surface automatic post-recording enqueue failures instead of dropping them silently.
  useEffect(() => {
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend
      .onAutoProcessFailed((evt) => {
        if (cancelled) return;
        setAutoFailed(true);
        setCloud(false);
        setPick(null);
        setError(evt.message);
        setSetupStep(stepForCode(evt.code));
        setPending(evt.meetingId);
      })
      .then((u) => {
        if (cancelled) u();
        else off = u;
      });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend]);

  // Another window answered "now": the meeting has an active/queued job, nothing left to ask.
  // A persisted "failed" job from an automatic-enqueue error must NOT dismiss this prompt.
  useEffect(() => {
    if (pending === null) return;
    let off: (() => void) | undefined;
    let cancelled = false;
    void backend
      .onQueueChanged((q) => {
        if (q.jobs.some((j) => j.meetingId === pending && j.state !== "failed")) {
          setAutoFailed(false);
          setPending(null);
        }
      })
      .then((u) => {
        if (cancelled) u();
        else off = u;
      });
    return () => {
      cancelled = true;
      off?.();
    };
  }, [backend, pending]);

  if (pending === null) return null;

  const run = (options?: Parameters<typeof backend.processMeeting>[1]) => {
    setAutoFailed(false);
    setError(null);
    setSetupStep(null);
    backend
      .processMeeting(pending, options)
      .then(() => {
        setAutoFailed(false);
        setCloud(false);
        setPending(null);
      })
      .catch((e) => {
        setCloud(false);
        setError(errorMessage(e));
        setSetupStep(stepForError(e));
      });
  };
  const kind = pick ?? llm?.defaultKind ?? "managed";
  const now = () => {
    const options = llm ? processOptions(llm, kind) : undefined;
    // "No draft" sends nothing, so there is nothing to confirm.
    if (kind === "cloud" && !options?.noDraft) setCloud(true);
    else run(options);
  };

  if (cloud) {
    // A just-recorded meeting has no transcript, so the dialog explains that the confirmation
    // comes later and offers to process locally up to the transcript.
    return (
      <CloudConfirmDialog
        meetingId={pending}
        onCancel={() => setCloud(false)}
        onConfirmed={() => run({ llm: { kind: "cloud" } })}
        onProcessLocally={() => run(llm ? processOptions(llm, llm.defaultKind) : undefined)}
      />
    );
  }

  return (
    <Modal
      title={autoFailed ? "Automatic processing could not start" : "Process now or later?"}
      onClose={() => {
        setAutoFailed(false);
        setPending(null);
      }}
      footer={
        <div className="actions">
          {error && setupStep && props.onOpenSetup && (
            <button
              className="btn"
              onClick={() => {
                props.onOpenSetup?.(setupStep, error);
                setAutoFailed(false);
                setPending(null);
              }}
            >
              Open setup
            </button>
          )}
          <button
            className="btn btn-ghost"
            onClick={() => {
              setAutoFailed(false);
              setPending(null);
            }}
          >
            Later
          </button>
          <button className="btn btn-record" autoFocus onClick={now}>
            Process now
          </button>
        </div>
      }
    >
      <p className="modal-text">
        {autoFailed
          ? "The recording is saved, but automatic processing could not be queued."
          : "The recording is saved. Processing creates the transcript and can use the GPU for a while."}
      </p>
      {llm && <BackendChoice settings={llm} value={kind} onChange={setPick} />}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
    </Modal>
  );
}
