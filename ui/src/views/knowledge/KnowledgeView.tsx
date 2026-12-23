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
  const [loadError, setLoadError] = useState<{ text: string; newer: boolean } | null>(null);
  const [outcome, setOutcome] = useState<KnowledgeProgress | null>(null);
  const [model, setModel] = useState<KnowledgeModelStatus | null>(null);
  const [download, setDownload] = useState<KnowledgeModelProgress | null>(null);
  /** Changes when the knowledge base is deleted, so that unsaved text and previews are dropped. */
  const [generation, setGeneration] = useState(0);
  const latest = useRef(0);

  const reload = useCallback(async () => {
    const mine = ++latest.current;
    try {
      const [overview, skipped, brief] = await Promise.all([
        backend.knowledgeOverview(cycleId),
        backend.knowledgeSkippedFiles(cycleId),
        backend.knowledgeBrief(cycleId),
      ]);
      if (mine !== latest.current) return;
      setData({ overview, skipped, brief });
      setLoadError(null);
    } catch (e) {
      if (mine !== latest.current) return;
      const newer = isIpcError(e) && e.code === "newer_database";
      setData(null);
      setLoadError({ text: newer ? ERROR_MESSAGES.newer_database : errorMessage(e), newer });
    }
  }, [backend, cycleId]);

  const reloadModel = useCallback(async () => {
    try {
      setModel(await backend.knowledgeModelStatus());
    } catch {
      setModel(null);
    }
  }, [backend]);

  useEffect(() => {
    let stopped = false;
    const offs: (() => void)[] = [];
    const keep = (off: () => void) => (stopped ? off() : offs.push(off));
    // Listen before loading, so that the end of a scan cannot slip in between.
    void (async () => {
      keep(
        await backend.onKnowledgeProgress((progress) => {
          if (stopped || progress.cycleId !== cycleId) return;
          if (progress.state === "running") {
            setOutcome(null);
            setData((d) => d && { ...d, overview: { ...d.overview, scan: progress.scan } });
          } else {
            setOutcome(progress);
            void reload();
          }
        }),
      );
      keep(
        await backend.onKnowledgeModelProgress((progress) => {
          if (stopped) return;
          setDownload(progress);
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
            {loadError.newer && <DeleteSection onDelete={deleteBase} />}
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
          {(data.overview.sources.length > 0 || data.overview.index) && (
            <DeleteSection onDelete={deleteBase} />
          )}
        </>
      )}
    </section>
  );
}
