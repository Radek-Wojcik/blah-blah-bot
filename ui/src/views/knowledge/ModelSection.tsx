import { useBackend } from "../../backend-context";
import type { KnowledgeModelProgress, KnowledgeModelStatus } from "../../ipc/types";
import { useAction } from "./useAction";

/** The optional search model: its state and the download. */
export function ModelSection({
  model,
  progress,
  onChanged,
}: {
  model: KnowledgeModelStatus | null;
  progress: KnowledgeModelProgress | null;
  onChanged: () => Promise<void>;
}) {
  const backend = useBackend();
  const { busy, error, run } = useAction();
  if (!model) return null;
  const percent = Math.round((progress?.fraction ?? 0) * 100);

  return (
    <div className="panel">
      <div className="panel-body">
        <h3 className="sub-head tight">Search model</h3>
        {model.downloading ? (
          <>
            <div className="progress-row">
              <span
                className="progress"
                role="progressbar"
                aria-label="Search model download"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={percent}
              >
                <span className="progress-fill" style={{ width: `${percent}%` }} />
              </span>
              <span className="progress-pct">{percent}%</span>
            </div>
            <div className="actions">
              <button
                type="button"
                className="btn btn-small btn-stop"
                disabled={busy}
                onClick={() => void run(() => backend.knowledgeCancelModelDownload())}
              >
                Cancel download
              </button>
            </div>
          </>
        ) : model.status === "ready" ? (
          <p className="section-hint">Downloaded. Search works by words and by meaning.</p>
        ) : model.status === null ? (
          <p className="section-hint">
            The search model cannot be checked until processing is set up. Search works by words.
          </p>
        ) : (
          <>
            <p className="section-hint">
              Without it, search works by words only. With it, it also finds passages by meaning. It
              is optional and meetings are processed without it.
            </p>
            <div className="actions">
              <button
                type="button"
                className="btn btn-small"
                disabled={busy}
                onClick={() =>
                  void run(async () => {
                    await backend.knowledgeDownloadModel();
                    await onChanged();
                  })
                }
              >
                {model.status === "older" ? "Update" : "Download"} search model ({model.sizeMb} MB)
              </button>
            </div>
          </>
        )}
        {progress?.state === "failed" && !model.downloading && (
          <p className="error" role="alert">
            Download failed: {progress.message}
          </p>
        )}
        {progress?.state === "cancelled" && !model.downloading && (
          <p role="status">Download cancelled.</p>
        )}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}
