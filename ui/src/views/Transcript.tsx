import { type CSSProperties, memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useBackend } from "../backend-context";
import { formatDuration } from "../format";
import { errorMessage } from "../hooks";
import { isIpcError } from "../ipc/tauri";
import type { ScreenshotDescription, TranscriptData, TranscriptSegment } from "../ipc/types";
import {
  isoDateUtc,
  lookupProjectName,
  transcriptFileName,
  useSaveTranscript,
} from "../note-export";
import { buildTimeline, segmentAt, speakerColors, type TimelineItem } from "../processing";

export const SEGMENT_CHUNK_SIZE = 200;

/** Toggle a speaker ID in the active speaker filter set without mutating the input. */
export function toggleSpeakerSelection(
  selected: ReadonlySet<string>,
  speakerId: string,
): Set<string> {
  const next = new Set(selected);
  if (next.has(speakerId)) next.delete(speakerId);
  else next.add(speakerId);
  return next;
}

export interface FilteredTimeline {
  items: TimelineItem[];
  visibleSegments: number;
  totalSegments: number;
}

/**
 * Filter a transcript timeline by selected speakers and the hide-excluded toggle.
 * When no speakers are selected, the full timeline (including screenshots and continuations)
 * is kept and only excluded segments are omitted if `hideExcluded` is true.
 * When one or more speakers are selected, only matching utterances are returned.
 */
export function filterTranscriptTimeline(
  timeline: readonly TimelineItem[],
  options: {
    selectedSpeakers: ReadonlySet<string>;
    hideExcluded: boolean;
  },
): FilteredTimeline {
  const { selectedSpeakers, hideExcluded } = options;
  const filteringBySpeaker = selectedSpeakers.size > 0;
  let totalSegments = 0;
  let visibleSegments = 0;
  const items: TimelineItem[] = [];

  for (const item of timeline) {
    if (item.kind !== "segment") {
      if (!filteringBySpeaker) items.push(item);
      continue;
    }
    totalSegments += 1;
    const seg = item.segment;
    if (hideExcluded && seg.excluded) continue;
    if (filteringBySpeaker && !selectedSpeakers.has(seg.speaker)) continue;
    visibleSegments += 1;
    items.push(item);
  }

  return { items, visibleSegments, totalSegments };
}

