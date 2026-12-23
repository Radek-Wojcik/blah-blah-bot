import { type FormEvent, useRef, useState } from "react";
import { useBackend } from "../../backend-context";
import type { KnowledgeSource } from "../../ipc/types";
import { useAction } from "./useAction";

/** The folders and files the knowledge base reads. */
export function SourcesSection({
  cycleId,
  sources,
  scanning,
  onChanged,
}: {
  cycleId: string;
  sources: KnowledgeSource[];
  scanning: boolean;
  onChanged: () => Promise<void>;
}) {
  const backend = useBackend();
  const { busy, error, run } = useAction();
  const addRef = useRef<HTMLButtonElement>(null);
  const locked = busy || scanning;

  const add = (kind: KnowledgeSource["kind"]) =>
    run(async () => {
      const path =
        kind === "folder"
          ? await backend.pickFolder({ title: "Add a folder to the knowledge base" })
          : await backend.pickFile({
              kind: "document",
              title: "Add a file to the knowledge base",
            });
      if (path === null) return;
      await backend.knowledgeAddSource(cycleId, path, kind);
      await onChanged();
    });

  return (
    <div className="panel">
      <div className="panel-body">
        <h3 className="sub-head tight">Sources</h3>
        {sources.length === 0 ? (
          <p className="empty">
            No folders or files yet. Add the documents of this project, then preview the scan. The
            files are only read and stay on this computer.
          </p>
        ) : (
          <ul className="knowledge-sources">
            {sources.map((source) => (
              <SourceRow
                key={source.id}
                source={source}
                locked={locked}
                onUpdate={(indexOnly, exclude) =>
                  run(async () => {
                    await backend.knowledgeUpdateSource(cycleId, source.id, indexOnly, exclude);
                    await onChanged();
                  })
                }
                onRemove={() =>
                  run(async () => {
                    await backend.knowledgeRemoveSource(cycleId, source.id);
                    await onChanged();
                    // The focused button is gone with its row.
                    setTimeout(() => addRef.current?.focus());
                  })
                }
              />
            ))}
          </ul>
        )}
        {scanning && (
          <p className="section-hint">Sources can be changed when the scan has finished.</p>
        )}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        <div className="actions">
          <button
            ref={addRef}
            type="button"
            className="btn btn-small"
            disabled={locked}
            onClick={() => void add("folder")}
          >
            Add folder…
          </button>
          <button
            type="button"
            className="btn btn-small btn-ghost"
            disabled={locked}
            onClick={() => void add("file")}
          >
            Add file…
          </button>
        </div>
      </div>
    </div>
  );
}

function SourceRow({
  source,
  locked,
  onUpdate,
  onRemove,
}: {
  source: KnowledgeSource;
  locked: boolean;
  onUpdate: (indexOnly: boolean, exclude: string[]) => Promise<boolean>;
  onRemove: () => Promise<unknown>;
}) {
  const saved = source.exclude.join(", ");
  const [draft, setDraft] = useState<string | null>(null);
  const exclude = draft ?? saved;

  const saveExclusions = (event: FormEvent) => {
    event.preventDefault();
    const list = exclude
      .split(",")
      .map((part) => part.trim())
      .filter(Boolean);
    // What was typed stays when it was not accepted.
    void onUpdate(source.indexOnly, list).then((saved) => saved && setDraft(null));
  };

  return (
    <li aria-label={source.path}>
      <div className="knowledge-source-head">
        <code className="knowledge-path">{source.path}</code>
        <span className="badge">{source.kind}</span>
        {!source.available && <span className="badge badge-warn">not available</span>}
        <button
          type="button"
          className="btn btn-small btn-ghost"
          aria-label={`Remove ${source.path}`}
          disabled={locked}
          onClick={() => void onRemove()}
        >
          Remove
        </button>
      </div>
      {!source.available && (
        <p className="section-hint">
          It cannot be reached right now. What was read before stays searchable.
        </p>
      )}
      <label className="check knowledge-check">
        <input
          type="checkbox"
          checked={source.indexOnly}
          disabled={locked}
          onChange={(e) => void onUpdate(e.target.checked, source.exclude)}
        />
        Search only, leave out of the summary
      </label>
      {source.kind === "folder" && (
        <form className="form" onSubmit={saveExclusions}>
          <label>
            Excluded folders and files, separated by commas
            <span className="path-row">
              <input value={exclude} disabled={locked} onChange={(e) => setDraft(e.target.value)} />
              <button
                type="submit"
                className="btn btn-small btn-ghost"
                disabled={locked || exclude === saved}
              >
                Save exclusions
              </button>
            </span>
          </label>
        </form>
      )}
    </li>
  );
}
