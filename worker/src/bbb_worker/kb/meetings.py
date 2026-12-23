"""Indexing approved meetings and tasks as a source.

The application exports the approved meetings of a project to one file (`meetings_path`); this
module makes the index hold exactly those. A meeting that is not in the export (deleted, moved,
no longer approved) loses its passages, and the passages of a changed one are removed before the
new ones are made, so that newly excluded text is gone even when indexing fails afterwards.
Passages the user excluded from a transcript are not in the export at all.

An existing index is never built again here: that would drop every document until the next scan.
Its model commit and splitting version are kept as they are, and the scan decides when to build
it again. A new index gets the version the scan would give it, also without the search model.

No vectors are computed here: a scan does that for every passage that has none, and until then
the passages are found by their words.
"""

from __future__ import annotations

import hashlib
import json
import re
import sqlite3
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from .. import models
from . import chunk, contracts, db

VERSION = 1
# A source of the application never has an id that starts with a dot.
SOURCE_ID = ".meetings"
# Changes when the same export gives different passages.
FORMAT = 1
# A decision or a correction outranks talk that only touches the same subject.
DECISION_WEIGHT = 1.3

_ITEM_TYPES = ("decision", "topic", "budget", "note", "idea")


@dataclass(frozen=True)
class _File:
    """What one row of `files` is built from."""

    kind: str
    meeting_id: str
    date: str
    digest: str
    # Blocks of the same weight, chunked together.
    groups: list[tuple[float, list[chunk.Block]]]


def load(path: Path) -> list[dict[str, Any]]:
    """The meetings of the export file."""
    try:
        export = json.loads(Path(path).read_text(encoding="utf-8"))
        if export["version"] != VERSION:
            raise ValueError("unknown export version")
        return list(export["meetings"])
    except Exception:  # noqa: BLE001 - any failure to read it is one code
        # `from None`: the original message may quote the meeting.
        raise contracts.KbError("bad_request") from None


def _blocks(section: str, texts: list[str]) -> list[chunk.Block]:
    return [chunk.Block(t, section=section) for t in texts if t.strip()]


def _task_text(item: dict[str, Any]) -> str:
    parts = [f"Task ({'done' if item['done'] else 'open'}): {item['text']}"]
    if item.get("details"):
        parts.append(item["details"])
    if item.get("assignees"):
        parts.append(f"Assigned to: {', '.join(item['assignees'])}")
    if item.get("due"):
        parts.append(f"Due: {item['due']}")
    return "\n".join(parts)


def _item_text(item: dict[str, Any]) -> str:
    details = item.get("details")
    text = f"{item['type'].capitalize()}: {item['text']}"
    return f"{text}\n{details}" if details else text


def _transcript(segments: list[dict[str, Any]]) -> list[chunk.Block]:
    blocks = []
    speaker = None
    for segment in segments:
        blocks.append(
            chunk.Block(
                f"{segment['speaker']}: {segment['text']}",
                section="transcript",
                unit="minute",
                number=segment["start_ms"] // 60_000,
                start=segment["speaker"] != speaker,
            )
        )
        speaker = segment["speaker"]
    return blocks


def _files(meeting: dict[str, Any]) -> dict[str, _File]:
    """The rows one meeting gets, by path; the path is the name a reader is shown."""
    raw = json.dumps([FORMAT, meeting], sort_keys=True, ensure_ascii=True)
    digest = hashlib.sha256(raw.encode("ascii")).hexdigest()
    meeting_id, date = meeting["id"], meeting["date"]
    name = f"{meeting['title']} ({meeting_id})"
    items = meeting["items"]

    report = [(1.0, _blocks("summary", [meeting["summary"]]))]
    for kind in _ITEM_TYPES:
        weight = DECISION_WEIGHT if kind == "decision" else 1.0
        texts = [_item_text(i) for i in items if i["type"] == kind]
        report.append((weight, _blocks(kind, texts)))
    report.append((1.0, _transcript(meeting["transcript"])))
    tasks = _blocks("task", [_task_text(i) for i in items if i["type"] == "task"])
    corrections = meeting["corrections"]
    corrected = _blocks("correction", [f"Correction {c['date']}: {c['text']}" for c in corrections])

    found = {}
    for path, kind, when, groups in (
        (name, "meeting", date, report),
        (f"{name}, tasks", "task", date, [(1.0, tasks)]),
        (
            f"{name}, corrections",
            "meeting",
            max((c["date"] for c in corrections), default=date),
            [(DECISION_WEIGHT, corrected)],
        ),
    ):
        groups = [(weight, blocks) for weight, blocks in groups if blocks]
        if groups:
            found[path] = _File(kind, meeting_id, when, digest, groups)
    return found


