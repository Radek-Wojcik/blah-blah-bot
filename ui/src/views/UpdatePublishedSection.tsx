import { createPortal } from "react-dom";
import type { MeetingUpdateResult, UpdatePreview } from "../ipc/types";
import { OP_TARGET_LABELS, updateResultSummary } from "../publish";
import { Modal } from "./Modal";

/**
 * Confirmation dialog shown before `publishMeetingUpdate` queues anything (N-10 / N-14):
 * displays the update title and exactly what will go where, per target.
 */
export function UpdateConfirmDialog(props: {
  preview: UpdatePreview;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { preview, busy, onCancel, onConfirm } = props;
  return createPortal(
    <Modal title="Update published meeting?" onClose={onCancel} wide>
      <p className="modal-text modal-strong">{preview.title}</p>
      <p className="modal-text">
        The following updates will be sent to the targets where this meeting was published:
      </p>
      <ul className="plan-lines" aria-label="Planned updates">
        {preview.lines.map((entry, idx) => (
          <li key={`${entry.target}:${idx}`}>
            <span className="chip">{OP_TARGET_LABELS[entry.target]}</span> {entry.line}
          </li>
        ))}
      </ul>
      {preview.notes.map((note, idx) => (
        <p key={idx} className="notice">
          {note}
        </p>
      ))}
      <div className="actions">
        <button type="button" className="btn btn-ghost" autoFocus onClick={onCancel}>
          Cancel
        </button>
        <button
          type="button"
          className="btn btn-record"
          disabled={busy || preview.lines.length === 0}
          onClick={onConfirm}
        >
          {busy ? "Updating…" : "Send update"}
        </button>
      </div>
    </Modal>,
    document.body,
  );
}

/**
 * Post-publication update controls inside PublishPanel (N-10 / N-14):
 * shows unsent changes indicator, per-target preview lines, "Update published..." button,
 * and per-target results/notes after sending.
 */
export function UpdatePublishedSection(props: {
  preview: UpdatePreview;
  busy: boolean;
  /** The preview is older than the last change. */
  stale: boolean;
  sending: boolean;
  hasNewDraft: boolean;
  lastResult: MeetingUpdateResult | null;
  /** The last update did not write `meeting.json`. */
  meetingJsonWarning: string | null;
  onRequestUpdate: () => void;
}) {
  const { preview, busy, stale, sending, hasNewDraft, lastResult, onRequestUpdate } = props;
  const nonPublicBlocks = preview.blocks.filter((b) => b.code !== "public_repo_unconfirmed");
  const canUpdate =
    preview.unsentChanges &&
    !busy &&
    !stale &&
    !sending &&
    !hasNewDraft &&
    preview.busyCode === null &&
    nonPublicBlocks.length === 0;
  const resultSummary = lastResult ? updateResultSummary(lastResult) : null;
  const extraResultNotes = lastResult ? lastResult.notes.filter((n) => n !== resultSummary) : [];

  return (
    <div className="topics-diff" aria-label="Update published">
      <div className="publish-head">
        <h4 className="sub-head tight">Update published</h4>
        {preview.unsentChanges && <span className="badge badge-job-queued">Unsent changes</span>}
        <button
          type="button"
          className="btn btn-small btn-record"
          disabled={!canUpdate}
          onClick={onRequestUpdate}
        >
          {busy ? "Updating…" : "Update published..."}
        </button>
      </div>
      <p className="section-hint">
        Saved in the app. Click Update published... to send it where the report was published.
      </p>
      {preview.unsentChanges && preview.lines.length > 0 && (
        <ul className="plan-lines" aria-label="Unsent updates">
          {preview.lines.map((entry, idx) => (
            <li key={`${entry.target}:${idx}`}>
              <span className="chip">{OP_TARGET_LABELS[entry.target]}</span> {entry.line}
            </li>
          ))}
        </ul>
      )}
      {!preview.unsentChanges && !preview.busyMessage && !lastResult && (
        <p className="section-hint">All published targets are up to date.</p>
      )}
      {preview.busyMessage && (
        <p className="notice" role="status">
          {preview.busyMessage}
        </p>
      )}
      {nonPublicBlocks.map((b) => (
        <p key={b.code} className="error" role="alert">
          {b.message}
        </p>
      ))}
      {preview.notes.map((n, idx) => (
        <p key={idx} className="notice">
          {n}
        </p>
      ))}
      {resultSummary && (
        <p className="valid-note" role="status">
          {resultSummary}
        </p>
      )}
      {extraResultNotes.map((n, idx) => (
        <p key={idx} className="notice" role="status">
          {n}
        </p>
      ))}
      {props.meetingJsonWarning && (
        <p className="notice notice-warn" role="alert">
          {props.meetingJsonWarning}
        </p>
      )}
    </div>
  );
}
