import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";

export const SPEAKER_PICKER_PAGE_SIZE = 10;

export interface SpeakerOption {
  id: string;
  name: string;
  projects: string[];
  inCurrentProject: boolean;
}

const PROJECT_BADGE_PALETTE: ReadonlyArray<{ bg: string; fg: string; border: string }> = [
  { bg: "rgba(56, 189, 248, 0.16)", fg: "#38bdf8", border: "rgba(56, 189, 248, 0.4)" },
  { bg: "rgba(167, 139, 250, 0.16)", fg: "#a78bfa", border: "rgba(167, 139, 250, 0.4)" },
  { bg: "rgba(52, 211, 153, 0.16)", fg: "#34d399", border: "rgba(52, 211, 153, 0.4)" },
  { bg: "rgba(251, 191, 36, 0.16)", fg: "#fbbf24", border: "rgba(251, 191, 36, 0.4)" },
  { bg: "rgba(244, 114, 182, 0.16)", fg: "#f472b6", border: "rgba(244, 114, 182, 0.4)" },
  { bg: "rgba(251, 146, 60, 0.16)", fg: "#fb923c", border: "rgba(251, 146, 60, 0.4)" },
];

/** Deterministic colour style for a project badge. */
export function projectBadgeStyle(projectId: string): {
  background: string;
  color: string;
  borderColor: string;
} {
  let hash = 0;
  for (let i = 0; i < projectId.length; i += 1) {
    hash = (hash * 31 + projectId.charCodeAt(i)) | 0;
  }
  const entry = PROJECT_BADGE_PALETTE[Math.abs(hash) % PROJECT_BADGE_PALETTE.length];
  return {
    background: entry.bg,
    color: entry.fg,
    borderColor: entry.border,
  };
}

/**
 * Filter and sort speaker options by first/last name tokens (case-insensitive).
 * Current-project participants come first, then cross-project, then global.
 */
export function filterSpeakerOptions(
  options: readonly SpeakerOption[],
  query: string,
): SpeakerOption[] {
  const tokens = query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter((t) => t.length > 0);

  const matched =
    tokens.length === 0
      ? [...options]
      : options.filter((opt) => {
          const haystack = `${opt.name} ${opt.projects.join(" ")}`.toLowerCase();
          return tokens.every((tok) => haystack.includes(tok));
        });

  return matched.sort((a, b) => {
    if (a.inCurrentProject !== b.inCurrentProject) return a.inCurrentProject ? -1 : 1;
    const aHasProj = a.projects.length > 0;
    const bHasProj = b.projects.length > 0;
    if (aHasProj !== bHasProj) return aHasProj ? -1 : 1;
    return a.name.localeCompare(b.name);
  });
}

