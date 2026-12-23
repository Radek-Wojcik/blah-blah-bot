import { useCallback, useEffect, useRef, useState } from "react";
import { useBackend } from "../../backend-context";
import { errorMessage } from "../../hooks";
import { isIpcError } from "../../ipc/tauri";
import type {
  KnowledgeBrief,
  KnowledgeModelProgress,
  KnowledgeModelStatus,
  KnowledgeOverview,
  KnowledgeProgress,
  KnowledgeSkippedFile,
} from "../../ipc/types";
import { BriefSection } from "./BriefSection";
import { DeleteSection } from "./DeleteSection";
import { ERROR_MESSAGES } from "./labels";
import { ModelSection } from "./ModelSection";
import { ScanSection } from "./ScanSection";
import { SourcesSection } from "./SourcesSection";
import "./knowledge.css";

interface Loaded {
  overview: KnowledgeOverview;
  skipped: KnowledgeSkippedFile[];
  brief: KnowledgeBrief;
}

/** The knowledge base of a project: its folders, scan and summary. */
export function KnowledgeView({ cycleId }: { cycleId: string }) {
  const backend = useBackend();
  const [data, setData] = useState<Loaded | null>(null);
  const [loadError, setLoadError] = useState<{
    text: string;
    newer: boolean;
    /** Deleting the knowledge base may be the way out. */
    deletable: boolean;
  } | null>(null);
  const [outcome, setOutcome] = useState<KnowledgeProgress | null>(null);
  const [model, setModel] = useState<KnowledgeModelStatus | null>(null);
  const [download, setDownload] = useState<KnowledgeModelProgress | null>(null);
  /** Changes when the knowledge base is deleted, so that unsaved text and previews are dropped. */
  const [generation, setGeneration] = useState(0);
  const latest = useRef(0);
  const latestModel = useRef(0);
  /** The end of a scan of a deleted knowledge base can arrive late: it says nothing any more. */
  const deleted = useRef(false);

  const reload = useCallback(async () => {
    const mine = ++latest.current;
    try {
      const [overview, skipped, brief] = await Promise.all([
        backend.knowledgeOverview(cycleId),
        // Only a detail: a busy index must not take the screen (and "Cancel scan") away.
        backend.knowledgeSkippedFiles(cycleId).catch(() => null),
        backend.knowledgeBrief(cycleId),
      ]);
      if (mine !== latest.current) return;
      setData((d) => ({ overview, skipped: skipped ?? d?.skipped ?? [], brief }));
      setLoadError(null);
    } catch (e) {
      if (mine !== latest.current) return;
      const newer = isIpcError(e) && e.code === "newer_database";
      setData(null);
      setLoadError({
        text: newer ? ERROR_MESSAGES.newer_database : errorMessage(e),
        newer,
        // A damaged file of the knowledge base is reported as `internal`.
        deletable: newer || (isIpcError(e) && e.code === "internal"),
      });
    }
  }, [backend, cycleId]);

  const reloadModel = useCallback(async () => {
    const mine = ++latestModel.current;
    try {
      const status = await backend.knowledgeModelStatus();
      if (mine === latestModel.current) setModel(status);
    } catch {
      if (mine === latestModel.current) setModel(null);
    }
  }, [backend]);

  useEffect(() => {
    let stopped = false;
    const offs: (() => void)[] = [];
    const keep = (off: () => void) => (stopped ? off() : offs.push(off));
    let downloading = false;
    // Listen before loading, so that the end of a scan cannot slip in between.
    void (async () => {
      keep(
        await backend.onKnowledgeProgress((progress) => {
          if (stopped || progress.cycleId !== cycleId) return;
          if (progress.state === "running") {
            deleted.current = false;
            setOutcome(null);
            setData((d) => d && { ...d, overview: { ...d.overview, scan: progress.scan } });
          } else if (!deleted.current) {
            setOutcome(progress);
            void reload();
          }
        }),
      );
      keep(
        await backend.onKnowledgeModelProgress((progress) => {
          if (stopped) return;
          setDownload(progress);
          // Asking for the status starts a process: not for every step of the download.
          if (progress.state === "running" && downloading) return;
          downloading = progress.state === "running";
          void reloadModel();
        }),
      );
      if (stopped) return;
      await Promise.all([reload(), reloadModel()]);
    })();
    return () => {
      stopped = true;
      offs.forEach((off) => off());
    };
  }, [backend, cycleId, reload, reloadModel]);

  const deleteBase = async () => {
    await backend.knowledgeDelete(cycleId);
    deleted.current = true;
    setOutcome(null);
    setGeneration((g) => g + 1);
    await reload();
  };

  const scanning = data?.overview.scan != null;

  return (
    <section className="knowledge" aria-labelledby="knowledge-heading">
      <div className="page-head">
        <h2 id="knowledge-heading">
          <span className="glitch" data-text="Knowledge">
            Knowledge
          </span>
        </h2>
        <span className="chip">{cycleId}</span>
      </div>

      {loadError ? (
        <div className="panel">
          <div className="panel-body">
            <p className="error" role="alert">
              {loadError.text}
            </p>
            <div className="actions">
              <button type="button" className="btn btn-small" onClick={() => void reload()}>
                Try again
              </button>
            </div>
            {loadError.deletable && <DeleteSection onDelete={deleteBase} />}
          </div>
        </div>
      ) : !data ? (
        <p className="section-hint" role="status">
          Loading the knowledge base…
        </p>
      ) : (
        <>
          <SourcesSection
            cycleId={cycleId}
            sources={data.overview.sources}
            scanning={scanning}
            onChanged={reload}
          />
          <ScanSection
            key={`scan-${generation}`}
            cycleId={cycleId}
            overview={data.overview}
            skipped={data.skipped}
            outcome={outcome}
            modelReady={model?.status === "ready"}
            onChanged={reload}
          />
          <ModelSection model={model} progress={download} onChanged={reloadModel} />
          <BriefSection
            key={`brief-${generation}`}
            cycleId={cycleId}
            brief={data.brief}
            onSaved={(brief) => setData((d) => d && { ...d, brief })}
          />
          {(data.overview.sources.length > 0 ||
            data.overview.index ||
            data.brief.generated ||
            data.brief.corrections) && <DeleteSection onDelete={deleteBase} />}
        </>
      )}
    </section>
  );
}
