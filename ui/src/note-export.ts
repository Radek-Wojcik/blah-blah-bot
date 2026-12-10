import { useCallback, useState } from "react";
import { useBackend } from "./backend-context";
import { errorMessage } from "./hooks";
import type { Backend } from "./ipc/backend";

const MAX_TITLE_CHARS = 60;
const ISO_DATE_RE = /^\d{4}-\d{2}-\d{2}$/;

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
 * Sanitize a project or entity name for export filenames, preserving readable casing while
 * stripping path separators and unsafe filesystem characters.
 */
export function sanitizeExportName(name: string | null | undefined, fallback = "General"): string {
  const cleaned = (name ?? "")
    .normalize("NFKC")
    .replace(/[^\p{L}\p{N}]+/gu, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, MAX_TITLE_CHARS)
    .replace(/-+$/, "");
  return cleaned === "" ? fallback : cleaned;
}

function normalizeIsoDate(date: string | null | undefined): string {
  const trimmed = (date ?? "").trim();
  return ISO_DATE_RE.test(trimmed) ? trimmed : "";
}

/** Names Windows reserves for devices: a file called like this cannot be created. */
const RESERVED_FILE_NAME = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i;

/**
 * The file name offered in the Save as dialog: the title as a lowercase slug, then the date
 * (`YYYY-MM-DD`, left out when empty or not a date), then `.md`. Without a usable title the name
 * starts with `meeting-note`; a title that is a reserved device name gets `note-` in front.
 */
export function noteFileName(title: string | null | undefined, date: string): string {
  let slug = slugifyTitle(title, "meeting-note");
  if (RESERVED_FILE_NAME.test(slug)) slug = `note-${slug}`;
  return `${[slug, normalizeIsoDate(date)].filter((p) => p !== "").join("-")}.md`;
}

/** The project name shown in export file names; the Inbox has no name of its own. */
export function projectDisplayName(
  cycleId: string | null | undefined,
  name: string | null | undefined,
): string {
  const trimmed = name?.trim();
  if (trimmed) return trimmed;
  if (cycleId === "_inbox") return "Inbox";
  return cycleId?.trim() || "General";
}

/**
 * Looks the name of a project up when it is needed (a click), so an export never uses the name
 * of the project of another meeting or one that was not loaded yet. Falls back to the id.
 */
export async function lookupProjectName(
  backend: Backend,
  cycleId: string | null | undefined,
): Promise<string> {
  try {
    const list = await backend.listCycles();
    return projectDisplayName(cycleId, list.find((c) => c.id === cycleId)?.name);
  } catch {
    return projectDisplayName(cycleId, null);
  }
}

/** Default file name for downloading a meeting transcript: `Transcript-<ProjectName>-<Date>.md`. */
export function transcriptFileName(projectName: string | null | undefined, date: string): string {
  return `${["Transcript", sanitizeExportName(projectName, "General"), normalizeIsoDate(date)].filter((p) => p !== "").join("-")}.md`;
}

/** Default file name for downloading a neutral meeting summary: `Summary-<ProjectName>-<Date>.md`. */
export function neutralSummaryFileName(
  projectName: string | null | undefined,
  date: string,
): string {
  return `${["Summary", sanitizeExportName(projectName, "General"), normalizeIsoDate(date)].filter((p) => p !== "").join("-")}.md`;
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
