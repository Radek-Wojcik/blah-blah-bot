import { type FormEvent, useState } from "react";
import { useBackend } from "../../backend-context";
import type { KnowledgeBrief } from "../../ipc/types";
import { useAction } from "./useAction";

/** The project summary and the owner's corrections to it, as plain text. */
export function BriefSection({
  cycleId,
  brief,
  onSaved,
}: {
  cycleId: string;
  brief: KnowledgeBrief;
  onSaved: (brief: KnowledgeBrief) => void;
}) {
  const backend = useBackend();
  const { busy, error, run } = useAction();
  // `null` until the owner types: a reload after a scan never replaces unsaved text.
  const [draft, setDraft] = useState<string | null>(null);
  const text = draft ?? brief.corrections;

  const save = (event: FormEvent) => {
    event.preventDefault();
    void run(async () => {
      onSaved(await backend.knowledgeSaveBrief(cycleId, text));
      setDraft(null);
    });
  };

  return (
    <div className="panel">
      <div className="panel-body">
        <h3 className="sub-head tight">Summary</h3>
        {brief.generated === null ? (
          <p className="section-hint">
            {brief.stale
              ? "The summary is out of date: a meeting it was written from has been deleted or changed. Scan again to write a new one."
              : "No summary yet. It is written from your files during a scan."}
          </p>
        ) : (
          <p className="knowledge-brief">{brief.generated}</p>
        )}
        <form className="form" onSubmit={save}>
          <label>
            Your corrections
            <textarea
              rows={5}
              value={text}
              disabled={busy}
              onChange={(e) => setDraft(e.target.value)}
            />
            <small>A scan never overwrites what you write here.</small>
          </label>
          {error && (
            <p className="error" role="alert">
              {error}
            </p>
          )}
          <div className="actions">
            <button
              type="submit"
              className="btn btn-small"
              disabled={busy || text === brief.corrections}
            >
              Save corrections
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
