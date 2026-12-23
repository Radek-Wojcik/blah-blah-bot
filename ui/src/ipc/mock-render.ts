/**
 * The mock's version of the report template engine (`crates/cycle-store/src/template.rs` and
 * `render.rs`), following `docs/CYCLES.md`: placeholders, item lines, built-in sections and the
 * removal of empty headings. Only the mock uses it; the real application renders in Rust.
 */
import { SECTION_ID } from "./mock-util";
import type {
  CycleIssue,
  Draft,
  DraftItem,
  ItemType,
  RenderVariant,
  TemplateDto,
  TemplateSection,
} from "./types";

/** The default template (ADR 0017), the text of `templates/default.md` of a new cycle. */
export const DEFAULT_TEMPLATE_TEXT =
  "# {title}\n\n{date} · {participants}\n\n{summary_section}\n\n{sections}\n\n---\n[Full transcript](transcript.md)\n";

/** The placeholders a template body may use. */
export const PLACEHOLDERS = [
  "title",
  "date",
  "participants",
  "summary",
  "summary_section",
  "sections",
  "section:<id>",
  "tasks",
  "decisions",
  "topics",
  "notes",
  "ideas",
  "budgets",
  "transcript_link",
  "report_link",
];

const SIMPLE = new Set(PLACEHOLDERS.filter((p) => !p.includes(":")));

export const UNVERIFIED_MARKER = "(unverified quote)";

type Token = { text: string } | { placeholder: string };

function placeholderOf(name: string): string | null {
  if (SIMPLE.has(name)) return name;
  if (name.startsWith("section:") && SECTION_ID.test(name.slice("section:".length))) return name;
  return null;
}

/** Splits a body into text and placeholders. `{{` and `}}` are literal braces. */
export function tokenize(body: string): { tokens: Token[]; issues: CycleIssue[] } {
  const chars = [...body];
  const tokens: Token[] = [];
  const issues: CycleIssue[] = [];
  let text = "";
  let line = 1;
  let i = 0;
  while (i < chars.length) {
    const c = chars[i];
    if (c === "\n") {
      line += 1;
      text += c;
      i += 1;
    } else if (c === "{" && chars[i + 1] === "{") {
      text += "{";
      i += 2;
    } else if (c === "}" && chars[i + 1] === "}") {
      text += "}";
      i += 2;
    } else if (c === "{") {
      let off = -1;
      for (let j = i + 1; j < chars.length; j += 1) {
        if (chars[j] === "}" || chars[j] === "{" || chars[j] === "\n") {
          off = j - (i + 1);
          break;
        }
      }
      if (off >= 0 && chars[i + 1 + off] === "}") {
        const name = chars.slice(i + 1, i + 1 + off).join("");
        const found = placeholderOf(name);
        if (found) {
          if (text !== "") {
            tokens.push({ text });
            text = "";
          }
          tokens.push({ placeholder: found });
        } else {
          issues.push({
            path: "body",
            message: `line ${line}: unknown placeholder {${name}} (use {{ and }} for literal braces)`,
          });
        }
        i += off + 2;
      } else {
        issues.push({
          path: "body",
          message: `line ${line}: '{' is not closed on the same line (use {{ for a literal brace)`,
        });
        i += 1;
      }
    } else {
      text += c;
      i += 1;
    }
  }
  if (text !== "") tokens.push({ text });
  return { tokens, issues };
}

function sectionIssues(sections: TemplateSection[]): CycleIssue[] {
  const issues: CycleIssue[] = [];
  const seen = new Map<string, number>();
  sections.forEach((s, i) => {
    const path = `sections[${i}]`;
    if (!SECTION_ID.test(s.id)) {
      issues.push({
        path: `${path}.id`,
        message: `section id "${s.id}" must start with a lowercase letter and contain only lowercase letters, digits, '_' and '-'`,
      });
    }
    if (s.title.trim() === "") {
      issues.push({ path: `${path}.title`, message: "the title must not be empty" });
    }
    const first = seen.get(s.id);
    if (first !== undefined) {
      issues.push({
        path: `${path}.id`,
        message: `duplicate section id "${s.id}" (first used at sections[${first}])`,
      });
    } else {
      seen.set(s.id, i);
    }
  });
  return issues;
}

/** Everything that can be wrong with a template: its sections, its name and its placeholders. */
export function validateTemplateDto(t: TemplateDto, checkName = true): CycleIssue[] {
  const issues = sectionIssues(t.sections);
  if (checkName && !/^[A-Za-z0-9][A-Za-z0-9_-]*$/.test(t.name)) {
    issues.push({ path: "name", message: `template name "${t.name}" is not a valid file name` });
  }
  const { tokens, issues: bodyIssues } = tokenize(t.body);
  issues.push(...bodyIssues);
  if (bodyIssues.length === 0 && t.sections.length > 0) {
    for (const token of tokens) {
      if (!("placeholder" in token) || !token.placeholder.startsWith("section:")) continue;
      const id = token.placeholder.slice("section:".length);
      if (!t.sections.some((s) => s.id === id)) {
        issues.push({
          path: "body",
          message: `{section:${id}} refers to a section the front matter does not declare`,
        });
      }
    }
  }
  return issues;
}

// ----- rendering -------------------------------------------------------------------------

type Lang = "pl" | "en";

