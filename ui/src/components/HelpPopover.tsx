import {
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";

export interface HelpPopoverProps {
  /** Heading inside the popover and default basis for the trigger button's aria-label. */
  title?: string;
  /** Accessible label for the `?` trigger button (defaults to `Help: <title>` or `Help`). */
  label?: string;
  /** Optional plain-text explanation when `children` is not provided. */
  text?: string;
  /** Optional recommended value or tip highlighted at the bottom of the popover. */
  recommended?: string;
  /** Rich explanation content inside the popover. */
  children?: ReactNode;
}

export interface PopoverRect {
  left: number;
  top: number;
  right: number;
  bottom: number;
  width: number;
  height: number;
}

export interface PopoverPlacement {
  left: number;
  top: number;
  maxWidth: number;
  maxHeight: number;
  flippedX: boolean;
  flippedY: boolean;
}

/**
 * Computes fixed viewport coordinates for a popover anchored to `trigger`, flipping left/up when
 * needed and clamping to the viewport with `margin` padding so it is never clipped off-screen.
 */
export function computePopoverPosition(
  trigger: PopoverRect,
  card: { width: number; height: number },
  viewport: { width: number; height: number },
  margin = 8,
  gap = 6,
): PopoverPlacement {
  const maxWidth = Math.max(160, Math.min(340, viewport.width - margin * 2));
  const width = Math.min(card.width > 0 ? card.width : maxWidth, maxWidth);

  let left = trigger.left;
  let flippedX = false;
  if (left + width > viewport.width - margin) {
    left = trigger.right - width;
    flippedX = true;
  }
  left = Math.max(margin, Math.min(left, viewport.width - margin - width));

  const roomBelow = Math.max(0, viewport.height - trigger.bottom - gap - margin);
  const roomAbove = Math.max(0, trigger.top - gap - margin);
  const desiredHeight = card.height > 0 ? card.height : 0;
  const flippedY =
    (desiredHeight > 0 && desiredHeight > roomBelow && roomAbove > roomBelow) ||
    (desiredHeight === 0 && roomBelow < 120 && roomAbove > roomBelow);

  const availableHeight = flippedY ? roomAbove : roomBelow;
  const viewportMaxHeight = Math.max(80, viewport.height - margin * 2);
  const maxHeight =
    availableHeight >= 80 ? Math.min(viewportMaxHeight, availableHeight) : viewportMaxHeight;
  const height = Math.min(desiredHeight, maxHeight);

  let top = flippedY ? trigger.top - gap - height : trigger.bottom + gap;
  top = Math.max(margin, Math.min(top, viewport.height - margin - height));

  return { left, top, maxWidth, maxHeight, flippedX, flippedY };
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

/**
 * Accessible `?` icon button that toggles a viewport-aware explanation popover rendered in a
 * portal (the enclosing modal backdrop if inside a modal, otherwise document.body) so
 * overflow:hidden / clip-path tiles never clip it, and closes on outside click or `Escape`.
 */
export function HelpPopover(props: HelpPopoverProps) {
  const { title, label, text, recommended, children } = props;
  const [open, setOpen] = useState(false);
  const [placement, setPlacement] = useState<PopoverPlacement | null>(null);
  const [portalTarget, setPortalTarget] = useState<Element | null>(null);
  const rootRef = useRef<HTMLSpanElement | null>(null);
  const btnRef = useRef<HTMLButtonElement | null>(null);
  const cardRef = useRef<HTMLDivElement | null>(null);
  const popId = useId();
  const ariaLabel = label ?? (title ? `Help: ${title}` : "Help");

  const reposition = useCallback(() => {
    const btn = btnRef.current;
    if (!btn) return;
    const triggerRect = btn.getBoundingClientRect();
    const hasLayout = triggerRect.width > 0 || triggerRect.height > 0;
    if (
      hasLayout &&
      (triggerRect.bottom <= 0 ||
        triggerRect.top >= window.innerHeight ||
        triggerRect.right <= 0 ||
        triggerRect.left >= window.innerWidth)
    ) {
      setOpen(false);
      return;
    }
    const cardRect = cardRef.current?.getBoundingClientRect();
    const next = computePopoverPosition(
      triggerRect,
      { width: cardRect?.width ?? 0, height: cardRect?.height ?? 0 },
      { width: window.innerWidth, height: window.innerHeight },
    );
    setPlacement((prev) => (samePlacement(prev, next) ? prev : next));
  }, []);

  useLayoutEffect(() => {
    if (!open) return;
    reposition();
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", reposition, true);
    let observer: ResizeObserver | undefined;
    if (typeof ResizeObserver !== "undefined" && cardRef.current) {
      observer = new ResizeObserver(reposition);
      observer.observe(cardRef.current);
    }
    return () => {
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", reposition, true);
      observer?.disconnect();
    };
  }, [open, reposition]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        e.stopImmediatePropagation();
        setOpen(false);
      }
    };
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (target && !rootRef.current?.contains(target) && !cardRef.current?.contains(target)) {
        setOpen(false);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    document.addEventListener("mousedown", onPointerDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      document.removeEventListener("mousedown", onPointerDown);
    };
  }, [open]);

  const card = open ? (
    <div
      id={popId}
      ref={cardRef}
      className="help-popover-card"
      role="region"
      aria-label={title ?? ariaLabel}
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
      {title && <strong className="help-popover-title">{title}</strong>}
      <div className="help-popover-body">
        {text && <p>{text}</p>}
        {children}
      </div>
      {recommended && (
        <p className="help-popover-rec">
          <strong>Recommended:</strong> {recommended}
        </p>
      )}
    </div>
  ) : null;

  return (
    <span className="help-popover" ref={rootRef}>
      <button
        ref={btnRef}
        type="button"
        className={open ? "help-popover-btn help-popover-btn-open" : "help-popover-btn"}
        aria-label={ariaLabel}
        aria-expanded={open}
        aria-controls={open ? popId : undefined}
        aria-describedby={open ? popId : undefined}
        onClick={(e) => {
          e.preventDefault();
          e.stopPropagation();
          if (!open) {
            setPlacement(null);
            setPortalTarget(e.currentTarget.closest(".modal-backdrop") ?? document.body);
          }
          setOpen((prev) => !prev);
        }}
      >
        ?
      </button>
      {card && portalTarget && createPortal(card, portalTarget)}
    </span>
  );
}
