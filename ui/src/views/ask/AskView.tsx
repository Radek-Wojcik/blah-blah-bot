import { useEffect, useRef, useState } from "react";
import { useBackend } from "../../backend-context";
import { errorMessage } from "../../hooks";
import type { Unsubscribe } from "../../ipc/backend";
import type {
  KnowledgeAnswer,
  KnowledgeAskEvent,
  KnowledgeErrorCode,
  KnowledgeMark,
  KnowledgePassage,
} from "../../ipc/types";
import "./ask.css";

const FAILURES: Record<KnowledgeErrorCode, { title: string; text: string }> = {
  gpu_busy: {
    title: "Graphics card busy",
    text: "Another task is using the graphics card, so no answer was written. Ask again when it has finished.",
  },
  index_busy: {
    title: "Knowledge base busy",
    text: "The knowledge base is being updated. Ask again in a moment.",
  },
  no_knowledge_base: {
    title: "No knowledge base",
    text: "Add folders or files on the Knowledge screen and scan them first.",
  },
  model_missing: {
    title: "Model missing",
    text: "A model needed to answer is not downloaded. Check the search model on the Knowledge screen and the report model in Settings.",
  },
  environment_not_ready: {
    title: "Environment not ready",
    text: "The processing environment has to be updated before you can ask.",
  },
  llm_not_local: {
    title: "Local model required",
    text: "Questions are answered only by a model on this computer. Change the model in Settings.",
  },
  newer_database: {
    title: "Newer knowledge base",
    text: "This knowledge base was made by a newer version of the application. Update the application.",
  },
  timeout: {
    title: "No answer in time",
    text: "Writing the answer took too long. Ask again.",
  },
  bad_request: {
    title: "Question not accepted",
    text: "The question could not be processed. Try to word it differently.",
  },
  internal: { title: "Something went wrong", text: "The question could not be answered." },
};

const MARKS: Record<KnowledgeMark, { label: string; icon: string }> = {
  // Icon paths on a 16 x 16 grid: a check mark, a globe and a warning triangle.
  project: { label: "From your project", icon: "M2 8.5 6 12.5 14 3.5" },
  general: {
    label: "General knowledge",
    icon: "M8 1.5a6.5 6.5 0 1 0 0 13 6.5 6.5 0 1 0 0-13M1.5 8h13M8 1.5c-4 4-4 9 0 13 4-4 4-9 0-13",
  },
  not_in_files: { label: "Not in your files", icon: "M8 2 15 14H1ZM8 6.5v3.5M8 11.5v1" },
};

const KINDS: Record<KnowledgePassage["kind"], string> = {
  document: "Document",
  meeting: "Meeting",
  task: "Task",
};

type Phase =
  | { name: "idle" | "searching" | "writing" | "done" | "cancelled" }
  | { name: "failed"; title: string; text: string };

/** Questions to the knowledge base of a project, answered with their sources. */
export function AskView({ cycleId }: { cycleId: string }) {
  // A new project starts with an empty screen and drops the question of the previous one.
  return <Ask key={cycleId} cycleId={cycleId} />;
}

