import { useState } from "react";
import { useBackend } from "../backend-context";
import { HelpPopover } from "../components/HelpPopover";
import { errorMessage } from "../hooks";

export interface ProjectMemorySectionProps {
  cycleId: string;
}

/**
 * The only control of the hidden project memory: "Reset project memory", with a confirmation.
 * The memory is learned by the app after approved meetings and is never shown, so there is no
 * preview of its content here.
 */
export function ProjectMemorySection({ cycleId }: ProjectMemorySectionProps) {
  const backend = useBackend();
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const reset = async () => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await backend.resetProjectMemory(cycleId);
      setDone(true);
      setConfirming(false);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="project-memory-box" aria-label="Project memory">
      <div className="field-label-row">
        <h4 className="field-head" style={{ margin: 0 }}>
          Project memory
        </h4>
        <HelpPopover
          title="Project memory"
          text="The app learns what matters in this project (goal, roles, terms, ongoing topics, key decisions) after each approved meeting and uses it as background for later notes. It is stored only on this computer, is never published and is not shown anywhere. When a cloud backend is used, it is sent to the model provider together with the meeting text."
        />
      </div>
      {!confirming ? (
        <div className="actions">
          <button
            className="btn btn-small btn-ghost"
            type="button"
            onClick={() => {
              setDone(false);
              setError(null);
              setConfirming(true);
            }}
          >
            Reset project memory
          </button>
          {done && <small className="muted">Project memory was reset.</small>}
        </div>
      ) : (
        <div className="form" aria-label="Confirm project memory reset">
          <p className="section-hint">
            The app will forget what it learned about this project and start again from the next
            meeting. Your meetings and notes are not changed.
          </p>
          <div className="actions">
            <button
              className="btn btn-small btn-stop"
              type="button"
              disabled={busy}
              onClick={() => void reset()}
            >
              Confirm reset
            </button>
            <button
              className="btn btn-small btn-ghost"
              type="button"
              disabled={busy}
              onClick={() => setConfirming(false)}
            >
              Cancel
            </button>
          </div>
        </div>
      )}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