/** Transcript of one meeting: speakers, segments with screenshots in between, and the editor. */
export function TranscriptView(props: {
  meetingId: string;
  onOpenSpeakers: () => void;
  /** A time in the meeting: the segment there is scrolled into view and highlighted. */
  highlightMs?: number | null;
}) {
  const { meetingId, onOpenSpeakers, highlightMs } = props;
  const backend = useBackend();
  const [data, setData] = useState<TranscriptData | null>(null);
  const [meta, setMeta] = useState<{ meetingId: string; title: string }>({
    meetingId,
    title: "",
  });
  const title = meta.meetingId === meetingId ? meta.title : "";
  const [notReady, setNotReady] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hideExcluded, setHideExcluded] = useState(false);
  const [speakerFilter, setSpeakerFilter] = useState<{
    meetingId: string;
    selected: Set<string>;
  }>(() => ({ meetingId, selected: new Set() }));
  const selectedSpeakers = useMemo(
    () => (speakerFilter.meetingId === meetingId ? speakerFilter.selected : new Set<string>()),
    [speakerFilter, meetingId],
  );
  const toggleSpeaker = useCallback(
    (speakerId: string) => {
      setSpeakerFilter((prev) => ({
        meetingId,
        selected: toggleSpeakerSelection(
          prev.meetingId === meetingId ? prev.selected : new Set<string>(),
          speakerId,
        ),
      }));
    },
    [meetingId],
  );
  const clearSpeakerFilter = useCallback(() => {
    setSpeakerFilter({ meetingId, selected: new Set<string>() });
  }, [meetingId]);
  const transcriptExport = useSaveTranscript(meetingId);

  // Only the newest request may update the view (fast meeting switches, overlapping events).
  const loadSeq = useRef(0);
  const load = useCallback(() => {
    loadSeq.current += 1;
    const seq = loadSeq.current;
    backend
      .getTranscript(meetingId)
      .then((t) => {
        if (seq !== loadSeq.current) return;
        setNotReady(false);
        setData(t);
      })
      .catch((e) => {
        if (seq !== loadSeq.current) return;
        if (isIpcError(e) && e.code === "not_ready") setNotReady(true);
        else setError(errorMessage(e));
      });
  }, [backend, meetingId]);

  useEffect(() => {
    let cancelled = false;
    const refresh = () => {
      load();
      void backend
        .getMeeting(meetingId)
        .then((m) => {
          if (cancelled) return;
          setMeta({
            meetingId,
            title: m.summary.shortTitle?.trim() || m.summary.title,
          });
        })
        .catch(() => undefined);
    };
    refresh();
    let offDraft: (() => void) | undefined;
    void backend
      .onDraftChanged((id) => {
        if (id === meetingId) refresh();
      })
      .then((u) => {
        if (cancelled) u();
        else offDraft = u;
      });
    return () => {
      cancelled = true;
      offDraft?.();
    };
  }, [backend, meetingId, load]);

  const colors = useMemo(() => speakerColors(data?.speakers ?? []), [data]);
  const labels = useMemo(
    () => Object.fromEntries((data?.speakers ?? []).map((s) => [s.id, s.label])),
    [data],
  );
  const timeline = useMemo(
    () => (data ? buildTimeline(data.segments, data.screenshots, data.continuations ?? []) : []),
    [data],
  );
  const filtered = useMemo(
    () => filterTranscriptTimeline(timeline, { selectedSpeakers, hideExcluded }),
    [timeline, selectedSpeakers, hideExcluded],
  );
  const hasSpeakerFilter = selectedSpeakers.size > 0;

  /** Persist an edit, then reload so the view shows what the backend stored. */
  const save = useCallback(
    async (segmentId: number, text: string | null, excluded: boolean) => {
      setError(null);
      try {
        await backend.editSegment(meetingId, segmentId, { text, excluded });
        load();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [backend, meetingId, load],
  );

  const handleSaveSegment = useCallback(
    (segment: TranscriptSegment, text: string) => save(segment.id, text, segment.excluded),
    [save],
  );
  const handleToggleExcluded = useCallback(
    (segment: TranscriptSegment) =>
      // `text: null` would restore the recognized text, so a corrected text is sent along.
      save(segment.id, segment.originalText !== null ? segment.text : null, !segment.excluded),
    [save],
  );
  const handleRestoreSegment = useCallback(
    (segment: TranscriptSegment) => save(segment.id, null, segment.excluded),
    [save],
  );

  // The segment to show (a jump from the draft), scrolled to once the transcript is there.
  const target = useMemo(
    () =>
      data && highlightMs !== undefined && highlightMs !== null
        ? (segmentAt(data.segments, highlightMs)?.id ?? null)
        : null,
    [data, highlightMs],
  );
  const targetRef = useRef<HTMLLIElement | null>(null);
  const scrolledTo = useRef<number | null>(null);
  useEffect(() => {
    // Once per jump: reloading the transcript after an edit must not scroll again.
    if (target === null || scrolledTo.current === target) return;
    scrolledTo.current = target;
    targetRef.current?.scrollIntoView({ block: "center" });
  }, [target, data]);

  const excludedCount = useMemo(
    () => (data ? data.segments.reduce((n, s) => n + (s.excluded ? 1 : 0), 0) : 0),
    [data],
  );

  const filterKey = useMemo(
    () => `${meetingId}|${hideExcluded ? "1" : "0"}|${[...selectedSpeakers].sort().join(",")}`,
    [meetingId, hideExcluded, selectedSpeakers],
  );
  const [chunkState, setChunkState] = useState<{ key: string; limit: number }>(() => ({
    key: "",
    limit: SEGMENT_CHUNK_SIZE,
  }));
  const targetIndex = useMemo(() => {
    if (target === null) return -1;
    return filtered.items.findIndex(
      (item) => item.kind === "segment" && item.segment.id === target,
    );
  }, [filtered.items, target]);
  const baseLimit = chunkState.key === filterKey ? chunkState.limit : SEGMENT_CHUNK_SIZE;
  const visibleLimit = targetIndex >= 0 ? Math.max(baseLimit, targetIndex + 1) : baseLimit;
  const visibleItems = useMemo(
    () =>
      filtered.items.length > visibleLimit ? filtered.items.slice(0, visibleLimit) : filtered.items,
    [filtered.items, visibleLimit],
  );
  const remainingCount = filtered.items.length - visibleItems.length;
  // The name is read when the button is pressed: the meeting and its project may not have been
  // loaded yet, and a file called after another meeting's project would mislead.
  const downloadTranscript = async () => {
    let started: number | null = null;
    let cycleId: string | null = null;
    try {
      const m = await backend.getMeeting(meetingId);
      started = m.summary.startedUnixMs;
      cycleId = m.summary.cycleId ?? null;
    } catch {
      // The default name just has no project and no date.
    }
    const projectName = await lookupProjectName(backend, cycleId);
    await transcriptExport.save(
      transcriptFileName(projectName, started !== null ? isoDateUtc(started) : ""),
    );
  };

  return (
    <>
      <div className="page-head">
        <h2>
          <span className="glitch" data-text="Transcript">
            Transcript
          </span>
        </h2>
        <span className="head-actions">
          <button
            type="button"
            className="btn btn-small"
            disabled={!data || transcriptExport.saving}
            onClick={() => void downloadTranscript()}
          >
            {transcriptExport.saving ? "Saving…" : "Download transcript (.md)"}
          </button>
          <button className="btn btn-small" onClick={onOpenSpeakers}>
            Name speakers
          </button>
        </span>
      </div>
      {title && <p className="card-when">{title}</p>}
      {transcriptExport.savedPath && (
        <p className="valid-note" role="status">
          Saved transcript to {transcriptExport.savedPath}
        </p>
      )}
      {transcriptExport.error && (
        <p className="error" role="alert">
          {transcriptExport.error}
        </p>
      )}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {notReady && <p className="empty">This meeting has no transcript yet. Process it first.</p>}
      {data && (
        <>
          <div className="transcript-head">
            <span className="chip">Language: {data.language}</span>
            <ul className="legend" aria-label="Speakers">
              {data.speakers.map((s) => {
                const selected = selectedSpeakers.has(s.id);
                return (
                  <li key={s.id}>
                    <button
                      type="button"
                      className="speaker-chip"
                      aria-pressed={selected}
                      style={{ "--speaker-color": colors[s.id] } as CSSProperties}
                      title={selected ? `Remove ${s.label} from filter` : `Show only ${s.label}`}
                      onClick={() => toggleSpeaker(s.id)}
                    >
                      <span
                        className="swatch"
                        style={{ background: colors[s.id] }}
                        aria-hidden="true"
                      />
                      {s.label}
                    </button>
                  </li>
                );
              })}
            </ul>
            {hasSpeakerFilter && (
              <div className="speaker-filter-bar">
                <span className="speaker-filter-count" role="status">
                  Showing {filtered.visibleSegments} of {filtered.totalSegments}
                </span>
                <button
                  type="button"
                  className="link-btn speaker-filter-clear"
                  onClick={clearSpeakerFilter}
                >
                  Clear filter
                </button>
              </div>
            )}
            <label className="check">
              <input
                type="checkbox"
                checked={hideExcluded}
                onChange={(e) => setHideExcluded(e.target.checked)}
              />
              Hide excluded{excludedCount > 0 ? ` (${excludedCount})` : ""}
            </label>
          </div>
          {hasSpeakerFilter && filtered.visibleSegments === 0 && (
            <p className="empty">No utterances match the selected speaker filter.</p>
          )}
          <ol className="segments" aria-label="Transcript">
            {visibleItems.map((item, idx) => {
              if (item.kind === "continuation") {
                return (
                  <li
                    key={`cont-${item.offsetMs}-${idx}`}
                    className="shot-row continuation-divider"
                    role="separator"
                  >
                    <span>Recording continued at {formatDuration(item.offsetMs)}</span>
                  </li>
                );
              }
              if (item.kind === "screenshot") {
                return (
                  <li key={`shot-${item.screenshot.file}`} className="shot-row">
                    <ShotRow meetingId={meetingId} shot={item.screenshot} />
                  </li>
                );
              }
              const seg = item.segment;
              return (
                <li
                  key={`seg-${seg.id}`}
                  ref={seg.id === target ? targetRef : undefined}
                  aria-current={seg.id === target ? "true" : undefined}
                  className={
                    (seg.excluded ? "seg seg-excluded" : "seg") +
                    (seg.id === target ? " seg-highlight" : "")
                  }
                >
                  <SegmentRow
                    segment={seg}
                    speaker={labels[seg.speaker] ?? seg.speaker}
                    color={colors[seg.speaker] ?? "var(--muted)"}
                    speakerSelected={selectedSpeakers.has(seg.speaker)}
                    onToggleSpeaker={toggleSpeaker}
                    onSave={handleSaveSegment}
                    onToggle={handleToggleExcluded}
                    onRestore={handleRestoreSegment}
                    onError={setError}
                  />
                </li>
              );
            })}
          </ol>
          {remainingCount > 0 && (
            <div className="actions" style={{ marginTop: "var(--gap)", justifyContent: "center" }}>
              <button
                type="button"
                className="btn btn-small"
                onClick={() =>
                  setChunkState({
                    key: filterKey,
                    limit: visibleLimit + SEGMENT_CHUNK_SIZE,
                  })
                }
              >
                Show more ({remainingCount} remaining)
              </button>
              <button
                type="button"
                className="btn btn-small btn-ghost"
                onClick={() =>
                  setChunkState({
                    key: filterKey,
                    limit: filtered.items.length,
                  })
                }
              >
                Show all
              </button>
            </div>
          )}
        </>
      )}
    </>
  );
}

const SegmentRow = memo(function SegmentRow(props: {
  segment: TranscriptSegment;
  speaker: string;
  color: string;
  speakerSelected: boolean;
  onToggleSpeaker: (speakerId: string) => void;
  onSave: (segment: TranscriptSegment, text: string) => Promise<void>;
  onToggle: (segment: TranscriptSegment) => Promise<void>;
  onRestore: (segment: TranscriptSegment) => Promise<void>;
  onError: (message: string | null) => void;
}) {
  const {
    segment,
    speaker,
    color,
    speakerSelected,
    onToggleSpeaker,
    onSave,
    onToggle,
    onRestore,
    onError,
  } = props;
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(segment.text);
  // Set when Escape or a save already ended the edit, so the blur that follows does nothing.
  const finished = useRef(false);
  const time = formatDuration(segment.startMs);

  const begin = () => {
    finished.current = false;
    setDraft(segment.text);
    setEditing(true);
  };
  const cancel = () => {
    finished.current = true;
    setEditing(false);
  };
  const commit = () => {
    if (finished.current) return;
    finished.current = true;
    const text = draft.trim();
    setEditing(false);
    if (text === segment.text) return;
    if (text === "") {
      onError("The text of a segment cannot be empty. Exclude the segment instead.");
      return;
    }
    void onSave(segment, text);
  };

  return (
    <>
      <span className="seg-time">{time}</span>
      <button
        type="button"
        className="seg-speaker seg-speaker-btn"
        style={{ color }}
        aria-pressed={speakerSelected}
        title={speakerSelected ? `Remove ${speaker} from filter` : `Show only ${speaker}`}
        onClick={() => onToggleSpeaker(segment.speaker)}
      >
        {speaker}
      </button>
      <div className="seg-body">
        {editing ? (
          <textarea
            className="seg-edit"
            aria-label={`Correct the text at ${time}`}
            value={draft}
            rows={2}
            autoFocus
            onChange={(e) => setDraft(e.target.value)}
            onBlur={commit}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                commit();
              } else if (e.key === "Escape") {
                e.preventDefault();
                cancel();
              }
            }}
          />
        ) : (
          <button className="seg-text" title="Click to correct the text" onClick={begin}>
            {segment.text}
          </button>
        )}
        <span className="seg-tags">
          {segment.originalText !== null && (
            <>
              <span className="badge badge-edited" title={`Recognized as: ${segment.originalText}`}>
                edited
              </span>
              <button
                className="link-btn"
                aria-label={`Restore the original text at ${time}`}
                onClick={() => void onRestore(segment)}
              >
                Restore original
              </button>
            </>
          )}
          {segment.excluded && <span className="badge badge-excluded">excluded from reports</span>}
        </span>
      </div>
      <button
        className="btn btn-small btn-ghost seg-toggle"
        aria-label={`${segment.excluded ? "Include" : "Exclude"} the segment at ${time}`}
        onClick={() => void onToggle(segment)}
      >
        {segment.excluded ? "Include" : "Exclude"}
      </button>
    </>
  );
});