const BUILTIN: { type: ItemType; en: string; pl: string }[] = [
  { type: "decision", en: "Decisions", pl: "Decyzje" },
  { type: "task", en: "Tasks", pl: "Zadania" },
  { type: "topic", en: "Open topics", pl: "Otwarte tematy" },
  { type: "note", en: "Notes", pl: "Notatki" },
  { type: "idea", en: "Ideas", pl: "Pomysły" },
  { type: "budget", en: "Budgets", pl: "Budżety" },
];

interface Person {
  id: string;
  name: string;
}

/** Puts a zero-width space after the `@` of `@everyone` and `@here` (any case). */
export function neutraliseMentions(text: string): string {
  return text.replace(/@(?=everyone|here)/gi, "@\u200b");
}

/** One item as a Markdown bullet line (`docs/CYCLES.md`, "Item lines"). */
export function itemLine(item: DraftItem, people: Person[], variant: RenderVariant): string {
  const text = item.text.split(/\s+/).filter(Boolean).join(" ");
  let line = "- ";
  if (item.type === "task") {
    if (variant === "markdown") line += "[ ] ";
    line += `${text} (${assigneeLabel(item, people)}, ${dueLabel(item)})`;
  } else {
    line += text;
  }
  if (item.source && !item.source.verified) line += ` ${UNVERIFIED_MARKER}`;
  return line;
}

function assigneeLabel(item: DraftItem, people: Person[]): string {
  const mark = item.certainty.assignee === "stated" ? "" : "?";
  if (item.assignee !== null) {
    const name = people.find((p) => p.id === item.assignee)?.name ?? item.assignee;
    return `@${name}${mark}`;
  }
  const outside = item.assigneeName?.trim();
  if (outside) {
    return `@${outside}${mark}`;
  }
  return "@?";
}

function dueLabel(item: DraftItem): string {
  if (item.due === null) return "due ?";
  return `due ${item.due}${item.certainty.due === "stated" ? "" : "?"}`;
}

export function defaultTitle(draft: Draft, lang: Lang): string {
  return `${lang === "pl" ? "Spotkanie" : "Meeting"} ${draft.cycle} ${draft.date}`;
}

/** Stands in the text for a placeholder that expanded to nothing; `tidy` removes it. */
const EMPTY_MARK = "\ue000";

function headingLevel(line: string): number | null {
  let hashes = 0;
  while (line[hashes] === "#") hashes += 1;
  return hashes >= 1 && hashes <= 6 && line[hashes] === " " ? hashes : null;
}

/**
 * Removes empty headings (level 2 and deeper), trailing spaces and extra blank lines, and puts
 * one blank line around every heading. A heading is empty when nothing but blank lines follows
 * it before the next heading or `---`, or when the first block under it is made of placeholders
 * that expanded to nothing (`## Tasks`, `{tasks}`, a blank line, then a link).
 */
function tidy(text: string): string {
  const raw = text.split("\n");
  if (raw[raw.length - 1] === "") raw.pop();
  const isMark = (l: string) =>
    l.includes(EMPTY_MARK) && l.split(EMPTY_MARK).join("").trim() === "";
  const marked = raw.map(isMark);
  const lines = raw.map((l) => l.split(EMPTY_MARK).join("").trimEnd());
  let inFence = false;
  const fenced = lines.map((l) => {
    if (l.trimStart().startsWith("```")) {
      inFence = !inFence;
      return true;
    }
    return inFence;
  });
  const levelAt = (i: number) => (fenced[i] ? null : headingLevel(lines[i]));
  // A line that is blank for real, not just because an empty placeholder stood on it.
  const plainBlank = (j: number) => lines[j] === "" && !marked[j];
  const firstBlockIsEmpty = (i: number): boolean => {
    let j = i + 1;
    while (j < lines.length && plainBlank(j)) j += 1;
    const start = j;
    while (j < lines.length && !plainBlank(j)) {
      if (!marked[j]) return false;
      j += 1;
    }
    return j > start;
  };
  const keep = lines.map(() => true);
  lines.forEach((_, i) => {
    const level = levelAt(i);
    if (level === null || level < 2) return;
    if (firstBlockIsEmpty(i)) {
      keep[i] = false;
      return;
    }
    let hasContent = false;
    for (let j = i + 1; j < lines.length; j += 1) {
      if (!fenced[j] && lines[j] === "---") break;
      const l = levelAt(j);
      if (l !== null && l <= level) break;
      if (l === null && lines[j] !== "") {
        hasContent = true;
        break;
      }
    }
    keep[i] = hasContent;
  });
  let out = "";
  // True at the start of the output and right after a blank line.
  let atBlockStart = true;
  let prevHeading = false;
  lines.forEach((line, i) => {
    if (!keep[i]) return;
    if (line === "") {
      if (!atBlockStart) {
        out += "\n";
        atBlockStart = true;
      }
      return;
    }
    const heading = levelAt(i) !== null;
    // A heading is always set apart from the text before and after it.
    if (!atBlockStart && (heading || prevHeading)) out += "\n";
    out += `${line}\n`;
    atBlockStart = false;
    prevHeading = heading;
  });
  while (out.endsWith("\n\n")) out = out.slice(0, -1);
  return out;
}

/**
 * Renders a draft with a template body. Throws an `Error` with the first problem when the body
 * has an unknown placeholder (the real renderer reports it as an error too).
 */