export function SpeakerPicker(props: {
  voiceLabel: string;
  currentProjectId: string | null;
  options: readonly SpeakerOption[];
  selectedId: string | null;
  selectedLabel: string | null;
  skipped: boolean;
  onSelect: (participantId: string) => void;
  onCreateNew: () => void;
  onSkip: () => void;
}) {
  const {
    voiceLabel,
    currentProjectId,
    options,
    selectedId,
    selectedLabel,
    skipped,
    onSelect,
    onCreateNew,
    onSkip,
  } = props;
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [visibleCount, setVisibleCount] = useState(SPEAKER_PICKER_PAGE_SIZE);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const baseId = useId();

  const closePicker = useCallback(() => {
    setOpen(false);
    setQuery("");
    setVisibleCount(SPEAKER_PICKER_PAGE_SIZE);
  }, []);

  useEffect(() => {
    if (!open) return;
    const onDocClick = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) {
        closePicker();
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") closePicker();
    };
    document.addEventListener("mousedown", onDocClick);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onDocClick);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open, closePicker]);

  const filtered = useMemo(() => filterSpeakerOptions(options, query), [options, query]);
  const visible = filtered.slice(0, visibleCount);
  const remaining = Math.max(0, filtered.length - visible.length);

  const currentGroup = visible.filter((o) => o.inCurrentProject);
  const otherGroup = visible.filter((o) => !o.inCurrentProject && o.projects.length > 0);
  const globalGroup = visible.filter((o) => !o.inCurrentProject && o.projects.length === 0);

  const buttonText = skipped
    ? "Not a person / skip"
    : selectedLabel || "Choose a name…";

  const renderRow = (opt: SpeakerOption) => {
    const active = opt.id === selectedId && !skipped;
    return (
      <li key={opt.id} role="none">
        <button
          type="button"
          role="option"
          aria-selected={active}
          className={active ? "speaker-picker-item is-active" : "speaker-picker-item"}
          onClick={() => {
            onSelect(opt.id);
            closePicker();
          }}
        >
          <span className="speaker-picker-name">{opt.name}</span>
          <span className="speaker-picker-badges">
            {opt.projects.length > 0 ? (
              opt.projects.map((proj) => (
                <span
                  key={proj}
                  className="badge speaker-project-badge"
                  style={projectBadgeStyle(proj)}
                >
                  {proj}
                </span>
              ))
            ) : (
              <span className="badge">Global</span>
            )}
          </span>
        </button>
      </li>
    );
  };

  return (
    <div className="speaker-picker" ref={rootRef}>
      <button
        type="button"
        className="voice-select speaker-picker-trigger"
        aria-label={`Name for ${voiceLabel}`}
        aria-expanded={open}
        aria-haspopup="listbox"
        onClick={() => {
          if (open) {
            closePicker();
          } else {
            setOpen(true);
            setVisibleCount(SPEAKER_PICKER_PAGE_SIZE);
          }
        }}
      >
        <span>{buttonText}</span>
        <span aria-hidden="true">▾</span>
      </button>

      {open && (
        <div className="speaker-picker-popover">
          <input
            type="search"
            className="voice-input speaker-picker-search"
            aria-label={`Search speakers for ${voiceLabel}`}
            placeholder="Search by first or last name…"
            autoFocus
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setVisibleCount(SPEAKER_PICKER_PAGE_SIZE);
            }}
          />

          <div
            className="speaker-picker-list"
            role="listbox"
            aria-label={`Speaker options for ${voiceLabel}`}
          >
            {visible.length === 0 ? (
              <p className="speaker-picker-empty" role="presentation">
                No matching speakers.
              </p>
            ) : (
              <>
                {currentGroup.length > 0 && (
                  <div
                    className="speaker-picker-group"
                    role="group"
                    aria-labelledby={`${baseId}-current`}
                  >
                    <div id={`${baseId}-current`} className="speaker-picker-group-label">
                      {currentProjectId ? `Project: ${currentProjectId}` : "Current project"}
                    </div>
                    <ul role="none">{currentGroup.map(renderRow)}</ul>
                  </div>
                )}
                {otherGroup.length > 0 && (
                  <div
                    className="speaker-picker-group"
                    role="group"
                    aria-labelledby={`${baseId}-other`}
                  >
                    <div id={`${baseId}-other`} className="speaker-picker-group-label">
                      Other projects
                    </div>
                    <ul role="none">{otherGroup.map(renderRow)}</ul>
                  </div>
                )}
                {globalGroup.length > 0 && (
                  <div
                    className="speaker-picker-group"
                    role="group"
                    aria-labelledby={`${baseId}-global`}
                  >
                    <div id={`${baseId}-global`} className="speaker-picker-group-label">
                      Global
                    </div>
                    <ul role="none">{globalGroup.map(renderRow)}</ul>
                  </div>
                )}
              </>
            )}
          </div>

          {remaining > 0 && (
            <button
              type="button"
              className="btn btn-small btn-ghost speaker-picker-more"
              onClick={() => setVisibleCount((c) => c + SPEAKER_PICKER_PAGE_SIZE)}
            >
              Show more ({remaining} remaining)
            </button>
          )}

          <div className="speaker-picker-footer">
            <button
              type="button"
              className="btn btn-small btn-ghost"
              onClick={() => {
                closePicker();
                onCreateNew();
              }}
            >
              New participant…
            </button>
            <button
              type="button"
              className="btn btn-small btn-ghost"
              onClick={() => {
                closePicker();
                onSkip();
              }}
            >
              Not a person / skip
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