// Everything shown from files and the model is a React text node: no HTML, Markdown or links.
function Ask({ cycleId }: { cycleId: string }) {
  const backend = useBackend();
  const [question, setQuestion] = useState("");
  const [phase, setPhase] = useState<Phase>({ name: "idle" });
  const [passages, setPassages] = useState<KnowledgePassage[]>([]);
  const [answer, setAnswer] = useState<KnowledgeAnswer | null>(null);
  /** The question being answered; events of any other one are ignored. */
  const running = useRef<string | null>(null);
  const listening = useRef<Promise<Unsubscribe> | null>(null);

  useEffect(() => {
    const onEvent = (event: KnowledgeAskEvent) => {
      if (event.askId !== running.current) return;
      if (event.stage === "searching") {
        setPhase({ name: "searching" });
      } else if (event.stage === "passages") {
        setPassages(event.passages);
        setPhase({ name: "writing" });
      } else if (event.stage === "answer") {
        running.current = null;
        setAnswer(event.answer);
        setPhase({ name: "done" });
      } else {
        running.current = null;
        setPhase({ name: "failed", ...(FAILURES[event.error] ?? FAILURES.internal) });
      }
    };
    const subscription = backend.onKnowledgeAsk(onEvent);
    subscription.catch(() => {}); // Reported when a question is asked.
    listening.current = subscription;
    return () => {
      if (running.current) void backend.knowledgeCancelAsk(running.current).catch(() => {});
      running.current = null;
      void subscription.then((off) => off()).catch(() => {});
    };
  }, [backend]);

  const busy = phase.name === "searching" || phase.name === "writing";

  const ask = async () => {
    const text = question.trim();
    if (!text || running.current) return;
    const askId = crypto.randomUUID();
    running.current = askId;
    setPassages([]);
    setAnswer(null);
    setPhase({ name: "searching" });
    try {
      await listening.current;
      // Cancelled or left while the subscription was being set up.
      if (running.current !== askId) return;
      await backend.knowledgeAsk(cycleId, askId, text);
    } catch (e) {
      if (running.current !== askId) return;
      running.current = null;
      setPhase({ name: "failed", title: "Could not ask", text: errorMessage(e) });
    }
  };

  const cancel = () => {
    const askId = running.current;
    if (!askId) return;
    running.current = null;
    setPhase({ name: "cancelled" });
    void backend.knowledgeCancelAsk(askId).catch(() => {});
  };

  return (
    <div className="panel">
      <div className="panel-body">
        <h2>Ask</h2>
        <form
          className="ask-form"
          onSubmit={(e) => {
            e.preventDefault();
            void ask();
          }}
        >
          <input
            className="input ask-input"
            type="text"
            aria-label="Question about this project"
            placeholder="Ask about this project"
            value={question}
            onChange={(e) => setQuestion(e.target.value)}
          />
          <button className="btn" type="submit" disabled={busy || !question.trim()}>
            Ask
          </button>
          {busy && (
            <button className="btn btn-ghost" type="button" onClick={cancel}>
              Cancel
            </button>
          )}
        </form>

        <div role="status">
          {phase.name === "searching" && <p className="notice">Searching your files…</p>}
          {phase.name === "writing" && <p className="notice">Writing the answer…</p>}
          {phase.name === "cancelled" && <p className="notice">Cancelled.</p>}
          {phase.name === "failed" && (
            <div className="notice notice-warn">
              <strong>{phase.title}.</strong> {phase.text}
            </div>
          )}
          {answer && <Answer answer={answer} passages={passages} />}
        </div>

        {(passages.length > 0 || phase.name === "writing") && (
          <section aria-label="Passages found">
            <h3>Passages found</h3>
            {passages.length === 0 ? (
              <p className="ask-meta">No passage matches the question.</p>
            ) : (
              <ol className="ask-passages">
                {passages.map((p, i) => (
                  <li key={i}>
                    <p className="ask-meta">
                      {KINDS[p.kind]}: {source(p)}
                      {p.date && `, ${p.date}`}
                    </p>
                    <p className="ask-text">{p.text}</p>
                  </li>
                ))}
              </ol>
            )}
          </section>
        )}
      </div>
    </div>
  );
}

function source(p: KnowledgePassage): string {
  return p.location ? `${p.file}, ${p.location}` : p.file;
}

function Answer({ answer, passages }: { answer: KnowledgeAnswer; passages: KnowledgePassage[] }) {
  const mark = MARKS[answer.mark];
  return (
    <section className={`ask-answer ask-${answer.mark}`} aria-label="Answer">
      <p className="ask-mark">
        <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
          <path d={mark.icon} fill="none" stroke="currentColor" strokeWidth="1.6" />
        </svg>
        {mark.label}
      </p>
      <p className="ask-text">{answer.text}</p>
      {answer.facts.length > 0 && (
        <ul>
          {answer.facts.map((fact, i) => {
            const passage = fact.passage === null ? undefined : passages[fact.passage];
            return (
              <li key={i}>
                <span className="ask-text">{fact.text}</span>
                {passage && <span className="ask-meta"> ({source(passage)})</span>}
              </li>
            );
          })}
        </ul>
      )}
      {answer.note && <p className="ask-text ask-note">{answer.note}</p>}
    </section>
  );
}
