import { useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "../hooks";
import type { DraftView } from "../ipc/types";

const AUTOSAVE_DEBOUNCE_MS = 400;

/**
 * Edits whose save failed after their editor was gone (another meeting was opened). They are
 * kept here and put back in the editor, with the reason, when the meeting is opened again.
 */
export type FailedSaves = Map<string, { text: string; message: string }>;

export interface AutosavedText {
  text: string;
  /** There is a text to edit: the source has arrived or an unsaved edit was put back. */
  ready: boolean;
  saveState: "idle" | "saving" | "saved" | "error";
  saveError: string | null;
  change: (next: string) => void;
  /** Saves what is pending now. Never rejects; `isDirty` tells whether it worked. */
  flush: () => Promise<void>;
  isDirty: () => boolean;
  /** Drops the edit: `regenerate` removes the stored one and answers with the generated text. */
  discard: (regenerate: () => Promise<string>) => Promise<void>;
  /** Forgets what was not saved, after the text it belongs to was replaced. */
  abandon: () => Promise<void>;
}

/**
 * The text of one hand-editable report, saved as it is typed. Leaving the meeting, hiding the
 * window and switching the view keep what was typed.
 */
export function useAutosavedText({
  meetingId,
  source,
  revision,
  echoes,
  save,
  failed,
  label,
  onViewUpdated,
  onSaveError,
  onExternal,
}: {
  meetingId: string;
  /** The stored or generated text, `null` while it is not loaded. */
  source: string | null;
  /** Changes whenever `source` was read again, even when the text is the same. */
  revision?: unknown;
  /**
   * The source repeats saved texts back late (the draft view does), so those are not external
   * changes. Leave unset when every revision of the source is a fresh read.
   */
  echoes?: boolean;
  save: (text: string) => Promise<DraftView>;
  failed: FailedSaves;
  /** Names the edit in the message of a save that failed after the editor was gone. */
  label: string;
  onViewUpdated: (next: DraftView) => void;
  /** A save that failed after the editor was gone: the parent shows it. */
  onSaveError: (message: string) => void;
  /** An external change replaced the text. */
  onExternal?: () => void;
}): AutosavedText {
  // An edit that could not be saved when this meeting was left comes back as unsaved text.
  const [recovered] = useState(() => failed.get(meetingId) ?? null);
  const [text, setText] = useState(recovered?.text ?? source ?? "");
  const [saveState, setSaveState] = useState<AutosavedText["saveState"]>(
    recovered ? "error" : "idle",
  );
  const [saveError, setSaveError] = useState<string | null>(
    recovered ? `${recovered.message} It was put back here; saving again.` : null,
  );

  // What the editor holds right now, and the last text sent to the backend. Both are plain refs
  // that change synchronously: a flush or an unmount must never send an older text.
  const editedRef = useRef(recovered?.text ?? source ?? "");
  // `null`: a recovered edit is unsaved whatever it says, also when it is empty.
  const lastSavedRef = useRef<string | null>(recovered ? null : (source ?? ""));
  // Texts this editor saved: the draft view echoing one of them back is not an external change.
  const echoRef = useRef(new Set<string>(source === null ? [] : [source]));
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Saves run one after another, so a slow answer can never overwrite a newer text.
  const chainRef = useRef<Promise<void>>(Promise.resolve());
  const pendingRef = useRef(0);
  const mountedRef = useRef(true);
  const callbacks = useRef({ save, onViewUpdated, onSaveError, onExternal });
  useEffect(() => {
    callbacks.current = { save, onViewUpdated, onSaveError, onExternal };
  });

  const clearTimer = () => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  };

  const adopt = useCallback((next: string) => {
    clearTimer();
    editedRef.current = next;
    lastSavedRef.current = next;
    echoRef.current = new Set([next]);
    setText(next);
    setSaveState("idle");
    setSaveError(null);
  }, []);

  // An external change of the text (an item edit, an accepted new draft, a reset) replaces it,
  // unless the user has typed something that was not saved yet or a save is under way.
  useEffect(() => {
    if (source === null) return;
    if (echoes ? echoRef.current.has(source) : source === lastSavedRef.current) return;
    const dirty =
      editedRef.current !== lastSavedRef.current ||
      timerRef.current !== null ||
      pendingRef.current > 0;
    if (dirty) return;
    adopt(source);
    callbacks.current.onExternal?.();
  }, [source, revision, echoes, adopt]);

  /** Saves the text the editor holds now (after the saves already under way). Never rejects. */
  const persist = useCallback((): Promise<void> => {
    pendingRef.current += 1;
    const run = async () => {
      try {
        const value = editedRef.current;
        if (value === lastSavedRef.current) {
          // What an earlier save could not store was undone meanwhile.
          failed.delete(meetingId);
          return;
        }
        const previous = lastSavedRef.current;
        lastSavedRef.current = value;
        echoRef.current.add(value);
        if (mountedRef.current) {
          setSaveState("saving");
          setSaveError(null);
        }
        try {
          const next = await callbacks.current.save(value);
          // An older text that failed must not come back over this one.
          failed.delete(meetingId);
          callbacks.current.onViewUpdated(next);
          if (mountedRef.current) setSaveState("saved");
        } catch (e) {
          // Not saved: the text stays unsaved, so the next change or flush tries again.
          lastSavedRef.current = previous;
          if (mountedRef.current) {
            setSaveState("error");
            setSaveError(errorMessage(e));
          } else {
            const message = `The ${label} was not saved: ${errorMessage(e)}`;
            failed.set(meetingId, { text: value, message });
            console.error(message);
            callbacks.current.onSaveError(message);
          }
        }
      } finally {
        pendingRef.current -= 1;
      }
    };
    const next = chainRef.current.then(run);
    chainRef.current = next;
    return next;
  }, [failed, label, meetingId]);

  const flush = useCallback((): Promise<void> => {
    clearTimer();
    return persist();
  }, [persist]);

  const persistRef = useRef(persist);
  useEffect(() => {
    persistRef.current = persist;
  });
  // Leaving the pane (another tab, another meeting) keeps what was typed.
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearTimer();
      if (editedRef.current !== lastSavedRef.current) void persistRef.current();
    };
  }, []);

  // Coming back to a meeting whose last edit was not saved: say why and try again.
  useEffect(() => {
    if (!recovered) return;
    failed.delete(meetingId);
    timerRef.current = setTimeout(() => {
      timerRef.current = null;
      void persistRef.current();
    }, AUTOSAVE_DEBOUNCE_MS);
    // Only once, on mount.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Closing the window or hiding the page while the debounce runs: start the save now.
  useEffect(() => {
    const flushNow = () => {
      if (editedRef.current !== lastSavedRef.current) {
        clearTimer();
        void persistRef.current();
      }
    };
    const onHide = () => {
      if (document.visibilityState === "hidden") flushNow();
    };
    window.addEventListener("beforeunload", flushNow);
    document.addEventListener("visibilitychange", onHide);
    return () => {
      window.removeEventListener("beforeunload", flushNow);
      document.removeEventListener("visibilitychange", onHide);
    };
  }, []);

  const change = (next: string) => {
    editedRef.current = next;
    setText(next);
    clearTimer();
    timerRef.current = setTimeout(() => {
      timerRef.current = null;
      void persist();
    }, AUTOSAVE_DEBOUNCE_MS);
  };

  const isDirty = useCallback(() => editedRef.current !== lastSavedRef.current, []);

  const discard = async (regenerate: () => Promise<string>) => {
    clearTimer();
    try {
      await chainRef.current;
      adopt(await regenerate());
    } catch (e) {
      setSaveError(errorMessage(e));
      setSaveState("error");
    }
  };

  const abandon = async () => {
    clearTimer();
    await chainRef.current;
    adopt(lastSavedRef.current ?? "");
  };

  return {
    text,
    ready: source !== null || recovered !== null,
    saveState,
    saveError,
    change,
    flush,
    isDirty,
    discard,
    abandon,
  };
}
