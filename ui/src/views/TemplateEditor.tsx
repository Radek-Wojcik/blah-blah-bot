import { useEffect, useId, useMemo, useRef, useState } from "react";
import { useBackend } from "../backend-context";
import { HelpPopover } from "../components/HelpPopover";
import { IDENTIFIER, emptyTemplate, issueText, templateDirty } from "../cycles";
import { errorMessage } from "../hooks";
import type { TemplateCheck, TemplateDto, TemplateSection, TemplateSummary } from "../ipc/types";

const DEFAULT_PLACEHOLDERS = [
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

const PLACEHOLDER_INFO: Record<string, string> = {
  title: "Meeting title",
  date: "Meeting date (YYYY-MM-DD)",
  participants: "Comma-separated attendee names",
  summary: "Short plain-text summary",
  summary_section: "Summary with heading",
  sections: "All extracted sections",
  "section:<id>": "One custom section by its Id",
  tasks: "Action items list",
  decisions: "Key decisions list",
  topics: "Discussed topics list",
  notes: "General meeting notes",
  ideas: "Ideas and proposals",
  budgets: "Budget and cost items",
  transcript_link: "Link to the full transcript",
  report_link: "Link to the published report",
};

const SAMPLE_VALUES: Record<string, string> = {
  title: "Weekly Product Sync",
  date: "2026-04-15",
  participants: "Alice, Bob, Charlie",
  summary: "Agreed on Q2 launch scope and unblocked the API migration.",
  summary_section: "## Summary\nAgreed on Q2 launch scope and unblocked the API migration.",
  tasks:
    "- [ ] **Alice** — Finalize API migration plan (due 2026-04-18)\n- [ ] **Bob** — Share staging benchmarks",
  decisions: "- Ship v2 endpoints behind a feature flag before general rollout.",
  topics: "- API migration timeline\n- Staging performance benchmarks",
  notes: "- Staging environment was upgraded to the latest database version.",
  ideas: "- Add automated latency alerts to the release checklist.",
  budgets: "- Cloud hosting budget remains within the $400/month cap.",
  transcript_link: "[Transcript](2026-04-15-weekly-sync.transcript.md)",
  report_link:
    "[Full report](https://github.com/org/repo/blob/main/meetings/2026-04-15-weekly-sync.md)",
};

function renderSampleSection(section: TemplateSection): string {
  const heading = section.title.trim() || section.id.trim() || "Untitled section";
  const detail = section.description.trim()
    ? `Sample item (${section.description.trim()})`
    : "Sample item extracted from the meeting.";
  return `## ${heading}\n- ${detail}`;
}

/**
 * Renders a live preview of the template body with realistic sample meeting data,
 * including any custom front-matter sections defined in the editor.
 */
export function renderTemplatePreview(template: TemplateDto): string {
  const body = template.body;
  if (body.trim() === "") return "(Empty template body — add text or click a placeholder above.)";

  const leftBraceToken = "\u0000LBRACE\u0000";
  const rightBraceToken = "\u0000RBRACE\u0000";
  const escaped = body.replaceAll("{{", leftBraceToken).replaceAll("}}", rightBraceToken);

  const sectionMap = new Map<string, TemplateSection>();
  for (const s of template.sections) {
    const id = s.id.trim();
    if (id !== "") sectionMap.set(id, s);
  }

  const renderedSections =
    template.sections.length > 0
      ? template.sections.map(renderSampleSection).join("\n\n")
      : `## Decisions\n${SAMPLE_VALUES.decisions}\n\n## Tasks\n${SAMPLE_VALUES.tasks}`;

  const substituted = escaped.replace(/\{([^{}]+)\}/g, (full, rawKey: string) => {
    const key = rawKey.trim();
    if (key === "sections") return renderedSections;
    if (key.startsWith("section:")) {
      const id = key.slice("section:".length).trim();
      const found = sectionMap.get(id);
      if (found) return renderSampleSection(found);
      if (id === "<id>" || id === "") {
        return "## Custom section\n- Sample item extracted for this section.";
      }
      return `## ${id}\n- Sample item extracted for ${id}.`;
    }
    if (Object.prototype.hasOwnProperty.call(SAMPLE_VALUES, key)) {
      return SAMPLE_VALUES[key];
    }
    return full;
  });

  return substituted.replaceAll(leftBraceToken, "{").replaceAll(rightBraceToken, "}");
}

/**
 * Templates of one cycle: pick or create one, edit the front matter sections and the body.
 * The text is checked while typing (`validateTemplate`), so an unknown placeholder is shown
 * before saving, and Save stays disabled until the template is valid and changed.
 */
export function TemplateEditor(props: {
  cycleId: string;
  templates: TemplateSummary[];
  /** Called after a template was saved, so the list and the cycle's issues are read again. */
  onChanged: () => void;
}) {
  const { cycleId, templates, onChanged } = props;
  const backend = useBackend();
  // `saved` is what the cycle holds (null for a template that was never saved).
  const [saved, setSaved] = useState<TemplateDto | null>(null);
  const [edited, setEdited] = useState<TemplateDto | null>(null);
  const [check, setCheck] = useState<{ key: string; result: TemplateCheck } | null>(null);
  const [newName, setNewName] = useState("");
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const bodyInputId = useId();
  const bodyRef = useRef<HTMLTextAreaElement | null>(null);

  const open = (name: string) => {
    setError(null);
    setMessage(null);
    backend
      .getTemplate(cycleId, name)
      .then((t) => {
        setSaved(t);
        setEdited(structuredClone(t));
        setCheck(null);
      })
      .catch((e) => setError(errorMessage(e)));
  };

  // Live validation, a moment after the last keystroke.
  const key = edited ? JSON.stringify(edited) : null;
  useEffect(() => {
    if (edited === null || key === null) return;
    let cancelled = false;
    const timer = setTimeout(() => {
      backend
        .validateTemplate(edited)
        .then((result) => !cancelled && setCheck({ key, result }))
        .catch((e) => !cancelled && setError(errorMessage(e)));
    }, 150);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
    // `key` stands for the content of `edited`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend, key]);

  const create = () => {
    const name = newName.trim();
    if (!IDENTIFIER.test(name)) return;
    if (templates.some((t) => t.name === name)) {
      setError(`A template named ${name} already exists.`);
      return;
    }
    setError(null);
    setMessage(null);
    setSaved(null);
    setEdited(emptyTemplate(name));
    setCheck(null);
    setNewName("");
  };

  const save = () => {
    if (!edited) return;
    setError(null);
    backend
      .saveTemplate(cycleId, edited)
      .then((r) => {
        setCheck({ key: JSON.stringify(edited), result: r });
        if (r.saved) {
          setSaved(structuredClone(edited));
          setMessage("Template saved");
          onChanged();
        }
      })
      .catch((e) => setError(errorMessage(e)));
  };

  const setSection = (i: number, p: Partial<TemplateSection>) =>
    edited &&
    setEdited({
      ...edited,
      sections: edited.sections.map((s, j) => (j === i ? { ...s, ...p } : s)),
    });

  const insertPlaceholder = (token: string) => {
    if (!edited) return;
    const snippet = `{${token}}`;
    const el = bodyRef.current;
    setMessage(null);
    if (el && typeof el.selectionStart === "number" && typeof el.selectionEnd === "number") {
      const start = el.selectionStart;
      const end = el.selectionEnd;
      const nextBody = edited.body.slice(0, start) + snippet + edited.body.slice(end);
      setEdited({ ...edited, body: nextBody });
      const cursor = start + snippet.length;
      requestAnimationFrame(() => {
        el.focus();
        el.setSelectionRange(cursor, cursor);
      });
    } else {
      const sep = edited.body.length > 0 && !edited.body.endsWith("\n") ? " " : "";
      setEdited({ ...edited, body: `${edited.body}${sep}${snippet}` });
    }
  };

  const current = check && check.key === key ? check.result : null;
  const dirty = edited !== null && templateDirty(saved, edited);
  const nameProblem =
    newName.trim() !== "" && !IDENTIFIER.test(newName.trim())
      ? "Use letters, digits, - and _ (no spaces or dots)."
      : null;

  const availablePlaceholders = useMemo(() => {
    const base = current?.placeholders ?? check?.result.placeholders ?? DEFAULT_PLACEHOLDERS;
    const customSectionTokens = (edited?.sections ?? [])
      .map((s) => s.id.trim())
      .filter((id) => id !== "" && IDENTIFIER.test(id))
      .map((id) => `section:${id}`);
    const seen = new Set<string>();
    const combined: string[] = [];
    for (const p of [...base, ...customSectionTokens]) {
      if (p === "section:<id>" && customSectionTokens.length > 0) continue;
      if (!seen.has(p)) {
        seen.add(p);
        combined.push(p);
      }
    }
    return combined;
  }, [current, check, edited?.sections]);

  const previewText = useMemo(() => (edited ? renderTemplatePreview(edited) : ""), [edited]);

  return (
    <div className="templates">
      <ul className="template-list" aria-label="Templates">
        {templates.map((t) => (
          <li key={t.name}>
            <button
              className={
                edited?.name === t.name ? "btn btn-small btn-stop" : "btn btn-small btn-ghost"
              }
              aria-pressed={edited?.name === t.name}
              onClick={() => open(t.name)}
            >
              {t.name}
              {t.sections.length > 0 && ` · ${t.sections.length} sections`}
            </button>
          </li>
        ))}
      </ul>
      <div className="template-new">
        <label>
          New template name
          <input
            value={newName}
            placeholder="weekly"
            onChange={(e) => setNewName(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                create();
              }
            }}
          />
          <small>
            Short unique identifier (letters, digits, <code>-</code> or <code>_</code>). Example:{" "}
            <code>weekly</code> or <code>standup</code>.
          </small>
        </label>
        <button
          className="btn btn-small"
          type="button"
          disabled={newName.trim() === "" || nameProblem !== null}
          onClick={create}
        >
          New template
        </button>
        {nameProblem && <small className="field-issue">{nameProblem}</small>}
      </div>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}

      {edited && (
        <div className="template-edit" role="group" aria-label={`Template ${edited.name}`}>
          <div className="field-label-row template-heading-row">
            <h4 className="field-head">
              {edited.name}
              {saved === null && <span className="badge badge-job-queued">Not saved yet</span>}
            </h4>
            <HelpPopover
              title="Template editor"
              recommended="Add 1–3 custom sections if you want extra headings, then arrange placeholders like {summary_section} and {sections} in the body."
            >
              <p>
                A template controls how meeting reports or Discord summaries are structured in
                Markdown.
              </p>
              <p>
                Define optional custom <strong>Sections</strong> for the AI to fill, then place
                their placeholders inside the <strong>Body</strong>.
              </p>
            </HelpPopover>
          </div>
          <div className="field-label-row template-heading-row">
            <h5 className="field-head">Sections (front matter)</h5>
            <HelpPopover
              title="Template sections"
              recommended="Leave empty for the default report structure, or add focused sections like blockers or risks."
            >
              <p>
                <strong>Id:</strong> Short key (letters, digits, <code>-</code>, <code>_</code>)
                used in <code>{"{section:<id>}"}</code>.
              </p>
              <p>
                <strong>Title:</strong> Heading shown in the generated report (e.g. Blockers).
              </p>
              <p>
                <strong>What belongs in it:</strong> Short instruction telling the AI what to
                extract into this section.
              </p>
            </HelpPopover>
          </div>
          <p className="section-hint">
            Optional custom sections extracted from the meeting. Place them in the body with{" "}
            <code>{"{sections}"}</code> or <code>{"{section:<id>}"}</code>.
          </p>
          <ul className="rows" aria-label="Template sections">
            {edited.sections.map((s, i) => (
              <li key={i} className="row-grid">
                <label>
                  Id
                  <input
                    aria-label={`Section ${i + 1} id`}
                    placeholder="blockers"
                    value={s.id}
                    onChange={(e) => setSection(i, { id: e.target.value })}
                  />
                  <small>
                    Short key used in <code>{"{section:<id>}"}</code>. Example:{" "}
                    <code>blockers</code>
                  </small>
                </label>
                <label>
                  Title
                  <input
                    aria-label={`Section ${i + 1} title`}
                    placeholder="Blockers"
                    value={s.title}
                    onChange={(e) => setSection(i, { title: e.target.value })}
                  />
                  <small>Heading shown in the generated report. Example: Blockers</small>
                </label>
                <label>
                  What belongs in it
                  <input
                    aria-label={`Section ${i + 1} description`}
                    placeholder="Issues slowing down delivery and who can unblock them"
                    value={s.description}
                    onChange={(e) => setSection(i, { description: e.target.value })}
                  />
                  <small>
                    Instruction for the AI on what to extract. Example: Delays and who can unblock
                    them
                  </small>
                </label>
                <button
                  className="btn btn-small btn-ghost row-remove"
                  type="button"
                  aria-label={`Remove section ${i + 1}`}
                  onClick={() =>
                    setEdited({ ...edited, sections: edited.sections.filter((_, j) => j !== i) })
                  }
                >
                  Remove
                </button>
              </li>
            ))}
          </ul>
          <div className="template-actions-row">
            <button
              className="btn btn-small"
              type="button"
              onClick={() =>
                setEdited({
                  ...edited,
                  sections: [...edited.sections, { id: "", title: "", description: "" }],
                })
              }
            >
              Add section
            </button>
          </div>
          <div className="body-field">
            <div className="field-label-row">
              <label htmlFor={bodyInputId}>Body</label>
              <HelpPopover
                title="Template body"
                recommended="Keep {title}, {date}, {summary_section}, and {sections} so all generated notes appear."
              >
                <p>
                  Write the Markdown layout of the report or Discord message. Words in braces like{" "}
                  <code>{"{summary_section}"}</code> or <code>{"{tasks}"}</code> are replaced with
                  extracted meeting data.
                </p>
                <p>
                  Click any placeholder button below to insert it at the cursor. Use{" "}
                  <code>{"{{"}</code> and <code>{"}}"}</code> for literal braces.
                </p>
              </HelpPopover>
            </div>
            <p className="section-hint">
              Markdown layout of the report using placeholders in braces. Example:{" "}
              <code>{"# {title} ({date})"}</code> followed by <code>{"{summary_section}"}</code> and{" "}
              <code>{"{sections}"}</code>.
            </p>
            <div className="template-placeholders-box" aria-label="Available placeholders">
              <span className="field-label">Available placeholders (click to insert)</span>
              <div className="template-placeholder-list">
                {availablePlaceholders.map((p) => {
                  const info =
                    PLACEHOLDER_INFO[p] ??
                    (p.startsWith("section:")
                      ? `Custom section "${p.slice("section:".length)}"`
                      : "Template placeholder");
                  return (
                    <button
                      key={p}
                      type="button"
                      className="btn btn-small btn-ghost template-placeholder-btn"
                      title={info}
                      aria-label={`Insert {${p}} (${info})`}
                      onClick={() => insertPlaceholder(p)}
                    >
                      <code>{`{${p}}`}</code>
                    </button>
                  );
                })}
              </div>
              <small>
                Click any placeholder to insert it into the body. Write <code>{"{{"}</code> and{" "}
                <code>{"}}"}</code> for literal braces.
              </small>
            </div>
            <textarea
              ref={bodyRef}
              id={bodyInputId}
              aria-label="Template body"
              className="code"
              rows={12}
              spellCheck={false}
              placeholder={
                "# {title}\n\n{date} · {participants}\n\n{summary_section}\n\n{sections}"
              }
              value={edited.body}
              onChange={(e) => {
                setMessage(null);
                setEdited({ ...edited, body: e.target.value });
              }}
            />
          </div>
          <section className="template-preview" aria-label="Live preview">
            <h5 className="field-head">Live preview (sample data)</h5>
            <pre className="template-preview-body">{previewText}</pre>
          </section>
          {current && current.issues.length > 0 && (
            <div className="issues" role="alert" aria-label="Template problems">
              <ul>
                {current.issues.map((i, n) => (
                  <li key={n}>{issueText(i)}</li>
                ))}
              </ul>
            </div>
          )}
          {current?.valid && <p className="valid-note">The template is valid.</p>}
          <div className="actions">
            {message && <span role="status">{message}</span>}
            <button
              className="btn btn-record"
              disabled={!dirty || current === null || !current.valid}
              onClick={save}
            >
              Save template
            </button>
          </div>
        </div>
      )}
    </div>
  );
}
