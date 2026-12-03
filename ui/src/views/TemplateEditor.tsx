import { useEffect, useId, useState } from "react";
import { useBackend } from "../backend-context";
import { HelpPopover } from "../components/HelpPopover";
import { IDENTIFIER, emptyTemplate, issueText, templateDirty } from "../cycles";
import { errorMessage } from "../hooks";
import type { TemplateCheck, TemplateDto, TemplateSection, TemplateSummary } from "../ipc/types";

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

  const current = check && check.key === key ? check.result : null;
  const dirty = edited !== null && templateDirty(saved, edited);
  const nameProblem =
    newName.trim() !== "" && !IDENTIFIER.test(newName.trim())
      ? "Use letters, digits, - and _ (no spaces or dots)."
      : null;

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
          <div className="field-label-row">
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
          <div className="field-label-row">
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
                </label>
                <label>
                  Title
                  <input
                    aria-label={`Section ${i + 1} title`}
                    placeholder="Blockers"
                    value={s.title}
                    onChange={(e) => setSection(i, { title: e.target.value })}
                  />
                </label>
                <label>
                  What belongs in it
                  <input
                    aria-label={`Section ${i + 1} description`}
                    placeholder="Issues slowing down delivery and who can unblock them"
                    value={s.description}
                    onChange={(e) => setSection(i, { description: e.target.value })}
                  />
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
                  Open <strong>Placeholders</strong> below for the full list. Use{" "}
                  <code>{"{{"}</code> and <code>{"}}"}</code> for literal braces.
                </p>
              </HelpPopover>
            </div>
            <p className="section-hint">
              Markdown layout using placeholders such as <code>{"{title}"}</code>,{" "}
              <code>{"{summary_section}"}</code>, <code>{"{sections}"}</code>, and{" "}
              <code>{"{tasks}"}</code>.
            </p>
            <textarea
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
          <details className="placeholders">
            <summary>Placeholders</summary>
            <p className="section-hint">
              {(
                current?.placeholders ??
                check?.result.placeholders ?? [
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
                ]
              ).map((p) => (
                <code key={p}>{`{${p}}`} </code>
              ))}
              Write {"{{"} and {"}}"} for a literal brace.
            </p>
          </details>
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
