import type { Backend } from "./ipc/backend";

// eslint-disable-next-line no-control-regex -- rejecting control characters is the point
const FORBIDDEN_CHARS = /[\s\u0000-\u001f\u007f-\u009f"\\]/;
const HTTP_WITH_AUTHORITY = /^https?:\/\/[^/?#\\]/i;

/**
 * Validates that `raw` is a safe `http:` or `https:` URL with a non-empty host and no whitespace,
 * control characters, quotes, or backslashes. Returns the normalized URL string (`parsed.href`),
 * or `null` for disallowed schemes (`file:`, `javascript:`, `data:`, `ms-settings:`, etc.) and
 * malformed values.
 */
export function normalizeExternalUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (trimmed === "" || FORBIDDEN_CHARS.test(trimmed) || !HTTP_WITH_AUTHORITY.test(trimmed)) {
    return null;
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
  if (parsed.hostname === "" || parsed.hostname.startsWith(".")) return null;
  return parsed.href;
}

/**
 * Opens an external `http:` / `https:` URL in the user's default browser via the Tauri backend
 * when available, falling back to `window.open` outside the desktop shell. Refuses any non-http(s)
 * scheme and returns `false` without invoking the backend or `window.open`.
 */
export async function openExternalUrl(
  raw: string,
  backend?: Pick<Backend, "openExternalUrl"> | null,
): Promise<boolean> {
  const safe = normalizeExternalUrl(raw);
  if (safe === null) return false;
  if (backend) {
    await backend.openExternalUrl(safe);
    return true;
  }
  if (typeof window !== "undefined" && typeof window.open === "function") {
    window.open(safe, "_blank", "noopener,noreferrer");
    return true;
  }
  return false;
}
