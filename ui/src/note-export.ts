import { useCallback, useState } from "react";
import { useBackend } from "./backend-context";
import { errorMessage } from "./hooks";

const MAX_TITLE_CHARS = 60;

function slugifyTitle(title: string | null | undefined, fallback: string): string {
  const slug = (title ?? "")
    .normalize("NFKC")
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, MAX_TITLE_CHARS)
    .replace(/-+$/, "");
  return slug === "" ? fallback : slug;
}

/**
 * The file name offered in the Save as dialog: the title as a lowercase slug, then the date
 * (`YYYY-MM-DD`, left out when empty), then `.md`. Without a usable title the name starts with `meeting-note`.
 */
export function noteFileName(title: string | null | undefined, date: string): string {
  return `${[slugifyTitle(title, "meeting-note"), date].filter((p) => p !== "").join("-")}.md`;
}

/** Default file name for downloading a meeting transcript as `.md`. */
export function transcriptFileName(title: string | null | undefined, date: string): string {
  return `${[slugifyTitle(title, "meeting"), date, "transcript"].filter((p) => p !== "").join("-")}.md`;
}

/** Default file name for downloading a neutral meeting summary as `.md`. */
export function neutralSummaryFileName(title: string | null | undefined, date: string): string {
  return `${[slugifyTitle(title, "meeting"), date, "summary"].filter((p) => p !== "").join("-")}.md`;
}

/** The UTC date of a timestamp as `YYYY-MM-DD`. */
export function isoDateUtc(unixMs: number): string {
  return new Date(unixMs).toISOString().slice(0, 10);
}

export interface SaveNoteState {
  saving: boolean;
  /** The path the note was written to, until the next attempt. */
  savedPath: string | null;
  error: string | null;
  /** Ask for a file with the Save as dialog and write the note there; a cancel changes nothing. */
  save: (defaultName: string) => Promise<void>;
}

function useSaveMarkdown(
  dialogTitle: string,
  write: (dest: string) => Promise<string>,
): SaveNoteState {
  const backend = useBackend();
  const [saving, setSaving] = useState(false);
  const [result, setResult] = useState<{
    key: (dest: string) => Promise<string>;
    savedPath: string | null;
    error: string | null;
  }>({ key: write, savedPath: null, error: null });

  const savedPath = result.key === write ? result.savedPath : null;
  const error = result.key === write ? result.error : null;

  const save = useCallback(
    async (defaultName: string) => {
      setResult({ key: write, savedPath: null, error: null });
      setSaving(true);
      try {
        const dest = await backend.saveFileAs({
          defaultName,
          extension: "md",
          title: dialogTitle,
        });
        if (dest === null) return;
        const written = await write(dest);
        setResult({ key: write, savedPath: written, error: null });
      } catch (e) {
        setResult({ key: write, savedPath: null, error: errorMessage(e) });
      } finally {
        setSaving(false);
      }
    },
    [backend, dialogTitle, write],
  );

  return { saving, savedPath, error, save };
}

/** The "Download note (.md)" flow of one meeting: Save as dialog, then the note is written. */
export function useSaveNote(meetingId: string): SaveNoteState {
  const backend = useBackend();
  const write = useCallback(
    (dest: string) => backend.saveMeetingNoteAs(meetingId, dest),
    [backend, meetingId],
  );
  return useSaveMarkdown("Save meeting note", write);
}

/** The "Download transcript (.md)" flow of one meeting: Save as dialog, then transcript is written. */
export function useSaveTranscript(meetingId: string): SaveNoteState {
  const backend = useBackend();
  const write = useCallback(
    (dest: string) => backend.saveTranscriptAs(meetingId, dest),
    [backend, meetingId],
  );
  return useSaveMarkdown("Save transcript", write);
}

/** The neutral summary (.md) export flow of one meeting: Save as dialog, then neutral summary is written. */
export function useSaveNeutralSummary(meetingId: string): SaveNoteState {
  const backend = useBackend();
  const write = useCallback(
    (dest: string) => backend.saveNeutralSummaryAs(meetingId, dest),
    [backend, meetingId],
  );
  return useSaveMarkdown("Save neutral summary", write);
}