export function renderReport(
  draft: Draft,
  people: Person[],
  body: string,
  lang: Lang,
  variant: RenderVariant,
  /** The people detected in the meeting; `{participants}` lists `people` without them. */
  headerPeople: string[] = [],
): string {
  const { tokens, issues } = tokenize(body.replace(/\r\n/g, "\n"));
  if (issues.length > 0) throw new Error(issues[0].message);
  const list = (items: DraftItem[]) => items.map((i) => itemLine(i, people, variant)).join("\n");
  const ofType = (t: ItemType) => list(draft.items.filter((i) => i.type === t));
  const builtin = draft.mode === "fixed" || draft.sections.length === 0;
  // Items without a section, or with an unknown one, go to the last section.
  const sectionIndex = (item: DraftItem): number => {
    const found = draft.sections.findIndex((s) => s.id === item.section);
    return found >= 0 ? found : draft.sections.length - 1;
  };
  const sectionsBlock = (): string => {
    const blocks: string[] = [];
    if (builtin) {
      for (const b of BUILTIN) {
        const l = ofType(b.type);
        if (l !== "") blocks.push(`## ${lang === "pl" ? b.pl : b.en}\n\n${l}`);
      }
    } else {
      draft.sections.forEach((s, idx) => {
        const l = list(draft.items.filter((i) => sectionIndex(i) === idx));
        if (l !== "") blocks.push(`## ${s.title}\n\n${l}`);
      });
    }
    return blocks.join("\n\n");
  };
  const sectionList = (id: string): string => {
    const idx = draft.sections.findIndex((s) => s.id === id);
    if (idx < 0 || builtin) return "";
    return list(draft.items.filter((i) => sectionIndex(i) === idx));
  };
  const expand = (name: string): string => {
    switch (name) {
      case "title":
        return defaultTitle(draft, lang);
      case "date":
        return draft.date;
      case "participants":
        return (headerPeople.length > 0 ? headerPeople : people.map((p) => p.name)).join(", ");
      case "summary":
        return draft.summary.trim();
      case "summary_section": {
        const summary = draft.summary.trim();
        return summary === ""
          ? ""
          : `## ${lang === "pl" ? "Podsumowanie" : "Summary"}\n\n${summary}`;
      }
      case "sections":
        return sectionsBlock();
      case "tasks":
        return ofType("task");
      case "decisions":
        return ofType("decision");
      case "topics":
        return ofType("topic");
      case "notes":
        return ofType("note");
      case "ideas":
        return ofType("idea");
      case "budgets":
        return ofType("budget");
      case "transcript_link":
        return "transcript.md";
      case "report_link":
        return "report.md";
      default:
        return name.startsWith("section:") ? sectionList(name.slice("section:".length)) : "";
    }
  };
  let out = "";
  for (const t of tokens) {
    if ("text" in t) {
      out += t.text;
    } else {
      const text = expand(t.placeholder);
      out += text.trim() === "" ? EMPTY_MARK : text;
    }
  }
  // Item text, the summary and section titles come from a model: the report must not be able to
  // notify everybody where it is posted.
  return neutraliseMentions(tidy(out));
}

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Words that are also given names: only a capitalised speaker label is replaced (as in the app). */
const AMBIGUOUS_FIRST_NAMES = new Set(
  (
    "art bill bob cat dan don dot eve fay gil guy hal ian jan jay jin joe joy jun kai kay ken kim " +
    "kit lee leo lin lou mae mark mat max may meg mel mia moe nat ned pam pat ray rob rod ron roy " +
    "sam sue ted tim tom val van vic wes will zak"
  ).split(" "),
);
const SPEAKER_VERBS =
  "said|mentioned|noted|proposed|suggested|decided|asked|added|confirmed|agreed|" +
  "powiedział[a]?|wspomniał[a]?|zauważył[a]?|zaproponował[a]?|zasugerował[a]?|" +
  "zdecydował[a]?|zapytał[a]?|dodał[a]?|potwierdził[a]?|zgodził[a]?|stwierdził[a]?";

/** Grammatical cases of a removed mention, in the order of the replacement tables. */
const NOM = 0;
const GEN = 1;
const DAT = 2;
const ACC = 3;
const INST = 4;
const LOC = 5;

const PL_TEAM = ["zespół", "zespołu", "zespołowi", "zespół", "zespołem", "zespole"];
const PL_SOMEONE = ["ktoś", "kogoś", "komuś", "kogoś", "kimś", "kimś"];

/** A removed mention is one private-use character per case until the labels are written. */
const mentionChar = (c: number) => String.fromCharCode(0xe001 + c);

const words = (s: string) => s.split(" ");

