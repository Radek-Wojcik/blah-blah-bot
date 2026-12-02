import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { computePopoverPosition, type PopoverPlacement } from "./HelpPopover";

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
  projectNames?: ReadonlyMap<string, string>,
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
          const projectLabels = opt.projects.map((p) => projectNames?.get(p) ?? p);
          const haystack = `${opt.name} ${projectLabels.join(" ")}`.toLowerCase();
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

function samePlacement(a: PopoverPlacement | null, b: PopoverPlacement): boolean {
  return (
    a !== null &&
    Math.abs(a.left - b.left) < 0.5 &&
    Math.abs(a.top - b.top) < 0.5 &&
    Math.abs(a.maxWidth - b.maxWidth) < 0.5 &&
    Math.abs(a.maxHeight - b.maxHeight) < 0.5 &&
    a.flippedX === b.flippedX &&
    a.flippedY === b.flippedY
  );
}

export function SpeakerPicker(props: {
  voiceLabel: string;
  currentProjectId: string | null;
  currentProjectName?: string | null;
  projectNames?: ReadonlyMap<string, string>;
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
    currentProjectName,
    projectNames,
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
  const [activeIndex, setActiveIndex] = useState(0);
  const [placement, setPlacement] = useState<PopoverPlacement | null>(null);
  const [portalTarget, setPortalTarget] = useState<Element | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const focusedOnOpenRef = useRef(false);
  const baseId = useId();
  const popoverId = `${baseId}-popover`;
  const listboxId = `${baseId}-listbox`;

  const closePicker = useCallback((returnFocus = false) => {
    setOpen(false);
    setQuery("");
    setVisibleCount(SPEAKER_PICKER_PAGE_SIZE);
    setActiveIndex(0);
    setPortalTarget(null);
    if (returnFocus) {
      triggerRef.current?.focus();
    }
  }, []);

  const reposition = useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger) return;
    const triggerRect = trigger.getBoundingClientRect();
    const hasLayout = triggerRect.width > 0 || triggerRect.height > 0;
    if (
      hasLayout &&
      (triggerRect.bottom <= 0 ||
        triggerRect.top >= window.innerHeight ||
        triggerRect.right <= 0 ||
        triggerRect.left >= window.innerWidth)
    ) {
      closePicker(false);
      return;
    }
    const popRect = popoverRef.current?.getBoundingClientRect();
    const next = computePopoverPosition(
      triggerRect,
      { width: popRect?.width ?? 0, height: popRect?.height ?? 0 },
      { width: window.innerWidth, height: window.innerHeight },
      8,
      4,
    );
    setPlacement((prev) => (samePlacement(prev, next) ? prev : next));
  }, [closePicker]);

  useLayoutEffect(() => {
    if (!open) {
      focusedOnOpenRef.current = false;
      return;
    }
    reposition();
    const onScroll = (e: Event) => {
      if (e.target instanceof Node && popoverRef.current?.contains(e.target)) return;
      reposition();
    };
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", onScroll, true);
    let observer: ResizeObserver | undefined;
    if (typeof ResizeObserver !== "undefined" && popoverRef.current) {
      observer = new ResizeObserver(reposition);
      observer.observe(popoverRef.current);
    }
    return () => {
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", onScroll, true);
      observer?.disconnect();
    };
  }, [open, reposition]);

  useLayoutEffect(() => {
    if (!open || !placement || focusedOnOpenRef.current) return;
    focusedOnOpenRef.current = true;
    searchInputRef.current?.focus({ preventScroll: true });
  }, [open, placement]);

  useEffect(() => {
    if (!open) return;
    const onDocClick = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (target && !rootRef.current?.contains(target) && !popoverRef.current?.contains(target)) {
        closePicker(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closePicker(true);
      }
    };
    document.addEventListener("mousedown", onDocClick);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("mousedown", onDocClick);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open, closePicker]);

  const filtered = useMemo(
    () => filterSpeakerOptions(options, query, projectNames),
    [options, query, projectNames],
  );
  const visible = filtered.slice(0, visibleCount);
  const remaining = Math.max(0, filtered.length - visible.length);

  const effectiveActiveIndex =
    visible.length === 0 ? -1 : Math.max(0, Math.min(activeIndex, visible.length - 1));
  const activeOptionId =
    effectiveActiveIndex >= 0 ? `${baseId}-opt-${effectiveActiveIndex}` : undefined;

  const optionIndexById = useMemo(() => {
    const map = new Map<string, number>();
    visible.forEach((opt, idx) => map.set(opt.id, idx));
    return map;
  }, [visible]);

  const moveActive = useCallback(
    (nextIndex: number) => {
      if (visible.length === 0) return;
      const clamped = Math.max(0, Math.min(nextIndex, visible.length - 1));
      setActiveIndex(clamped);
      const el = document.getElementById(`${baseId}-opt-${clamped}`);
      el?.scrollIntoView?.({ block: "nearest" });
    },
    [baseId, visible.length],
  );

  const handleNavigationKeyDown = useCallback(
    (e: ReactKeyboardEvent) => {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        if (visible.length > 0) {
          moveActive((effectiveActiveIndex + 1) % visible.length);
        }
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        if (visible.length > 0) {
          moveActive((effectiveActiveIndex - 1 + visible.length) % visible.length);
        }
      } else if (e.key === "Home") {
        if (visible.length > 0) {
          e.preventDefault();
          moveActive(0);
        }
      } else if (e.key === "End") {
        if (visible.length > 0) {
          e.preventDefault();
          moveActive(visible.length - 1);
        }
      } else if (e.key === "Enter") {
        e.preventDefault();
        if (effectiveActiveIndex >= 0 && visible[effectiveActiveIndex]) {
          onSelect(visible[effectiveActiveIndex].id);
          closePicker(true);
        }
      }
    },
    [closePicker, effectiveActiveIndex, moveActive, onSelect, visible],
  );

  const currentGroup = visible.filter((o) => o.inCurrentProject);
  const otherGroup = visible.filter((o) => !o.inCurrentProject && o.projects.length > 0);
  const globalGroup = visible.filter((o) => !o.inCurrentProject && o.projects.length === 0);

  const buttonText = skipped ? "Not a person / skip" : selectedLabel || "Choose a name…";

  const renderRow = (opt: SpeakerOption) => {
    const idx = optionIndexById.get(opt.id) ?? -1;
    const optionId = idx >= 0 ? `${baseId}-opt-${idx}` : undefined;
    const selected = opt.id === selectedId && !skipped;
    const highlighted = idx >= 0 && idx === effectiveActiveIndex;
    const classNames = [
      "speaker-picker-item",
      selected ? "is-active" : "",
      highlighted ? "is-highlighted" : "",
    ]
      .filter(Boolean)
      .join(" ");
    return (
      <li key={opt.id} role="none">
        <button
          id={optionId}
          type="button"
          role="option"
          aria-selected={selected}
          className={classNames}
          onMouseEnter={() => {
            if (idx >= 0) setActiveIndex(idx);
          }}
          onKeyDown={handleNavigationKeyDown}
          onClick={() => {
            onSelect(opt.id);
            closePicker(true);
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
                  title={`Project ID: ${proj}`}
                >
                  {projectNames?.get(proj) ?? "Project"}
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

  const popover = open ? (
    <div
      id={popoverId}
      ref={popoverRef}
      role="dialog"
      aria-label={`Choose speaker for ${voiceLabel}`}
      className="speaker-picker-popover"
      data-flipped-x={placement?.flippedX ? "true" : undefined}
      data-flipped-y={placement?.flippedY ? "true" : undefined}
      style={
        placement
          ? {
              left: `${placement.left}px`,
              top: `${placement.top}px`,
              maxWidth: `${placement.maxWidth}px`,
              maxHeight: `${placement.maxHeight}px`,
            }
          : {
              left: "8px",
              top: "8px",
              maxWidth: "calc(100vw - 16px)",
              maxHeight: "calc(100vh - 16px)",
            }
      }
    >
      <input
        ref={searchInputRef}
        type="search"
        className="voice-input speaker-picker-search"
        aria-label={`Search speakers for ${voiceLabel}`}
        aria-controls={listboxId}
        aria-activedescendant={activeOptionId}
        placeholder="Search by first or last name…"
        value={query}
        onChange={(e) => {
          setQuery(e.target.value);
          setVisibleCount(SPEAKER_PICKER_PAGE_SIZE);
          setActiveIndex(0);
        }}
        onKeyDown={handleNavigationKeyDown}
      />

      <div
        id={listboxId}
        className="speaker-picker-list"
        role="listbox"
        aria-label={`Speaker options for ${voiceLabel}`}
        aria-activedescendant={activeOptionId}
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
                  {currentProjectName
                    ? `Project: ${currentProjectName}`
                    : currentProjectId
                      ? `Project: ${projectNames?.get(currentProjectId) ?? "current"}`
                      : "Current project"}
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
            closePicker(false);
            onCreateNew();
          }}
        >
          New participant…
        </button>
        <button
          type="button"
          className="btn btn-small btn-ghost"
          onClick={() => {
            closePicker(true);
            onSkip();
          }}
        >
          Not a person / skip
        </button>
      </div>
    </div>
  ) : null;

  return (
    <div className="speaker-picker" ref={rootRef}>
      <button
        ref={triggerRef}
        type="button"
        className="voice-select speaker-picker-trigger"
        aria-label={`Name for ${voiceLabel}`}
        aria-expanded={open}
        aria-controls={open ? popoverId : undefined}
        aria-haspopup="dialog"
        onClick={(e) => {
          if (open) {
            closePicker(true);
          } else {
            const initialVisible = filterSpeakerOptions(options, "").slice(
              0,
              SPEAKER_PICKER_PAGE_SIZE,
            );
            const selectedIdx =
              selectedId && !skipped
                ? initialVisible.findIndex((opt) => opt.id === selectedId)
                : -1;
            setActiveIndex(selectedIdx >= 0 ? selectedIdx : 0);
            setPlacement(null);
            setPortalTarget(e.currentTarget.closest(".modal-backdrop") ?? document.body);
            setVisibleCount(SPEAKER_PICKER_PAGE_SIZE);
            setOpen(true);
          }
        }}
      >
        <span>{buttonText}</span>
        <span aria-hidden="true">▾</span>
      </button>

      {popover && portalTarget && createPortal(popover, portalTarget)}
    </div>
  );
}