/** A screenshot at its time position with its (read-only) description and click-to-enlarge lightbox. */
const ShotRow = memo(function ShotRow(props: { meetingId: string; shot: ScreenshotDescription }) {
  const { meetingId, shot } = props;
  const backend = useBackend();
  const [src, setSrc] = useState<string | null>(null);
  const [visible, setVisible] = useState(() => typeof IntersectionObserver === "undefined");
  const figRef = useRef<HTMLElement | null>(null);
  const shotKey = `${meetingId}:${shot.file}`;
  const [lightboxKey, setLightboxKey] = useState<string | null>(null);
  const lightboxOpen = lightboxKey === shotKey;
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const closeBtnRef = useRef<HTMLButtonElement | null>(null);
  const time = formatDuration(shot.offsetMs);
  const alt = `Screenshot taken at ${time}`;

  useEffect(() => {
    if (visible || typeof IntersectionObserver === "undefined") return;
    const node = figRef.current;
    if (!node) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setVisible(true);
          observer.disconnect();
        }
      },
      { rootMargin: "200px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [visible]);

  useEffect(() => {
    if (!visible) return;
    let cancelled = false;
    let url: string | null = null;
    void backend
      .meetingImage(meetingId, shot.file)
      .then((u) => {
        if (cancelled) {
          if (u.startsWith("blob:")) URL.revokeObjectURL(u);
          return;
        }
        url = u;
        setSrc(u);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      if (url?.startsWith("blob:")) URL.revokeObjectURL(url);
    };
  }, [backend, meetingId, shot.file, visible]);

  const closeLightbox = useCallback(() => {
    setLightboxKey(null);
    triggerRef.current?.focus();
  }, []);

  useEffect(() => {
    if (!lightboxOpen || !src) return;
    closeBtnRef.current?.focus();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closeLightbox();
      } else if (e.key === "Tab") {
        e.preventDefault();
        closeBtnRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [lightboxOpen, src, closeLightbox]);

  return (
    <>
      <span className="seg-time">{time}</span>
      <span className="seg-speaker shot-label">Screenshot</span>
      <figure ref={figRef} className="shot-fig">
        {src ? (
          <button
            ref={triggerRef}
            type="button"
            className="shot-thumb-btn"
            aria-label={`Enlarge ${alt.toLowerCase()}`}
            onClick={() => setLightboxKey(shotKey)}
          >
            <img className="shot-thumb" src={src} alt={alt} loading="lazy" />
          </button>
        ) : (
          <span className="shot-thumb shot-missing" aria-hidden="true" />
        )}
        <figcaption className="shot-desc">{shot.description}</figcaption>
      </figure>
      {lightboxOpen &&
        src &&
        createPortal(
          <div
            className="modal-backdrop lightbox-backdrop"
            role="dialog"
            aria-modal="true"
            aria-label={alt}
            onClick={closeLightbox}
          >
            <div className="lightbox-content" onClick={(e) => e.stopPropagation()}>
              <div className="lightbox-head">
                <span className="lightbox-title">{alt}</span>
                <button
                  ref={closeBtnRef}
                  type="button"
                  className="btn btn-small btn-ghost"
                  onClick={closeLightbox}
                >
                  Close
                </button>
              </div>
              <img
                className="lightbox-img"
                src={src}
                alt={alt}
                onClick={closeLightbox}
                title="Click or press Esc to close"
              />
              {shot.description && <p className="lightbox-caption">{shot.description}</p>}
            </div>
          </div>,
          document.body,
        )}
    </>
  );
});