/** Masculine past tense and impersonal form, as `PL_VERBS` in the app. */
const PL_VERBS: [string, string][] = words(
  "dodał:dodano doprecyzował:doprecyzowano dostarczył:dostarczono dyskutował:dyskutowano " +
    "kupił:kupiono naprawił:naprawiono obiecał:obiecano ocenił:oceniono odrzucił:odrzucono " +
    "omawiał:omawiano omówił:omówiono opisał:opisano opracował:opracowano " +
    "podkreślił:podkreślono pokazał:pokazano poinformował:poinformowano poprosił:poproszono " +
    "postanowił:postanowiono potwierdził:potwierdzono powiedział:powiedziano " +
    "przedstawił:przedstawiono przekazał:przekazano przełożył:przełożono " +
    "przeprowadził:przeprowadzono przetestował:przetestowano przygotował:przygotowano " +
    "przyjął:przyjęto raportował:raportowano rozpoczął:rozpoczęto rozważył:rozważono " +
    "skończył:skończono sprawdził:sprawdzono stwierdził:stwierdzono ukończył:ukończono " +
    "uruchomił:uruchomiono ustalił:ustalono uzgodnił:uzgodniono uznał:uznano " +
    "wdrożył:wdrożono wskazał:wskazano wspomniał:wspomniano wybrał:wybrano " +
    "wyjaśnił:wyjaśniono wykonał:wykonano wyraził:wyrażono wysłał:wysłano " +
    "zaakceptował:zaakceptowano zadeklarował:zadeklarowano zakończył:zakończono " +
    "zalecił:zalecono zamontował:zamontowano zamówił:zamówiono zaoferował:zaoferowano " +
    "zapowiedział:zapowiedziano zaprezentował:zaprezentowano zaprojektował:zaprojektowano " +
    "zaproponował:zaproponowano zaplanował:zaplanowano zapytał:zapytano " +
    "zaraportował:zaraportowano zasugerował:zasugerowano zatwierdził:zatwierdzono " +
    "zauważył:zauważono zaznaczył:zaznaczono zbudował:zbudowano zdecydował:zdecydowano " +
    "zgłosił:zgłoszono zgodził:zgodzono zintegrował:zintegrowano zobowiązał:zobowiązano " +
    "zwrócił:zwrócono",
).map((pair) => pair.split(":") as [string, string]);

/** Past-tense form to its impersonal form and gender/number. */
const PL_FORMS = new Map<string, { impersonal: string; form: number }>(
  PL_VERBS.flatMap(([masc, impersonal]) => {
    let forms: string[];
    if (masc.endsWith("ął")) {
      const base = masc.slice(0, -2);
      forms = [masc, `${base}ęła`, `${base}ęli`, `${base}ęły`];
    } else {
      const plural = /(?:iedział|mniał)$/.test(masc)
        ? `${masc.slice(0, -2)}eli`
        : `${masc.slice(0, -1)}li`;
      forms = [masc, `${masc}a`, plural, `${masc}y`];
    }
    return forms.map((f, form) => [f, { impersonal, form }] as const);
  }),
);
const IMPERSONALS = new Set(PL_VERBS.map(([, impersonal]) => impersonal));

const PL_ADVERBS = new Set(
  words(
    "również także też następnie potem później dodatkowo ponadto jednak już wstępnie wspólnie " +
      "wcześniej dziś dzisiaj wczoraj jeszcze ostatecznie krótko szczegółowo wyraźnie " +
      "natomiast więc ostatnio głównie nie",
  ),
);

/** Genitive, dative, accusative, instrumental and locative of one Polish name or surname. */
function inflectPlWord(word: string): string[] | null {
  if (word.length < 3 || !/^\p{L}+$/u.test(word)) return null;
  const lower = word.toLowerCase();
  const forms = (stem: string, endings: string[]) => endings.map((e) => stem + e);
  if (/(?:ska|cka|dzka)$/.test(lower)) {
    return forms(word.slice(0, -1), ["iej", "iej", "ą", "ą", "iej"]);
  }
  if (/(?:ski|cki|dzki)$/.test(lower)) return forms(word, ["ego", "emu", "ego", "m", "m"]);
  if (lower.endsWith("a")) {
    const stem = word.slice(0, -1);
    const s = stem.toLowerCase();
    let gen: string;
    let dat: string;
    if (/(?:si|zi|ci|ni)$/.test(s)) gen = dat = stem;
    // "Maja" gives "Mai", while "Alicja" keeps the "j" ("Alicji").
    else if (/[aeou]j$/.test(s)) gen = dat = `${word.slice(0, -2)}i`;
    else if (/[ilj]$/.test(s)) gen = dat = `${stem}i`;
    else if (s.endsWith("k")) [gen, dat] = [`${stem}i`, `${word.slice(0, -2)}ce`];
    else if (s.endsWith("g")) [gen, dat] = [`${stem}i`, `${word.slice(0, -2)}dze`];
    else if (s.endsWith("t")) [gen, dat] = [`${stem}y`, `${word.slice(0, -2)}cie`];
    else if (s.endsWith("d")) [gen, dat] = [`${stem}y`, `${stem}zie`];
    else if (s.endsWith("r")) [gen, dat] = [`${stem}y`, `${stem}ze`];
    else [gen, dat] = [`${stem}y`, `${stem}ie`];
    return [gen, dat, `${stem}ę`, `${stem}ą`, dat];
  }
  if (lower.endsWith("ek")) return forms(`${word.slice(0, -2)}k`, ["a", "owi", "a", "iem", "u"]);
  if (lower.endsWith("eł")) {
    const base = word.slice(0, -2);
    return [`${base}ła`, `${base}łowi`, `${base}ła`, `${base}łem`, `${base}le`];
  }
  if (/[eiouyęąó]$/.test(lower)) return null;
  if (/[kg]$/.test(lower)) return forms(word, ["a", "owi", "a", "iem", "u"]);
  const loc = lower.endsWith("r") ? "ze" : /(?:l|j|sz|cz)$/.test(lower) ? "u" : "ie";
  return forms(word, ["a", "owi", "a", "em", loc]);
}

