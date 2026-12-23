import { useState } from "react";
import { useBackend } from "../../backend-context";
import { formatDateTimeUtc } from "../../format";
import type {
  KnowledgeOverview,
  KnowledgePreview,
  KnowledgeProgress,
  KnowledgeScan,
  KnowledgeSkippedFile,
} from "../../ipc/types";
import { ERROR_MESSAGES, SKIP_REASONS } from "./labels";
import { useAction } from "./useAction";

const WARNINGS: Record<KnowledgePreview["warnings"][number], string> = {
  many_files: "There are many files. The first scan can take hours.",
  many_pages: "There are many pages. The first scan can take hours.",
};

/** Also for a code this version of the screen does not know. */
const errorText = (code: keyof typeof ERROR_MESSAGES) =>
  ERROR_MESSAGES[code] ?? ERROR_MESSAGES.internal;

/** The preview, the running scan and what the index holds. */
export function ScanSection({
  cycleId,
  overview,
  skipped,
  outcome,
  modelReady,
  onChanged,
}: {
  cycleId: string;
  overview: KnowledgeOverview;
  skipped: KnowledgeSkippedFile[];
  outcome: KnowledgeProgress | null;
  modelReady: boolean;
  onChanged: () => Promise<void>;
}) {
  const backend = useBackend();
  const { busy, error, run } = useAction();
  // A preview belongs to the sources it was made for; a change of them hides it.
  const signature = JSON.stringify(overview.sources);
  const [made, setMade] = useState<{ signature: string; preview: KnowledgePreview } | null>(null);
  const { scan, index, sources } = overview;
  const preview = !scan && made?.signature === signature ? made.preview : null;

  const stopped = outcome?.state === "cancelled" || outcome?.state === "failed";
  const unfinished = stopped || (modelReady && !!index && index.embeddedChunks < index.chunks);

  const start = () =>
    run(async () => {
      await backend.knowledgeStartScan(cycleId);
      // Only now: a refused start keeps the preview and with it the button.
      setMade(null);
      await onChanged();
    });

  return (
    <div className="panel">
      <div className="panel-body">
        <h3 className="sub-head tight">Scan</h3>

        {index ? (
          <>
            <dl className="stats">
              <div>
                <dt>Files</dt>
                <dd>{index.files}</dd>
              </div>
              <div>
                <dt>Searchable by words</dt>
                <dd>{index.chunks}</dd>
              </div>
              <div>
                <dt>Searchable by meaning</dt>
                <dd>
                  {index.embeddedChunks} of {index.chunks}
                </dd>
              </div>
            </dl>
            {index.lastScanUnixMs !== null && (
              <p className="section-hint">
                Last scan: {formatDateTimeUtc(index.lastScanUnixMs)} UTC
              </p>
            )}
          </>
        ) : (
          !scan && <p className="section-hint">Nothing has been scanned yet.</p>
        )}

        {scan && <ScanProgress scan={scan} modelReady={modelReady} />}

        {outcome?.state === "done" && !scan && (
          <p role="status">
            Scan finished.
            {outcome.error && ` The summary was not updated. ${errorText(outcome.error)}`}
          </p>
        )}
        {outcome?.state === "cancelled" && !scan && (
          <p role="status">
            Scan cancelled. You can resume it.
            {outcome.error && ` ${errorText(outcome.error)}`}
          </p>
        )}
        {outcome?.state === "failed" && !scan && (
          <p className="error" role="alert">
            Scan failed. {errorText(outcome.error ?? "internal")}
          </p>
        )}

        {preview && <Preview preview={preview} />}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}

        <div className="actions">
          {scan ? (
            <button
              type="button"
              className="btn btn-small btn-stop"
              disabled={busy}
              onClick={() => void run(() => backend.knowledgeCancelScan(cycleId))}
            >
              Cancel scan
            </button>
          ) : (
            // Without sources a scan still removes what an index holds of the removed ones.
            (sources.length > 0 || index) && (
              <>
                {sources.length > 0 && (
                  <button
                    type="button"
                    className="btn btn-small btn-ghost"
                    disabled={busy}
                    onClick={() =>
                      void run(async () =>
                        setMade({ signature, preview: await backend.knowledgePreview(cycleId) }),
                      )
                    }
                  >
                    Preview scan
                  </button>
                )}
                {(preview || index || stopped) && (
                  <button
                    type="button"
                    className="btn btn-small"
                    disabled={busy}
                    onClick={() => void start()}
                  >
                    {unfinished ? "Resume scan" : index ? "Scan again" : "Start scan"}
                  </button>
                )}
              </>
            )
          )}
        </div>

        {skipped.length > 0 && (
          <details className="warnings">
            <summary>Skipped files ({skipped.length})</summary>
            <ul>
              {skipped.map((item) => (
                <li key={`${item.sourceId}/${item.file}`}>
                  <code className="knowledge-path">{item.file}</code>: {SKIP_REASONS[item.reason]}
                </li>
              ))}
            </ul>
          </details>
        )}
      </div>
    </div>
  );
}

function Preview({ preview }: { preview: KnowledgePreview }) {
  const minutes =
    preview.estimatedSeconds === null ? null : Math.ceil(preview.estimatedSeconds / 60);
  return (
    <div role="region" aria-label="Scan preview">
      <p>
        To read: {preview.files} files, {(preview.bytes / 1_000_000).toFixed(1)} MB, {preview.pages}{" "}
        pages. {minutes === null ? "The time cannot be estimated." : `About ${minutes} min.`}
      </p>
      {preview.warnings.map((warning) => (
        <p key={warning} className="badge-warn">
          {WARNINGS[warning]}
        </p>
      ))}
      {preview.skipped.length > 0 && (
        <p className="section-hint">
          Left out:{" "}
          {preview.skipped.map((s) => `${s.count} (${SKIP_REASONS[s.reason]})`).join(", ")}.
        </p>
      )}
    </div>
  );
}

/** Words and meaning are shown separately: words are searchable long before meaning. */
function ScanProgress({ scan, modelReady }: { scan: KnowledgeScan; modelReady: boolean }) {
  const current = scan.total > 0 ? Math.round((scan.done / scan.total) * 100) : 0;
  const { phase } = scan;
  return (
    <div>
      <Bar label="Words" percent={phase === "words" ? current : 100} />
      {modelReady || phase === "meaning" ? (
        <Bar
          label="Meaning"
          percent={phase === "words" ? 0 : phase === "meaning" ? current : 100}
        />
      ) : (
        <p className="section-hint">Search by meaning needs the search model.</p>
      )}
      {phase === "brief" && <Bar label="Summary" percent={current} />}
    </div>
  );
}

function Bar({ label, percent }: { label: string; percent: number }) {
  return (
    <div className="progress-row">
      <span className="knowledge-bar-label">{label}</span>
      <span
        className="progress"
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent}
      >
        <span className="progress-fill" style={{ width: `${percent}%` }} />
      </span>
      <span className="progress-pct">{percent}%</span>
    </div>
  );
}