def sync(
    conn: sqlite3.Connection,
    meetings: list[dict[str, Any]],
    tokenizer: Callable[[], Any],
) -> None:
    """Make the meeting passages of the index those of `meetings`.

    `tokenizer` is only called when something has to be split, so removals work without the
    search model.
    """
    try:
        wanted: dict[str, _File] = {}
        for meeting in meetings:
            wanted.update(_files(meeting))
    except (KeyError, TypeError, AttributeError):
        raise contracts.KbError("bad_request") from None

    indexed = set()
    for (source_id, path), state in db.file_states(conn).items():
        if source_id != SOURCE_ID:
            continue
        if path in wanted and state[2] == wanted[path].digest:
            indexed.add(path)
        else:
            db.remove_file(conn, SOURCE_ID, path)

    missing = [path for path in wanted if path not in indexed]
    if not missing:
        return
    split = tokenizer()
    for path in missing:
        file = wanted[path]
        passages = [
            db.NewPassage(part.text, part.location, weight)
            for weight, blocks in file.groups
            for part in chunk.chunk(blocks, split)
        ]
        db.replace_file(
            conn,
            SOURCE_ID,
            path,
            passages,
            kind=file.kind,
            meeting_id=file.meeting_id,
            date=file.date,
            digest=file.digest,
        )


# The stand-in and the choice of version mirror `scan._ApproximateTokenizer` and
# `scan._tokenizer`: both write the same index, so they have to agree.
class _ApproximateTokenizer:
    """Splits while the search model is not downloaded: search is by words only."""

    @dataclass
    class Encoding:
        ids: list[int]
        offsets: list[tuple[int, int]]

    _PIECE = re.compile(r"\w{1,3}|[^\w\s]")

    def encode(self, text: str) -> _ApproximateTokenizer.Encoding:
        offsets = [(0, 0), *(m.span() for m in self._PIECE.finditer(text)), (0, 0)]
        return self.Encoding([0] * len(offsets), offsets)


def _model_tokenizer() -> Any | None:
    try:
        return chunk.load_tokenizer(models.local_path("search"))
    except Exception:  # noqa: BLE001 - a missing or broken model must not stop the indexing
        return None


def _index_versions(kb_dir: Path) -> tuple[str, str] | None:
    """The model commit and splitting version of an index that can be read."""
    try:
        conn = db.open_reader(kb_dir)
    except contracts.KbError as error:
        if error.code == "newer_database":
            raise
        return None
    try:
        with db.reading():
            found = db.meta(conn, "model_revision"), db.meta(conn, "chunker_version")
    finally:
        conn.close()
    return found if all(found) else None


def _index(kb_dir: Path, meetings: list[dict[str, Any]]) -> None:
    versions = _index_versions(kb_dir)
    if versions is None:
        version = str(chunk.CHUNK_VERSION)
        if _model_tokenizer() is None:
            version += "-approx"
        versions = models.MODELS["search"].revision, version
    revision, version = versions
    conn = db.open_writer(kb_dir, model_revision=revision, chunker_version=version, check=False)
    try:
        sync(conn, meetings, lambda: _model_tokenizer() or _ApproximateTokenizer())
    finally:
        conn.close()


def run(request: contracts.Request) -> None:
    meetings = load(Path(request["meetings_path"]))
    kb_dir = Path(request["kb_dir"])
    if not meetings and not (kb_dir / db.DB_NAME).is_file():
        return
    try:
        _index(kb_dir, meetings)
    except PermissionError:
        # A damaged index that a search still holds open cannot be replaced yet.
        raise contracts.KbError("gpu_busy") from None
    except sqlite3.OperationalError as error:
        if not str(getattr(error, "sqlite_errorname", "")).startswith(
            ("SQLITE_BUSY", "SQLITE_LOC")
        ):
            raise
        raise contracts.KbError("gpu_busy") from None
