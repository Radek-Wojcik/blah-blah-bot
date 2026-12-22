import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const UI_SRC = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(UI_SRC, "../..");

/**
 * Explicit allowlist for non-user-facing tokens and on-disk file names that legitimately
 * contain "cycle" (such as `cycle.yaml`, repository folder names, GitHub label prefixes,
 * HTML/CSS classes, SQL queries, and Windows Recycle Bin messages).
 */
const ALLOWLIST_PATTERNS: RegExp[] = [
  /\bcycle\.yaml\b/i,
  /\brecycle bin\b/i,
  /\bcycles\//i,
  /\bcycle:/i,
  /\bcycle-row\b|\bcycle-name\b/,
  /\bcycles-changed\b|\bcycles-repo\b|\bcycle-repos\b|\bcycle_invalid\b/,
  /^demo-org\/nomad-cycles$|^team-cycles$/,
  /MARKER_START.*cycle=/,
  /bbb-issues-\{cycle_id\}\.json/,
  /^(?:SELECT|INSERT|UPDATE|DELETE|CREATE|ALTER|PRAGMA)\b/i,
  /https?:\/\//i,
  /^[A-Za-z]:\\/,
];

function isAllowlisted(literal: string): boolean {
  return ALLOWLIST_PATTERNS.some((re) => re.test(literal));
}

function walkFiles(dir: string, predicate: (filePath: string) => boolean): string[] {
  const out: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...walkFiles(full, predicate));
    } else if (entry.isFile() && predicate(full)) {
      out.push(full);
    }
  }
  return out;
}

/**
 * Advance past a Rust string literal (`"..."` or `r#*"..."#*`), char literal, or comment
 * starting at `pos` in `src`. Returns the index immediately after the token, or `pos` if none.
 */
function skipRustNonCode(src: string, pos: number): number {
  const ch = src[pos];
  const next = src[pos + 1];

  // Line comment `// ...`
  if (ch === "/" && next === "/") {
    const nl = src.indexOf("\n", pos + 2);
    return nl === -1 ? src.length : nl + 1;
  }

  // Block comment `/* ... */` (Rust allows nesting)
  if (ch === "/" && next === "*") {
    let depth = 1;
    let i = pos + 2;
    while (i < src.length && depth > 0) {
      if (src[i] === "/" && src[i + 1] === "*") {
        depth += 1;
        i += 2;
      } else if (src[i] === "*" && src[i + 1] === "/") {
        depth -= 1;
        i += 2;
      } else {
        i += 1;
      }
    }
    return i;
  }

  // Raw string `r"..."` or `r#"..."#` (also `br#*"..."#*`)
  if (
    (ch === "r" || (ch === "b" && next === "r")) &&
    (pos === 0 || !/[A-Za-z0-9_]/.test(src[pos - 1]))
  ) {
    let i = ch === "b" ? pos + 2 : pos + 1;
    let hashes = 0;
    while (src[i] === "#") {
      hashes += 1;
      i += 1;
    }
    if (src[i] === '"') {
      i += 1;
      const close = '"' + "#".repeat(hashes);
      const end = src.indexOf(close, i);
      return end === -1 ? src.length : end + close.length;
    }
  }

  // Standard string `"..."`
  if (ch === '"') {
    let i = pos + 1;
    while (i < src.length) {
      if (src[i] === "\\") {
        i += 2;
      } else if (src[i] === '"') {
        return i + 1;
      } else {
        i += 1;
      }
    }
    return src.length;
  }

  // Char literal `'a'` or `'\n'` (avoid confusing with lifetimes like `'a`)
  if (ch === "'") {
    if (src[pos + 1] === "\\") {
      const end = src.indexOf("'", pos + 2);
      if (end !== -1 && end - pos <= 10) return end + 1;
    } else if (src[pos + 2] === "'") {
      return pos + 3;
    }
  }

  return pos;
}

/**
 * Strip `#[cfg(test)]` inline blocks (e.g. `mod tests { ... }`) while preserving line numbers
 * and keeping all production code that follows out-of-line declarations like `#[cfg(test)] mod foo;`.
 */
function stripTestModules(rustSource: string): string {
  const chars = [...rustSource];
  const attrRe = /(?:^|\n)[ \t]*#\[cfg\(test\)\]/g;

  for (const match of rustSource.matchAll(attrRe)) {
    let pos = (match.index ?? 0) + match[0].length;
    const start = match.index ?? 0;

    // Skip whitespace, comments, and stacked attributes like `#[path = "..."]`.
    while (pos < rustSource.length) {
      if (/\s/.test(rustSource[pos])) {
        pos += 1;
        continue;
      }
      const afterComment = skipRustNonCode(rustSource, pos);
      if (afterComment > pos) {
        pos = afterComment;
        continue;
      }
      if (rustSource[pos] === "#" && rustSource[pos + 1] === "[") {
        let bracket = 0;
        while (pos < rustSource.length) {
          const skip = skipRustNonCode(rustSource, pos);
          if (skip > pos) {
            pos = skip;
            continue;
          }
          if (rustSource[pos] === "[") bracket += 1;
          else if (rustSource[pos] === "]") {
            bracket -= 1;
            pos += 1;
            if (bracket === 0) break;
            continue;
          }
          pos += 1;
        }
        continue;
      }
      break;
    }

    // Find either `;` (out-of-line `mod foo;` or `use ...;`) or `{ ... }` (inline block).
    let depth = 0;
    let sawOpen = false;
    while (pos < rustSource.length) {
      const skip = skipRustNonCode(rustSource, pos);
      if (skip > pos) {
        pos = skip;
        continue;
      }
      const ch = rustSource[pos];
      if (ch === "{") {
        depth += 1;
        sawOpen = true;
      } else if (ch === "}") {
        depth -= 1;
        if (sawOpen && depth <= 0) {
          pos += 1;
          break;
        }
      } else if (!sawOpen && ch === ";") {
        pos += 1;
        break;
      }
      pos += 1;
    }

    // Blank out the stripped range while preserving newlines so line numbers stay exact.
    for (let k = start; k < pos && k < chars.length; k += 1) {
      if (chars[k] !== "\n" && chars[k] !== "\r") {
        chars[k] = " ";
      }
    }
  }

  return chars.join("");
}

