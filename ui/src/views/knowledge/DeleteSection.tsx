import { type KeyboardEvent, useEffect, useRef, useState } from "react";
import { useAction } from "./useAction";

/** Deleting the knowledge base, with a confirmation. */
export function DeleteSection({ onDelete }: { onDelete: () => Promise<void> }) {
  const { busy, error, run } = useAction();
  const [confirming, setConfirming] = useState(false);
  const openRef = useRef<HTMLButtonElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const wasConfirming = useRef(false);

  // Focus follows the confirmation: to the safe choice, and back again.
  useEffect(() => {
    if (confirming) cancelRef.current?.focus();
    else if (wasConfirming.current) openRef.current?.focus();
    wasConfirming.current = confirming;
  }, [confirming]);

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape" && !busy) setConfirming(false);
  };

  return (
    <fieldset className="danger-zone">
      <legend>Danger zone</legend>
      {!confirming ? (
        <div className="actions">
          <button
            ref={openRef}
            type="button"
            className="btn btn-small btn-stop"
            onClick={() => setConfirming(true)}
          >
            Delete knowledge base
          </button>
        </div>
      ) : (
        <div role="group" aria-label="Confirm knowledge base deletion" onKeyDown={onKeyDown}>
          <p className="section-hint">
            This permanently deletes the index, the summary, your corrections and the list of
            sources of this project. Your own files and meetings are not touched.
          </p>
          <div className="actions">
            <button
              ref={cancelRef}
              type="button"
              className="btn btn-small btn-ghost"
              disabled={busy}
              onClick={() => setConfirming(false)}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-small btn-stop"
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  await onDelete();
                  setConfirming(false);
                })
              }
            >
              Confirm delete
            </button>
          </div>
        </div>
      )}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
    </fieldset>
  );
}
