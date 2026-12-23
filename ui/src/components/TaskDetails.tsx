import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { focusableWithin } from "../views/Modal";
import { computePopoverPosition, type PopoverPlacement } from "./HelpPopover";

/** The longest description the draft accepts. */
export const MAX_DETAILS_CHARS = 2000;

const UNSAVED_TEXT = "The text is not saved. Press Save, or Cancel to discard it.";
const NOT_SAVED = "The description was not saved. Your text is still here.";

/**
 * The description of a task, hidden behind a button: `Details` when there is one, else a quiet
 * `Add details`. While text is being typed nothing but Save or Cancel throws it away.
 */
export function TaskDetails(props: {
  /** The text of the task, which names the buttons and the dialog. */
  task: string;
  details: string | null;
  /** False while the draft is being sent: the description can be read, not changed. */
  editable: boolean;
  /** `null` removes the description. Answers false when it was not saved. */
  onSave: (details: string | null) => Promise<boolean>;
}) {
  const { task, details, editable, onSave } = props;
  const [open, setOpen] = useState(false);
  /** The typed text while editing, else null. */
  const [text, setText] = useState<string | null>(null);
  const [warning, setWarning] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [placement, setPlacement] = useState<PopoverPlacement | null>(null);
  const [portalTarget, setPortalTarget] = useState<Element | null>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const cardRef = useRef<HTMLDivElement>(null);
  const popId = useId();
  const editing = open && text !== null;
  const dirty = editing && text.trim() !== (details ?? "");

  const close = useCallback((refocus: boolean) => {
    setOpen(false);
    setText(null);
    setWarning(null);
    if (refocus) triggerRef.current?.focus();
  }, []);

  /** Escape, the trigger or a click outside: closes unless typed text would be lost. */
  const dismiss = useCallback(
    (refocus: boolean) => {
      if (dirty) setWarning(UNSAVED_TEXT);
      else close(refocus);
    },
    [dirty, close],
  );

  const reposition = useCallback(() => {
    const trigger = triggerRef.current;
    if (!trigger) return;
    const card = cardRef.current?.getBoundingClientRect();
    setPlacement(
      computePopoverPosition(
        trigger.getBoundingClientRect(),
        { width: card?.width ?? 0, height: card?.height ?? 0 },
        { width: window.innerWidth, height: window.innerHeight },
      ),
    );
  }, []);

  useLayoutEffect(() => {
    if (!open) return;
    reposition();
    window.addEventListener("resize", reposition);
    window.addEventListener("scroll", reposition, true);
    return () => {
      window.removeEventListener("resize", reposition);
      window.removeEventListener("scroll", reposition, true);
    };
  }, [open, editing, warning, details, reposition]);

  useEffect(() => {
    if (!open) return;
    const card = cardRef.current;
    if (card && !card.contains(document.activeElement))
      (card.querySelector("textarea") ?? focusableWithin(card)[0] ?? card).focus();
  }, [open, editing]);

  useEffect(() => {
    if (!open) return;
    // Capture and stop: one Escape must not also close the dialog underneath.
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      e.stopImmediatePropagation();
      dismiss(true);
    };
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      // While editing, the shield takes the clicks outside.
      if (editing || !target) return;
      if (!cardRef.current?.contains(target) && !triggerRef.current?.contains(target)) close(false);
    };
    window.addEventListener("keydown", onKeyDown, true);
    document.addEventListener("mousedown", onPointerDown);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      document.removeEventListener("mousedown", onPointerDown);
    };
  }, [open, editing, dismiss, close]);

  if (details === null && !editable && !open) {
    return (
      <button
        type="button"
        className="btn btn-small btn-ghost task-details-add"
        aria-label={`Add details to: ${task}`}
        disabled
      >
        Add details
      </button>
    );
  }

  const toggle = (anchor: Element) => {
    if (open) {
      dismiss(false);
      return;
    }
    setPlacement(null);
    setPortalTarget(anchor.closest(".modal-backdrop") ?? document.body);
    setText(details === null ? "" : null);
    setOpen(true);
  };

  const save = async (next: string | null) => {
    setBusy(true);
    setWarning(null);
    const ok = await onSave(next);
    setBusy(false);
    if (ok) close(true);
    else setWarning(NOT_SAVED);
  };

  /**
   * Keys typed here must not reach the item card (Alt+arrows move it). Tab stays in the popover,
   * which is drawn outside the page order.
   */
  const onCardKeyDown = (e: ReactKeyboardEvent) => {
    e.stopPropagation();
    if (e.key !== "Tab" || !cardRef.current) return;
    const items = focusableWithin(cardRef.current);
    if (items.length === 0) return;
    const at = items.indexOf(document.activeElement as HTMLElement);
    const next = (at + (e.shiftKey ? -1 : 1) + items.length) % items.length;
    e.preventDefault();
    items[next].focus();
  };

  return (
    <span className="task-details">
      <button
        ref={triggerRef}
        type="button"
        className={
          details === null
            ? "btn btn-small btn-ghost task-details-add"
            : "btn btn-small btn-ghost task-details-btn"
        }
        aria-label={details === null ? `Add details to: ${task}` : `Details of: ${task}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? popId : undefined}
        onClick={(e) => toggle(e.currentTarget)}
      >
        {details === null ? "Add details" : "Details"}
      </button>
      {open &&
        portalTarget &&
        createPortal(
          <>
            {editing && (
              <div
                className="task-details-shield"
                aria-hidden="true"
                onMouseDown={(e) => {
                  e.preventDefault();
                  dismiss(false);
                }}
              />
            )}
            <div
              id={popId}
              ref={cardRef}
              className="help-popover-card task-details-card"
              role="dialog"
              aria-label={`Description of: ${task}`}
              tabIndex={-1}
              onKeyDown={onCardKeyDown}
              style={
                placement
                  ? {
                      left: `${placement.left}px`,
                      top: `${placement.top}px`,
                      maxWidth: `${placement.maxWidth}px`,
                      maxHeight: `${placement.maxHeight}px`,
                    }
                  : { left: "8px", top: "8px" }
              }
            >
              <strong className="help-popover-title">Details</strong>
              {text !== null ? (
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    if (editable) void save(text.trim() === "" ? null : text.trim());
                  }}
                >
                  <textarea
                    className="seg-edit"
                    aria-label={`Description of the task: ${task}`}
                    value={text}
                    rows={5}
                    maxLength={MAX_DETAILS_CHARS}
                    onChange={(e) => {
                      setText(e.target.value);
                      setWarning(null);
                    }}
                  />
                  <div className="task-details-actions">
                    <button type="submit" className="btn btn-small" disabled={!editable || busy}>
                      Save
                    </button>
                    <button
                      type="button"
                      className="btn btn-small btn-ghost"
                      disabled={busy}
                      onClick={() => {
                        if (details === null) close(true);
                        else {
                          setText(null);
                          setWarning(null);
                        }
                      }}
                    >
                      Cancel
                    </button>
                  </div>
                </form>
              ) : (
                <>
                  <p className="task-details-text">{details ?? "No description."}</p>
                  <div className="task-details-actions">
                    <button
                      type="button"
                      className="btn btn-small"
                      disabled={!editable || busy}
                      onClick={() => setText(details ?? "")}
                    >
                      Edit
                    </button>
                    <button
                      type="button"
                      className="btn btn-small btn-ghost"
                      disabled={!editable || busy || details === null}
                      onClick={() => void save(null)}
                    >
                      Clear
                    </button>
                  </div>
                </>
              )}
              {!editable && (
                <p className="task-details-note">
                  The description cannot be changed while the meeting is being sent.
                </p>
              )}
              {warning && (
                <p className="notice notice-warn" role="alert">
                  {warning}
                </p>
              )}
            </div>
          </>,
          portalTarget,
        )}
    </span>
  );
}
