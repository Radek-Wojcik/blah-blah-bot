import { type KeyboardEvent, type ReactNode, useEffect, useId, useRef } from "react";
import { createPortal } from "react-dom";

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** The elements a user can reach with Tab inside `root`, in document order. */
export function focusableWithin(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    (el) => !el.hasAttribute("hidden") && el.getAttribute("aria-hidden") !== "true",
  );
}

// One Escape press closes one dialog, even if the first one is removed before the next listener runs.
const handledEscapes = new WeakSet<Event>();

/** The backdrop drawn above all others: the lightbox has a higher z-index, the rest stack in DOM order. */
function topmostBackdrop(): Element | undefined {
  const all = Array.from(document.querySelectorAll(".modal-backdrop"));
  return all.find((el) => el.classList.contains("lightbox-backdrop")) ?? all[all.length - 1];
}

/**
 * A modal dialog: Escape closes it, Tab stays inside it, the heading names it for screen
 * readers. Focus moves into the dialog on open and returns to the control that opened it.
 * It is rendered into the document body, so no ancestor can clip it or trap it below the page.
 */
export function Modal(props: {
  title: string;
  onClose: () => void;
  children: ReactNode;
  /** Optional footer pinned at the bottom of the dialog while body content scrolls. */
  footer?: ReactNode;
  /** A wider dialog for forms. */
  wide?: boolean;
  /** A full-screen dialog over the page. */
  fullscreen?: boolean;
}) {
  const { title, onClose, children, footer, wide, fullscreen } = props;
  const titleId = useId();
  const dialogRef = useRef<HTMLDivElement>(null);
  const backdropRef = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);
  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const dialog = dialogRef.current;
    // Start with the first control, not the scrollable body.
    const first = dialog
      ? focusableWithin(dialog).find(
          (el) => !el.classList.contains("modal-content") && !el.classList.contains("modal-close"),
        )
      : undefined;
    (first ?? dialog)?.focus();
    return () => {
      if (opener && opener.isConnected) opener.focus();
    };
  }, []);

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape" || handledEscapes.has(e)) return;
      if (topmostBackdrop() !== backdropRef.current) return;
      handledEscapes.add(e);
      onCloseRef.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "Tab" || !dialogRef.current) return;
    const items = focusableWithin(dialogRef.current);
    if (items.length === 0) {
      e.preventDefault();
      dialogRef.current.focus();
      return;
    }
    const first = items[0];
    const last = items[items.length - 1];
    const active = document.activeElement;
    if (e.shiftKey && (active === first || active === dialogRef.current)) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && active === last) {
      e.preventDefault();
      first.focus();
    }
  };

  return createPortal(
    <div ref={backdropRef} className="modal-backdrop">
      <div
        ref={dialogRef}
        className={
          fullscreen
            ? "panel modal modal-fullscreen"
            : wide
              ? "panel modal modal-wide"
              : "panel modal"
        }
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        onKeyDown={onKeyDown}
      >
        <div className="panel-body modal-panel-body">
          <div className="modal-header">
            <h3 id={titleId} className="modal-title">
              {title}
            </h3>
            <button
              type="button"
              className="icon-btn modal-close"
              aria-label="Close window"
              title="Close window"
              onClick={onClose}
            >
              ×
            </button>
          </div>
          <div className="modal-content" tabIndex={0} aria-label={`${title} content`}>
            {children}
          </div>
          {footer && <div className="modal-footer">{footer}</div>}
        </div>
      </div>
    </div>,
    document.body,
  );
}