function scanRustSource(rel: string, rustSource: string): string[] {
  const hits: string[] = [];
  const prod = stripTestModules(rustSource);
  const lines = prod.split(/\r?\n/);

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    const trimmed = line.trim();
    if (trimmed.startsWith("//")) continue;

    for (const m of line.matchAll(/"((?:[^"\\]|\\.)*)"/g)) {
      const val = m[1];
      // Remove `{...}` format placeholders before checking user-visible text.
      const plain = val.replace(/\{[^}]*\}/g, "");
      if (!/\bcycles?\b/i.test(plain)) continue;
      if (isAllowlisted(val) || isAllowlisted(plain)) continue;
      // Skip lowercase JSON/serde/path keys without spaces (e.g. "cycle", "cycles", "cycle_id").
      if (/^[a-z0-9_./:-]+$/.test(plain) && !plain.includes(" ")) continue;
      hits.push(`${rel}:${i + 1}: ${trimmed}`);
    }
  }

  return hits;
}

describe("user-visible wording guard (no 'cycle')", () => {
  it("has no user-visible 'cycle' strings in ui/src", () => {
    const files = walkFiles(
      UI_SRC,
      (p) => (p.endsWith(".ts") || p.endsWith(".tsx")) && !p.includes(".test."),
    );
    const hits: string[] = [];

    for (const file of files) {
      const rel = path.relative(REPO_ROOT, file).replace(/\\/g, "/");
      const lines = fs.readFileSync(file, "utf8").split(/\r?\n/);

      for (let i = 0; i < lines.length; i += 1) {
        const line = lines[i];
        const trimmed = line.trim();
        if (
          trimmed.startsWith("import ") ||
          /^\}?\s*from\s+["']/.test(trimmed) ||
          trimmed.startsWith("//") ||
          trimmed.startsWith("*") ||
          trimmed.startsWith("/**")
        ) {
          continue;
        }

        // 1. Quoted/template string literals containing standalone "cycle" or "cycles"
        for (const m of line.matchAll(/(["'`])((?:\\.|(?!\1).)*)\1/g)) {
          const val = m[2];
          // Remove `${...}` code interpolations before checking user-visible text.
          const plain = val.replace(/\$\{[^}]*\}/g, "");
          if (!/\bcycles?\b/i.test(plain)) continue;
          if (isAllowlisted(plain)) continue;
          const before = line.slice(0, m.index ?? 0);
          if (
            /(?:data-testid|className|id|htmlFor|invoke|listen|params\.get|params\.set|field|page\s*===|step\s*===|key)\s*[:=(]\s*$/.test(
              before,
            )
          ) {
            continue;
          }
          // Skip lowercase protocol/field keys like `"cycle"` or `"cycles"` (but flag `"Cycle"`).
          if (plain === "cycle" || plain === "cycles") continue;
          hits.push(`${rel}:${i + 1}: ${trimmed}`);
        }

        // 2. JSX text nodes between `>` and `<`
        const noStrings = trimmed.replace(/(["'`])(?:\\.|(?!\1).)*\1/g, '""');
        for (const m of noStrings.matchAll(/>([^<>{}]+)</g)) {
          if (/\bcycles?\b/i.test(m[1]) && !isAllowlisted(m[1])) {
            hits.push(`${rel}:${i + 1}: ${trimmed}`);
          }
        }
      }
    }

    expect(hits, `Found user-visible "cycle" wording in ui/src:\n${hits.join("\n")}`).toEqual([]);
  });

  it("has no user-visible 'cycle' string literals in Rust crates", () => {
    const cratesDir = path.join(REPO_ROOT, "crates");
    const files = walkFiles(cratesDir, (p) => {
      const norm = p.replace(/\\/g, "/");
      return (
        norm.includes("/src/") &&
        norm.endsWith(".rs") &&
        !norm.endsWith("tests.rs") &&
        !norm.includes("/tests/") &&
        !norm.includes("/testing/") &&
        !norm.includes("/release_check/")
      );
    });
    const hits: string[] = [];

    for (const file of files) {
      const rel = path.relative(REPO_ROOT, file).replace(/\\/g, "/");
      hits.push(...scanRustSource(rel, fs.readFileSync(file, "utf8")));
    }

    expect(hits, `Found user-visible "cycle" wording in Rust crates:\n${hits.join("\n")}`).toEqual(
      [],
    );
  });

  it("still scans Rust production code after out-of-line #[cfg(test)] mod declarations", () => {
    const sample = [
      "#[cfg(test)]",
      '#[path = "../bundle_guard.rs"]',
      "mod bundle_guard;",
      "",
      "pub fn run() {",
      '    let msg = "could not emit the cycles change";',
      '    let err = IpcError::new("Cycle not found");',
      "}",
      "",
      "#[cfg(test)]",
      "mod tests {",
      '    const TEST_ONLY: &str = "a cycle fixture";',
      "}",
    ].join("\n");

    const hits = scanRustSource("crates/app/src/lib.rs", sample);
    expect(hits).toEqual([
      'crates/app/src/lib.rs:6: let msg = "could not emit the cycles change";',
      'crates/app/src/lib.rs:7: let err = IpcError::new("Cycle not found");',
    ]);
  });
});