/** Replaces inflected, capitalised name forms with case-tagged mentions. */
function replaceInflectedNames(text: string, names: string[]): string {
  const forms = new Map<string, number>();
  for (const name of names) {
    if (isAmbiguousName(name)) continue;
    const parts = name.trim().split(/\s+/).map(inflectPlWord);
    if (parts.some((p) => p === null)) continue;
    [GEN, DAT, ACC, INST, LOC].forEach((c, i) => {
      const form = parts.map((p) => p![i]).join(" ");
      if (form && !names.includes(form) && !forms.has(form)) forms.set(form, c);
    });
  }
  let out = text;
  for (const [form, c] of [...forms].sort((a, b) => b[0].length - a[0].length)) {
    const bare = `(?<![\\p{L}\\p{N}_])${escapeRegExp(form)}(?![\\p{L}\\p{N}_])`;
    out = out.replace(new RegExp(bare, "gu"), mentionChar(c));
  }
  return out;
}

interface NoteToken {
  space: boolean;
  word: string;
  punct: string;
  mention: number | null;
}

const noteToken = (space: boolean, part: Partial<NoteToken>): NoteToken => ({
  space,
  word: "",
  punct: "",
  mention: null,
  ...part,
});

const lowerAt = (tokens: NoteToken[], i: number) => tokens[i]?.word.toLowerCase() ?? "";

function tokenizeLine(line: string): NoteToken[] {
  return [...line.matchAll(/(\s*)(?:([\p{L}\p{M}\p{N}_]+)|(\S))/gu)].map((m) => {
    const space = m[1] !== "";
    if (m[2] !== undefined) return noteToken(space, { word: m[2] });
    const code = m[3]!.charCodeAt(0) - 0xe001;
    return code >= NOM && code <= LOC
      ? noteToken(space, { mention: code })
      : noteToken(space, { punct: m[3]! });
  });
}

const ABBREVIATIONS = new Set(words("np tzw ok tj tzn dr ul godz m in"));

function splitSentences(tokens: NoteToken[]): NoteToken[][] {
  const sentences: NoteToken[][] = [];
  let current: NoteToken[] = [];
  tokens.forEach((t, i) => {
    const ends =
      /^[.!?…]$/.test(t.punct) &&
      (tokens[i + 1]?.space ?? true) &&
      !(t.punct === "." && ABBREVIATIONS.has(lowerAt(current, current.length - 1)));
    current.push(t);
    if (ends) {
      sentences.push(current);
      current = [];
    }
  });
  if (current.length > 0) sentences.push(current);
  return sentences;
}

const isLiteralTeam = (t: NoteToken) => t.word.toLowerCase() === "zespół";

const BEFORE_SUBJECT = new Set(
  words("a i oraz natomiast że ale więc zaś bo ponieważ następnie potem również także"),
);

