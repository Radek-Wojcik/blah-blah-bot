"""The summary of a project: notes on every file, then one text within a fixed size.

Every fact of the summary is written by the model about one passage and is shown with the file
and place of that passage; a fact without one, or with a number the passage lacks, is dropped.
The final text is put together by code from those facts, so nothing in it lacks a source. When
there are too many, the model only chooses which to keep.

Files of the knowledge folder of the project:

- `brief.md`: the summary (plain text). Written whole, removed when text it was made from
  leaves the index.
- `brief-notes/`: the facts of each file, so that a stopped run continues where it was.
- `brief-state.json`: what `brief.md` was made from.

Nothing else is written: the owner's corrections live in a file of the application.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import sqlite3
from collections.abc import Sequence
from contextlib import suppress
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from .. import llm_client
from . import brief_prompts as prompts
from . import chunk, contracts, db, shared, walk

BRIEF_FILE = "brief.md"
STATE_FILE = "brief-state.json"
NOTES_DIR = "brief-notes"
# Written by the application: which texts of the meetings `brief.md` holds.
MEETINGS_FILE = "brief-meetings.json"

MAX_BRIEF_TOKENS = 6000
# Of those, for the list of documents.
MAX_LIST_TOKENS = 1000
NOTES_TOKENS = 1800
PICK_TOKENS = 800
# Passages of one request; a small request gives closer notes.
MAX_BATCH_TOKENS = 4000
# Of one file; a longer one (a large table) is read at evenly spaced places. Only a file that
# says what the project is is read this far: the others would take most of the time of a run.
MAX_OVERVIEW_PASSAGES = 200
MAX_FILE_PASSAGES = 20
# Facts of one request on any other file; writing them is the slow part of a run.
MAX_FILE_NOTES = 5
MAX_PICK_FACTS = 80
# Failed files in a row after which the model is taken to be broken.
MAX_FAILURES = 3

# Files whose "decisions" are settings or messages of a tool.
_SETTINGS_TYPES = (".json", ".xml", ".ini", ".cfg")
_REPORT_TYPES = (".txt", ".html", ".csv", ".tsv")
_REPORT_WORDS = frozenset(
    ["report", "reports", "rpt", "raport", "log", "logs", "drc", "erc", "output", "warnings"]
)
_WORD = re.compile(r"[A-Z]?[a-z]+|[A-Z]+(?![a-z])")
_THOUSANDS = re.compile(r"(?<=\d)[ \u00a0\u202f](?=\d{3}(?!\d))")
_DIGITS = re.compile(r"\d+")
# An absolute path: of a drive, of a share, of the home folder (replaced by NUL before) or below a
# Unix root that holds folders of users or projects. A folder name may hold spaces before a
# capital or a digit, and up to two more when the path goes on after it, so that
# "C:\logs or use src\main" stays text. The name of a user may hold any two. A backslash may be
# written twice.
_SEPARATOR = r"(?:\\{1,2}|/)"
_CHARS = r"[^\\/:*?\"<>|\n,;()\[\] ]"
_NAME = rf"(?:{_CHARS}| (?=[A-ZĄĆĘŁŃÓŚŹŻ0-9])){{1,80}}"
_GOES_ON = r"(?=[^\\/\n]{0,80}(?:[\\/]|\.\w{1,6}\b))"
_FOLDER = rf"{_NAME}(?: (?={_CHARS}){_NAME}){{0,2}}{_SEPARATOR}{_GOES_ON}|{_NAME}{_SEPARATOR}"
_USER = rf"{_CHARS}{{1,80}}(?: {_CHARS}{{1,80}}){{0,2}}"
_ABSOLUTE_PATH = re.compile(
    r"(?:file:/{2,3})?"
    r"(?:(?<![A-Za-z])[A-Za-z]:(?:\\{1,2}|/)|(?<!\\)\\\\(?=\w)|\x00(?:\\{1,2}|/)"
    r"|(?<![\w.:/~-])/(?=(?:home|Users|Volumes|root|srv|opt|var|tmp|mnt/[^/\s]+"
    r"|media/[^/\s]+/[^/\s]+)/))"
    # The folder of a user, to the next separator or the end of the clause.
    rf"(?:(?i:users|home){_SEPARATOR}{_USER}(?:{_SEPARATOR}|(?=[.!?]*(?:$|[\n,;)\]\"]))))?"
    rf"(?:{_FOLDER})*"
    r"[^\\/:*?\"<>|\s,;()\[\]]*"
)


def tokens(text: str) -> int:
    # Counts more than a model does for ordinary text, so the limits hold.
    return len(chunk.PIECE.findall(text))


@dataclass(frozen=True)
class Document:
    """One file or meeting of the index that may be summarised."""

    file_id: int
    path: str
    date: str | None
    key: str


@dataclass(frozen=True)
class Fact:
    section: str
    text: str
    # File, place and date, as shown after the fact.
    source: str

    def line(self) -> str:
        return f"- {self.text} [{self.source}]"


# ----- what may be summarised --------------------------------------------------------------------


def _last_name(match: re.Match[str]) -> str:
    """What is left of an absolute path: its last name, never the name of a user."""
    found = match.group()
    end = found[len(found.rstrip(".")) :]
    parts = [p for p in re.split(r"[\\/]+", found.rstrip(".")) if p and p != "\0"]
    folded = [p.casefold() for p in parts]
    user = any(root in folded[-2:-1] for root in ("users", "home"))
    if not parts or user or folded[-1] in ("users", "home") or parts[-1].endswith(":"):
        return "a local folder" + end
    return parts[-1] + end


def _without_paths(text: str) -> str:
    """`text` without absolute paths: they tell where the files are and who the user is."""
    home = os.path.expanduser("~").rstrip("\\/")
    if len(home) > 3:
        parts = [re.escape(p) for p in re.split(r"[\\/]", home)]
        text = re.sub(r"[\\/]".join(parts) + r"(?!\w)", "\0", text, flags=re.IGNORECASE)
    text = _ABSOLUTE_PATH.sub(_last_name, text)
    return text.replace("\0", "a local folder")


def _is_tool_output(path: str) -> bool:
    stem, suffix = os.path.splitext(path)
    suffix = suffix.lower()
    if suffix in _SETTINGS_TYPES:
        return True
    return suffix in _REPORT_TYPES and any(
        word.lower() in _REPORT_WORDS for word in _WORD.findall(stem)
    )


def _priority(document: Document) -> tuple[int, int]:
    """README-like files first, the ones nearest to the root of their source before others."""
    return (0, document.path.count("/")) if walk.is_overview(document.path) else (1, 0)


def _passages(conn: sqlite3.Connection, file_id: int) -> list[tuple[str, str]]:
    return conn.execute(
        "SELECT location, text FROM chunks WHERE file_id = ? ORDER BY seq", (file_id,)
    ).fetchall()


def documents(conn: sqlite3.Connection, request: contracts.Request) -> list[Document]:
    """Without "index only" and excluded files, and only the meetings the request allows."""
    sources = {s["id"]: s for s in request["sources"]}
    excluded = {i: walk._excluded_names(s) for i, s in sources.items()}
    allowed = set(request.get("allowed_meetings", []))
    language = request.get("language", "")
    out = []
    rows = conn.execute(
        "SELECT id, source_id, path, kind, meeting_id, date, index_only FROM files"
        " ORDER BY source_id, path"
    ).fetchall()
    for file_id, source_id, path, kind, meeting_id, date, index_only in rows:
        if kind == "document":
            source = sources.get(source_id)
            if not source or source["index_only"] or walk.is_excluded(path, excluded[source_id]):
                continue
        elif meeting_id not in allowed:
            continue
        if index_only:
            continue
        content = [prompts.PROMPT_VERSION, language, source_id, path, date]
        content.append(_passages(conn, file_id))
        key = hashlib.sha256(json.dumps(content).encode("utf-8")).hexdigest()
        out.append(Document(file_id, path, date, key))
    return out


def forget_stale(kb_dir: Path, conn: sqlite3.Connection, request: contracts.Request) -> None:
    """Remove the summary and the notes made from text that may no longer be summarised. Needs
    no model, so a scan can do it while the graphics card is taken."""
    if not (kb_dir / STATE_FILE).is_file() and not (kb_dir / NOTES_DIR).is_dir():
        return
    with db.reading():
        keys = {d.key for d in documents(conn, request)}
    _forget_removed(kb_dir, keys)


# ----- files of the summary ----------------------------------------------------------------------


def _write(path: Path, text: str) -> None:
    """All or nothing."""
    partial = path.with_name(path.name + ".tmp")
    try:
        partial.write_text(text, encoding="utf-8")
        os.replace(partial, path)
    finally:
        partial.unlink(missing_ok=True)


def _state(kb_dir: Path) -> dict[str, Any]:
    with suppress(OSError, ValueError):
        state = json.loads((kb_dir / STATE_FILE).read_text(encoding="utf-8"))
        if isinstance(state, dict) and isinstance(state.get("keys"), list):
            return state
    return {"keys": [], "complete": False}


def _forget_removed(kb_dir: Path, keys: set[str]) -> None:
    """Drop what was made from text that is no longer summarised, before anything else."""
    before = _state(kb_dir)["keys"]
    if not before or not set(before) <= keys:
        (kb_dir / BRIEF_FILE).unlink(missing_ok=True)
        (kb_dir / STATE_FILE).unlink(missing_ok=True)
    (kb_dir / (BRIEF_FILE + ".tmp")).unlink(missing_ok=True)
    notes = kb_dir / NOTES_DIR
    if notes.is_dir():
        for path in notes.iterdir():
            if path.suffix != ".json" or path.stem not in keys:
                path.unlink(missing_ok=True)


def _load_notes(kb_dir: Path, key: str) -> list[Fact] | None:
    try:
        entries = json.loads((kb_dir / NOTES_DIR / f"{key}.json").read_text(encoding="utf-8"))
        return [Fact(**entry) for entry in entries]
    except (OSError, ValueError, TypeError):
        return None


def _save_notes(kb_dir: Path, key: str, facts: list[Fact]) -> None:
    (kb_dir / NOTES_DIR).mkdir(exist_ok=True)
    _write(kb_dir / NOTES_DIR / f"{key}.json", json.dumps([vars(f) for f in facts]))


# ----- notes on one file -------------------------------------------------------------------------


def _numbers(text: str) -> set[str]:
    return set(_DIGITS.findall(_THOUSANDS.sub("", text)))


def _speaks_for_project(path: str) -> bool:
    return walk.is_overview(path) and path.count("/") <= walk.OVERVIEW_DEPTH


def _checked(
    reply: dict[str, Any],
    document: Document,
    passages: Sequence[tuple[str, str]],
    limit: int = prompts.MAX_NOTES,
) -> list[Fact]:
    """The facts that name a passage and hold no number it lacks."""
    facts = []
    for item in reply["facts"][:limit]:
        number, text = item["passage"], " ".join(db.storable(item["text"]).split())
        if not text or not 1 <= number <= len(passages):
            continue
        location, passage = passages[number - 1]
        stated = " ".join((document.path, location, document.date or "", passage))
        if not _numbers(text) <= _numbers(stated):
            continue
        where = [document.path, location, document.date]
        source = ", ".join(" ".join(part.split()) for part in where if part)
        facts.append(Fact(item["section"], _without_paths(text), _without_paths(source)))
    return facts


def _batches(passages: Sequence[tuple[str, str]], budget: int) -> list[list[tuple[str, str]]]:
    batches: list[list[tuple[str, str]]] = []
    size = 0
    for passage in passages:
        cost = tokens(passage[0]) + tokens(passage[1]) + 20
        if not batches or size + cost > budget:
            batches.append([])
            size = 0
        batches[-1].append(passage)
        size += cost
    return batches


def _sample(passages: list[tuple[str, str]], limit: int) -> list[tuple[str, str]]:
    if len(passages) <= limit:
        return passages
    step = len(passages) / limit
    return [passages[int(i * step)] for i in range(limit)]


def _batch_notes(
    backend: llm_client.Backend,
    document: Document,
    passages: list[tuple[str, str]],
    language: str,
) -> list[Fact]:
    limit = prompts.MAX_NOTES if _speaks_for_project(document.path) else MAX_FILE_NOTES
    try:
        done = llm_client.complete_json(
            backend,
            system=prompts.NOTES_SYSTEM,
            user=prompts.notes_message(document.path, document.date, passages, language, limit),
            schema=prompts.notes_schema(limit),
            name="notes",
            max_tokens=NOTES_TOKENS,
        )
    except (llm_client.ContextSizeError, llm_client.TruncatedOutputError):
        # Ask for less.
        if len(passages) == 1:
            raise
        half = len(passages) // 2
        return [
            *_batch_notes(backend, document, passages[:half], language),
            *_batch_notes(backend, document, passages[half:], language),
        ]
    return _checked(done.data, document, passages, limit)


# ----- the summary -------------------------------------------------------------------------------


def _pick(backend: llm_client.Backend, section: str, facts: list[Fact], budget: int) -> list[Fact]:
    """Let the model choose until the facts of a section fit; code cuts what it cannot."""
    while sum(tokens(f.line()) for f in facts) > budget and len(facts) > 1:
        average = max(1, sum(tokens(f.line()) for f in facts) // len(facts))
        share = min(1.0, budget / (average * len(facts)))
        batches: list[list[Fact]] = [[]]
        size = 0
        for fact in facts:
            cost = tokens(fact.text) + 5
            if batches[-1] and (
                size + cost > _input_budget(backend) or len(batches[-1]) == MAX_PICK_FACTS
            ):
                batches.append([])
                size = 0
            batches[-1].append(fact)
            size += cost
        kept: list[Fact] = []
        for batch in batches:
            limit = max(1, min(len(batch), int(len(batch) * share)))
            try:
                done = llm_client.complete_json(
                    backend,
                    system=prompts.PICK_SYSTEM,
                    user=prompts.pick_message(section, [f.text for f in batch], limit),
                    schema=prompts.pick_schema(limit),
                    name="pick",
                    max_tokens=PICK_TOKENS,
                )
                numbers = dict.fromkeys(done.data["keep"])
            except llm_client.InvalidOutputError:
                numbers = {}
            chosen = [batch[n - 1] for n in numbers if 1 <= n <= len(batch)]
            kept.extend(chosen or batch[:limit])
        if len(kept) >= len(facts):
            break
        facts = kept
    return facts


def _fit(lines: Sequence[str], budget: int) -> list[str]:
    out = []
    for line in lines:
        budget -= tokens(line)
        if budget < 0:
            break
        out.append(line)
    return out


def _document_list(files: Sequence[Document]) -> list[str]:
    names = [f"- {' '.join(d.path.split())}" for d in files]
    shown = _fit(names, MAX_LIST_TOKENS - 20)
    if len(shown) < len(names):
        shown.append(f"- and {len(names) - len(shown)} more")
    return ["Documents", *shown] if shown else []


def _compose(backend: llm_client.Backend, files: Sequence[Document], facts: list[Fact]) -> str:
    listed = _document_list(files)
    by_section = {
        section: list({f.text.casefold(): f for f in facts if f.section == section}.values())
        for section in prompts.SECTIONS
    }
    need = {s: sum(tokens(f.line()) for f in found) for s, found in by_section.items() if found}
    # Headings are a few tokens each; what a small section does not use goes to the others.
    left = MAX_BRIEF_TOKENS - sum(map(tokens, listed)) - 50
    budgets = {}
    for i, section in enumerate(sorted(need, key=need.__getitem__)):
        budgets[section] = min(need[section], left // (len(need) - i))
        left -= budgets[section]
    blocks = []
    for section, title in prompts.SECTIONS.items():
        if section not in budgets:
            continue
        chosen = _pick(backend, section, by_section[section], budgets[section])
        lines = _fit([f.line() for f in chosen], budgets[section])
        if lines:
            blocks.append("\n".join([title, *lines]))
    if listed:
        blocks.append("\n".join(listed))
    return "\n\n".join(blocks) + "\n"


# ----- the model ---------------------------------------------------------------------------------


def _input_budget(backend: llm_client.Backend) -> int:
    ctx = backend.ctx or llm_client.DEFAULT_CTX
    return max(500, min(MAX_BATCH_TOKENS, ctx - NOTES_TOKENS - 800))


# ----- the run -----------------------------------------------------------------------------------


def _progress(done: int, total: int) -> None:
    contracts.emit("progress", {"phase": "brief", "done": done, "total": total})


def _summarise(
    backend: llm_client.Backend,
    conn: sqlite3.Connection,
    kb_dir: Path,
    files: list[Document],
    language: str,
) -> None:
    total = len(files) + 1
    facts: list[Fact] = []
    # Goal facts of README-like files near the root, by their depth.
    overview: dict[int, list[Fact]] = {}
    failures, complete = 0, True
    _progress(0, total)
    for done, document in enumerate(sorted(files, key=_priority), 1):
        notes = _load_notes(kb_dir, document.key)
        if notes is None:
            most = (
                MAX_OVERVIEW_PASSAGES if _speaks_for_project(document.path) else MAX_FILE_PASSAGES
            )
            with db.reading():
                passages = _sample(_passages(conn, document.file_id), most)
            try:
                notes = [
                    fact
                    for batch in _batches(passages, _input_budget(backend))
                    for fact in _batch_notes(backend, document, batch, language)
                ]
            except llm_client.InvalidOutputError:
                # Left for the next run; the others are still summarised.
                failures, complete = failures + 1, False
                if failures >= MAX_FAILURES:
                    raise
                notes = []
            else:
                failures = 0
                _save_notes(kb_dir, document.key, notes)
        if _is_tool_output(document.path):
            notes = [f for f in notes if f.section != "decisions"]
        depth = document.path.count("/")
        if _speaks_for_project(document.path):
            goals = [f for f in notes if f.section == "goal"]
            if goals:
                overview.setdefault(depth, []).extend(goals)
        facts.extend(notes)
        _progress(done, total)
    if not facts and not complete:
        raise contracts.KbError("internal")
    if overview:
        # What the project says about itself is its goal; other files only add noise there.
        facts = [f for f in facts if f.section != "goal"] + overview[min(overview)]
    text = _compose(backend, sorted(files, key=_priority), facts)
    # A summary must never exist without the record of what it holds, so the old one goes first
    # and the new one is written last: a kill in between leaves none, and the next run makes it.
    (kb_dir / BRIEF_FILE).unlink(missing_ok=True)
    # The record of the old summary says nothing about the new one; without a record the
    # application does not show it.
    (kb_dir / MEETINGS_FILE).unlink(missing_ok=True)
    state = {"version": 1, "keys": [d.key for d in files], "complete": complete}
    _write(kb_dir / STATE_FILE, json.dumps(state))
    _write(kb_dir / BRIEF_FILE, text)
    _progress(total, total)


def run(request: contracts.Request) -> None:
    kb_dir = Path(request["kb_dir"])
    conn = db.open_reader(kb_dir)
    try:
        with db.reading():
            files = documents(conn, request)
        keys = {d.key for d in files}
        _forget_removed(kb_dir, keys)
        if not files:
            return
        # Only now: removed text leaves the summary whatever the model settings are.
        cfg = shared.local_llm_config(request)
        state = _state(kb_dir)
        if state.get("complete") and set(state["keys"]) == keys and (kb_dir / BRIEF_FILE).is_file():
            return
        if cfg.kind == "managed" and not (cfg.model_path and Path(cfg.model_path).is_file()):
            raise contracts.KbError("model_missing")
        started = False
        try:
            with llm_client.open_backend(cfg) as backend:
                started = True
                _summarise(backend, conn, kb_dir, files, request.get("language", ""))
        except (RuntimeError, TimeoutError):
            # A server that does not start on a card without room for the model.
            if not started and cfg.kind == "managed" and shared.card_is_full(Path(cfg.model_path)):
                raise contracts.KbError("gpu_busy") from None
            raise
    finally:
        conn.close()