/** A literal "zespół" that can be the subject: not part of "nasz zespół" and the like. */
function atClauseStart(tokens: NoteToken[], i: number): boolean {
  const prev = tokens[i - 1];
  if (!prev) return true;
  if (prev.punct) return /^[,;:\-–—(]$/.test(prev.punct);
  return BEFORE_SUBJECT.has(prev.word.toLowerCase());
}

/** The case of the mention at `i`, corrected by the preposition or verb before it. */
function effectiveCase(tokens: NoteToken[], i: number, c: number): number {
  const prev = lowerAt(tokens, i - 1);
  if ((prev === "z" || prev === "ze") && (c === NOM || c === INST)) return INST;
  if (["od", "do", "dla", "u", "bez"].includes(prev)) return GEN;
  // Neither takes the genitive, which looks like the accusative for men.
  if ((prev === "na" || prev === "o") && c === GEN) return ACC;
  if (prev === "przez") return ACC;
  if (["o", "przy", "po"].includes(prev) && (c === NOM || c === DAT || c === LOC)) return LOC;
  if (c === GEN && (PL_FORMS.has(prev) || IMPERSONALS.has(prev))) return ACC;
  return c;
}

/** End (exclusive) of a coordinated group of people starting at `i` ("X, Y i Z"). */
function groupEnd(tokens: NoteToken[], i: number, isHead: (k: number) => boolean): number {
  let end = i + 1;
  let listed = false;
  const joins = (k: number) =>
    ["i", "oraz", "and"].includes(lowerAt(tokens, k)) || tokens[k]?.punct === "&";
  const also = (k: number) => lowerAt(tokens, k) === "a" && lowerAt(tokens, k + 1) === "także";
  for (;;) {
    const comma = tokens[end]?.punct === ",";
    let skip: number;
    if (joins(end)) skip = 1;
    else if (also(end)) skip = 2;
    else if (comma && also(end + 1)) skip = 3;
    // The last comma of "X, Y, and Z"; "X, and Y" may start a new clause.
    else if (comma && listed && joins(end + 1)) skip = 2;
    else if (comma) skip = 1;
    else return end;
    if (end + skip >= tokens.length || !isHead(end + skip)) return end;
    listed ||= comma && skip === 1;
    end += skip + 1;
  }
}

const PL_SUBORDINATORS = new Set(
  words(
    "że który która które którzy którego żeby aby by bo ponieważ gdy kiedy jak jeśli czy co " +
      "gdzie choć chociaż zanim dopóki",
  ),
);

/** Rewrites the verb at `v` as impersonal. */
function setImpersonal(tokens: NoteToken[], v: number, impersonal: string): void {
  tokens[v]!.word = impersonal;
  const next = lowerAt(tokens, v + 1);
  if (next === "czy" || next === "że") tokens.splice(v + 1, 0, noteToken(false, { punct: "," }));
}

/** "i zaproponował" after an impersonalised verb shares its removed subject. */
function impersonaliseCoordinated(tokens: NoteToken[], from: number, form: number): void {
  const isConnector = (t: NoteToken) =>
    t.punct === "," || ["i", "oraz", "a", "ale"].includes(t.word.toLowerCase());
  let k = from;
  while (k < tokens.length) {
    const t = tokens[k]!;
    const word = t.word.toLowerCase();
    if (PL_SUBORDINATORS.has(word) || t.mention === NOM || isLiteralTeam(t)) return;
    if (isConnector(t) || word === "natomiast") {
      let v = k + 1;
      while (
        v < tokens.length &&
        (isConnector(tokens[v]!) ||
          lowerAt(tokens, v) === "się" ||
          PL_ADVERBS.has(lowerAt(tokens, v)))
      ) {
        v += 1;
      }
      const verb = PL_FORMS.get(lowerAt(tokens, v));
      if (verb && verb.form === form) {
        setImpersonal(tokens, v, verb.impersonal);
        k = v + 1;
        continue;
      }
    }
    // Another past tense means another subject may have appeared.
    if (word.length > 3 && /(?:ł|ła|li|ły)$/.test(word) && !PL_FORMS.has(word)) return;
    k += 1;
  }
}

/**
 * Whether the mention at `k` belongs to the group of the mention of `first` tag and case `c`. A
 * name in another case, or an uninflected one that goes on as its own clause, does not.
 */
function sameGroup(tokens: NoteToken[], k: number, first: number, c: number): boolean {
  const tag = tokens[k]!.mention;
  if (tag === null) return false;
  if (first !== NOM) return tag !== NOM && effectiveCase(tokens, k, tag) === c;
  const next = tokens[k + 1];
  return tag === NOM && (c === NOM || !next || next.punct !== "");
}

const NOT_A_SUBJECT = new Set(
  words("po w we na przed od do dla z ze o przy podczas dzięki według"),
);

/** Whether the group at `i` is only a part of a subject, as in "Klient i Anna". */
function hasCosubject(tokens: NoteToken[], i: number): boolean {
  const joint = tokens[i - 1];
  if (!joint || !(joint.punct === "," || ["i", "oraz"].includes(joint.word.toLowerCase()))) {
    return false;
  }
  let start = i - 1;
  while (
    start > 0 &&
    !tokens[start - 1]!.punct &&
    !["a", "ale", "natomiast", "że"].includes(lowerAt(tokens, start - 1))
  ) {
    start -= 1;
  }
  const segment = tokens.slice(start, i - 1).map((t) => t.word.toLowerCase());
  const first = segment[0];
  if (first === undefined) return false;
  const hasVerb = segment.some(
    (w) =>
      PL_FORMS.has(w) || IMPERSONALS.has(w) || w === "się" || /(?:ał|ił|ył|ął|ła|li|ły)$/.test(w),
  );
  return !hasVerb && !NOT_A_SUBJECT.has(first) && !PL_ADVERBS.has(first);
}

/** Turns "Name(s) [adverb] verb" into the impersonal form. */
function impersonaliseSubjects(tokens: NoteToken[]): void {
  let i = 0;
  while (i < tokens.length) {
    const isHead = (k: number) => {
      const t = tokens[k]!;
      return t.mention === null ? isLiteralTeam(t) : effectiveCase(tokens, k, t.mention) === NOM;
    };
    const starts =
      isHead(i) &&
      !["na", "w"].includes(lowerAt(tokens, i - 1)) &&
      (!isLiteralTeam(tokens[i]!) || atClauseStart(tokens, i));
    if (!starts) {
      i += 1;
      continue;
    }
    const end = groupEnd(tokens, i, isHead);
    let v = end;
    while (lowerAt(tokens, v) === "się" || PL_ADVERBS.has(lowerAt(tokens, v))) v += 1;
    const verb = PL_FORMS.get(lowerAt(tokens, v));
    if (!verb) {
      i = end;
      continue;
    }
    // A plural verb after one person means somebody else is a subject too.
    if ((end === i + 1 && verb.form >= 2) || hasCosubject(tokens, i)) {
      i = end;
      continue;
    }
    setImpersonal(tokens, v, verb.impersonal);
    // "Adam się zgodził" reads "zgodzono się".
    const middle = tokens.slice(end, v);
    const at = middle.findIndex((t) => t.word.toLowerCase() === "się");
    const reflexive = at >= 0 ? middle.splice(at, 1)[0] : undefined;
    const space = tokens[i]!.space;
    let verbAt = i + middle.length;
    tokens.splice(i, v - i, ...middle);
    tokens[i]!.space = space;
    if (reflexive) {
      tokens.splice(verbAt + 1, 0, { ...reflexive, space: true });
      verbAt += 1;
    }
    impersonaliseCoordinated(tokens, verbAt + 1, verb.form);
    i = verbAt + 1;
  }
}

const ACTIONS = new Set(
  words(
    "zaplanowano przygotowano przeprowadzono opracowano wykonano omówiono sprawdzono " +
      "przetestowano zamontowano zbudowano",
  ),
);
/** With these the companion carries the meaning. */
const NEEDS_COMPANION = words(
  "spotka rozmow rozmów kontakt konsult współprac umow umów wywiad porozumie negocj porówn",
);
const COMPANION_FOLLOWERS = new Set(words("około w we na do przed po o"));

/** Drops "z <name>" after an action that does not need to say with whom it was done. */
function dropCompanions(tokens: NoteToken[]): void {
  let i = 1;
  while (i < tokens.length) {
    const c = tokens[i]!.mention;
    const prep = lowerAt(tokens, i - 1);
    if (c === null || (prep !== "z" && prep !== "ze") || (c !== NOM && c !== INST)) {
      i += 1;
      continue;
    }
    const end = groupEnd(tokens, i, (k) => sameGroup(tokens, k, c, INST));
    const before = tokens.slice(0, i).map((t) => t.word.toLowerCase());
    // The action has to stand in the same clause as the companion.
    let action = false;
    for (let k = i - 2; k >= 0; k -= 1) {
      const t = tokens[k]!;
      if (t.punct) break;
      if (["a", "ale", "natomiast", "że", "i", "oraz"].includes(before[k]!)) break;
      action ||= ACTIONS.has(before[k]!);
    }
    const needed = before.some((w) => NEEDS_COMPANION.some((n) => w.startsWith(n)));
    const next = tokens[end];
    const followed =
      !next ||
      /^[.,;!?…]$/.test(next.punct) ||
      /^\d/.test(next.word) ||
      COMPANION_FOLLOWERS.has(next.word.toLowerCase());
    if (!action || needed || !followed) {
      i = end;
      continue;
    }
    let start = i - 1;
    if (start > 0 && ["razem", "wraz", "wspólnie"].includes(lowerAt(tokens, start - 1))) {
      start -= 1;
    }
    tokens.splice(start, end - start);
    i = Math.max(start, 1);
  }
}

/** The team label once per sentence, "someone" after that, one label for a group. */
function labelMentions(tokens: NoteToken[], lang: Draft["language"]): void {
  const pl = lang === "pl";
  let hasTeam = pl
    ? tokens.some((_, i) => /^(?:zespoł|zespół$|zespole$)/.test(lowerAt(tokens, i)))
    : tokens.some((_, i) => lowerAt(tokens, i) === "the" && lowerAt(tokens, i + 1) === "team");
  for (let i = 0; i < tokens.length; i += 1) {
    const t = tokens[i]!;
    const literal = pl && isLiteralTeam(t) && atClauseStart(tokens, i);
    if (t.mention === null && !literal) continue;
    const c = t.mention === null ? NOM : effectiveCase(tokens, i, t.mention);
    const first = t.mention ?? NOM;
    const end = groupEnd(tokens, i, (k) => {
      if (tokens[k]!.mention === null) return pl && c === NOM && isLiteralTeam(tokens[k]!);
      return !pl || sameGroup(tokens, k, first, c);
    });
    // A literal "zespół" on its own stays as written.
    if (literal && end === i + 1) continue;
    const useTeam = literal || !hasTeam;
    t.word = pl ? (useTeam ? PL_TEAM : PL_SOMEONE)[c]! : useTeam ? "the team" : "someone";
    t.mention = null;
    hasTeam = true;
    tokens.splice(i + 1, end - i - 1);
  }
}

const renderTokens = (tokens: NoteToken[]) =>
  tokens
    .map((t, i) => {
      const text = t.mention === null ? t.word || t.punct : mentionChar(t.mention);
      return t.space && i > 0 ? ` ${text}` : text;
    })
    .join("");

const capitaliseFirst = (s: string) => (s ? s[0]!.toUpperCase() + s.slice(1) : s);

const ENGLISH_PREFIXES = [
  "the team: ",
  "the team said that ",
  "the team said ",
  "the team mentioned that ",
  "the team noted that ",
  "the team proposed to ",
  "the team proposed that ",
  "the team suggested that ",
  "the team suggested ",
  "the team decided to ",
  "the team decided that ",
];

function neutralizeLine(line: string, lang: Draft["language"]): string {
  const tokens = tokenizeLine(line);
  // A "Name:" or "zespół:" label at the start of the line says only who spoke.
  let labelled = false;
  while (
    tokens.length > 1 &&
    tokens[1]!.punct === ":" &&
    (tokens[0]!.mention !== null || isLiteralTeam(tokens[0]!))
  ) {
    tokens.splice(0, 2);
    labelled = true;
  }
  const out = splitSentences(tokens)
    .map((sentence, n) => {
      const original = renderTokens(sentence.slice(0, 1));
      if (lang === "pl") {
        impersonaliseSubjects(sentence);
        dropCompanions(sentence);
      }
      labelMentions(sentence, lang);
      const text = renderTokens(sentence);
      const changed =
        (n === 0 && labelled) ||
        renderTokens(sentence.slice(0, 1)) !== original ||
        (lang === "pl" && text.startsWith("zespół "));
      return changed ? capitaliseFirst(text) : text;
    })
    .filter(Boolean)
    .join(" ");
  if (lang === "pl") return out;
  const lower = out.toLowerCase();
  const prefix = ENGLISH_PREFIXES.find((p) => lower.startsWith(p));
  return prefix ? capitaliseFirst(out.slice(prefix.length).trim()) : out;
}

function isAmbiguousName(name: string): boolean {
  const trimmed = name.trim();
  return !/\s/.test(trimmed) && AMBIGUOUS_FIRST_NAMES.has(trimmed.toLowerCase());
}

function neutralizeMockText(text: string, names: string[], lang: Draft["language"]): string {
  const mention = mentionChar(NOM);
  let out = text
    .trim()
    .replace(/\b(?:[a-zA-Z0-9_-]{1,32}:)?(?:speaker|m[oó]wca)[ _-]\d+\b/gi, mention);
  for (const name of names) {
    if (!name.trim()) continue;
    const bare = `(?<![\\p{L}\\p{N}_])${escapeRegExp(name)}(?![\\p{L}\\p{N}_])`;
    if (isAmbiguousName(name)) {
      // A word that is also a name ("May", "Will", "Jan") is replaced only as a capitalised
      // speaker label (`May:` or `Will said ...`), never in running prose.
      const upper = name.trim()[0]!.toUpperCase() + name.trim().slice(1).toLowerCase();
      const labelled = new RegExp(
        `(?<![\\p{L}\\p{N}_])${escapeRegExp(upper)}(?![\\p{L}\\p{N}_])`,
        "gu",
      );
      out = out.replace(labelled, (found, at: number, all: string) =>
        isSpeakerContext(all.slice(at + found.length)) ? mention : found,
      );
      continue;
    }
    out = out.replace(new RegExp(bare, "giu"), mention);
  }
  if (lang === "pl") out = replaceInflectedNames(out, names);
  return out
    .split("\n")
    .map((line) => neutralizeLine(line.trim().replace(/\s+/g, " "), lang))
    .join("\n")
    .trim();
}

/** Whether what follows an ambiguous name shows that it names a speaker. */
function isSpeakerContext(after: string): boolean {
  if (after.startsWith(":")) return true;
  if (!after.startsWith(" ")) return false;
  if (new RegExp(`^\\s(?:${SPEAKER_VERBS})(?![\\p{L}\\p{N}_])`, "u").test(after)) return true;
  // Only plain words may lead to the verb: punctuation, digits and line breaks end the search.
  for (const chunk of after.slice(1).split(" ")) {
    const word = /^\p{L}*/u.exec(chunk)![0];
    const lower = word.toLowerCase();
    if (PL_FORMS.has(lower)) return true;
    if (word !== chunk || !(lower === "się" || PL_ADVERBS.has(lower))) return false;
  }
  return false;
}

/** Render a localized neutral summary Markdown (no speaker attribution) for the mock backend. */
export function renderNeutralSummary(draft: Draft, people: readonly Person[]): string {
  const lang = draft.language;
  const labels =
    lang === "pl"
      ? {
          fallbackTitle: "Podsumowanie spotkania",
          date: "Data",
          summary: "Podsumowanie",
          decisions: "Decyzje",
          topics: "Tematy",
        }
      : {
          fallbackTitle: "Meeting Summary",
          date: "Date",
          summary: "Summary",
          decisions: "Decisions",
          topics: "Topics",
        };
  const nameSet = new Set<string>();
  for (const p of people) {
    const trimmed = p.name.trim();
    if (!trimmed) continue;
    nameSet.add(trimmed);
    const first = trimmed.split(/\s+/)[0];
    if (first && first.length >= 3 && first !== trimmed) nameSet.add(first);
  }
  const names = [...nameSet].sort((a, b) => b.length - a.length || a.localeCompare(b));
  const title = neutralizeMockText(draft.cycle || "", names, lang) || labels.fallbackTitle;
  let out = `# ${title}\n\n- **${labels.date}:** ${draft.date}\n`;
  const summary = neutralizeMockText(draft.summary, names, lang);
  if (summary) out += `\n## ${labels.summary}\n\n${summary}\n`;
  const decisions = draft.items
    .filter((i) => i.type === "decision")
    .map((i) => neutralizeMockText(i.text, names, lang).replace(/\s*\n\s*/g, " "))
    .filter(Boolean);
  if (decisions.length > 0) {
    out += `\n## ${labels.decisions}\n\n${decisions.map((d) => `- ${d}`).join("\n")}\n`;
  }
  let topics = draft.items
    .filter((i) => i.type === "topic")
    .map((i) => neutralizeMockText(i.text, names, lang).replace(/\s*\n\s*/g, " "))
    .filter(Boolean);
  if (topics.length === 0) {
    topics = draft.sections
      .map((s) => {
        const t = neutralizeMockText(s.title, names, lang);
        const d = neutralizeMockText(s.description, names, lang);
        return t && d ? `${t}: ${d}` : t || d;
      })
      .filter(Boolean);
  }
  if (topics.length > 0) {
    out += `\n## ${labels.topics}\n\n${topics.map((t) => `- ${t}`).join("\n")}\n`;
  }
  return out;
}
