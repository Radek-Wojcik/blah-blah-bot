"""Scanning the sources of a project into its index.

A scan reads the new and changed files first, so that they are searchable by words, and only
then computes the vectors. Every file is stored on its own, so a stopped scan continues where
it was. Passages of a file leave the index when the file is gone or may no longer be read, but
never just because a drive or a folder cannot be reached right now.

`preview` and `status` create nothing.
"""

from __future__ import annotations

import contextlib
import json
import math
import os
import sqlite3
import threading
import time
from collections import Counter
from collections.abc import Iterator
from concurrent.futures import FIRST_COMPLETED, ThreadPoolExecutor, wait
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from .. import models
from . import brief, chunk, contracts, db, embed, sandbox, walk
from .parse_text import ReadError

# Files read at the same time, each by its own child process.
MAX_READERS = 4
PROGRESS_SECONDS = 0.25
# Skipped files kept for the screen; the preview counts all of them.
MAX_LISTED = 10_000
_SKIPPED_BATCH = 500
_SKIPPED_SAVE_SECONDS = 2.0
# Read failures that the same bytes would give again, so the file is not read until it changes.
_LASTING = frozenset(("corrupt", "encrypted", "memory", "timeout", "too_large", "unsupported"))

MANY_FILES = 10_000
MANY_PAGES = 10_000
# Rough figures for the preview, which opens no file.
_BYTES_PER_PAGE = {".pdf": 60_000, ".docx": 20_000, ".docm": 20_000, ".pptx": 100_000}
_BYTES_PER_PAGE.update({".pptm": 100_000, ".xlsx": 10_000, ".xlsm": 10_000})
_TEXT_BYTES_PER_PAGE = 3_000
_PASSAGES_PER_PAGE = 2
_SECONDS_PER_FILE = 0.02
# Measured for the search model on the processor (benchmarks).
_SECONDS_PER_VECTOR = 0.32


@dataclass
class Listing:
    """What the sources hold now."""

    found: list[walk.Found] = field(default_factory=list)
    skipped: list[walk.Skipped] = field(default_factory=list)
    unavailable: set[str] = field(default_factory=set)
    # Sources with more files than are read: what was not listed is unknown, not gone.
    over_limit: set[str] = field(default_factory=set)


def list_sources(sources: list[contracts.Source]) -> Listing:
    listing = Listing()
    for source in sources:
        try:
            for item in walk.walk(source):
                into = listing.found if isinstance(item, walk.Found) else listing.skipped
                into.append(item)
        except walk.SourceUnavailable:
            listing.unavailable.add(source["id"])
            listing.skipped.append(walk.Skipped(source["id"], ".", "unreadable"))
        except walk.FileLimit:
            listing.over_limit.add(source["id"])
            listing.skipped.append(walk.Skipped(source["id"], ".", "too_large"))
    return listing


# ----- preview and status -----------------------------------------------------------------------


def preview(request: contracts.Request) -> None:
    listing = list_sources(request["sources"])
    pages = 0
    for found in listing.found:
        per_page = _BYTES_PER_PAGE.get(found.path.suffix.lower(), _TEXT_BYTES_PER_PAGE)
        pages += max(1, math.ceil(found.size / per_page))
    seconds = len(listing.found) * _SECONDS_PER_FILE
    if models.is_cached("search"):
        seconds += pages * _PASSAGES_PER_PAGE * _SECONDS_PER_VECTOR
    reasons = Counter(s.reason for s in listing.skipped)
    warnings = []
    if len(listing.found) > MANY_FILES or listing.over_limit:
        warnings.append("many_files")
    if pages > MANY_PAGES:
        warnings.append("many_pages")
    contracts.emit(
        "preview",
        {
            "files": len(listing.found),
            "bytes": sum(f.size for f in listing.found),
            "pages": pages,
            "estimated_seconds": math.ceil(seconds),
            "skipped": [{"reason": r, "count": n} for r, n in sorted(reasons.items())],
            "warnings": warnings,
        },
    )


def status(request: contracts.Request) -> None:
    conn = db.open_reader(Path(request["kb_dir"]))
    try:
        with db.reading():
            counts = db.counts(conn)
            listed = _load_skipped(conn)
    finally:
        conn.close()
    contracts.emit("status", counts)
    for start in range(0, max(len(listed), 1), _SKIPPED_BATCH):
        files = [
            {"source_id": source_id, "file": file, "reason": reason}
            for source_id, file, reason, *_ in listed[start : start + _SKIPPED_BATCH]
        ]
        contracts.emit("skipped", {"files": files})


def _load_skipped(conn: sqlite3.Connection) -> list[list[Any]]:
    """`[source_id, file, reason, size, mtime_ns]`; the last two only for a read failure."""
    return json.loads(db.meta(conn, "skipped") or "[]")


def _save_skipped(
    conn: sqlite3.Connection, failed: dict[tuple[str, str], list], listed: list[list]
) -> None:
    # The read failures come first: they must survive the limit.
    entries = [*failed.values(), *listed][:MAX_LISTED]
    with db.transaction(conn):
        conn.execute(
            "INSERT OR REPLACE INTO meta VALUES ('skipped', ?)",
            (json.dumps(entries, ensure_ascii=True),),
        )


# ----- scan --------------------------------------------------------------------------------------


class _Progress:
    def __init__(self) -> None:
        self._last = 0.0

    def __call__(self, phase: str, done: int, total: int) -> None:
        now = time.monotonic()
        if done in (0, total) or now - self._last >= PROGRESS_SECONDS:
            self._last = now
            contracts.emit("progress", {"phase": phase, "done": done, "total": total})


def run(request: contracts.Request) -> None:
    try:
        _scan(request)
    except PermissionError:
        # A damaged index that a search still holds open cannot be replaced yet.
        raise contracts.KbError("index_busy") from None
    except sqlite3.OperationalError as error:
        if not str(getattr(error, "sqlite_errorname", "")).startswith(
            ("SQLITE_BUSY", "SQLITE_LOC")
        ):
            raise
        raise contracts.KbError("index_busy") from None


def _scan(request: contracts.Request) -> None:
    kb_dir = Path(request["kb_dir"])
    listing = list_sources(request["sources"])
    tokenizer, version = _tokenizer(kb_dir)
    conn = db.open_writer(
        kb_dir, model_revision=models.MODELS["search"].revision, chunker_version=version
    )
    try:
        progress = _Progress()
        removed = _remove_gone(conn, request["sources"], listing, progress)
        # Removed text also leaves the summary: at once, in case the reading is stopped, and
        # again once changed files have been read.
        brief.forget_stale(kb_dir, conn, request)
        _read_changed(conn, listing, tokenizer, progress, removed)
        brief.forget_stale(kb_dir, conn, request)
        db.mark_scanned(conn)
        _embed(conn, progress)
    finally:
        conn.close()


def _tokenizer(kb_dir: Path) -> tuple[Any, str]:
    """The tokenizer to split with, and the splitting version of the index it gives."""
    version = str(chunk.CHUNK_VERSION)
    try:
        return chunk.load_tokenizer(models.local_path("search")), version
    except Exception:  # noqa: BLE001 - a missing or broken model must not stop the scan
        # An index split with the model is not thrown away because the model is gone now.
        return chunk.ApproximateTokenizer(), (
            version if _index_version(kb_dir) == version else f"{version}-approx"
        )


def _index_version(kb_dir: Path) -> str | None:
    try:
        conn = db.open_reader(kb_dir)
    except contracts.KbError as error:
        if error.code == "newer_database":
            raise
        return None
    try:
        with db.reading():
            return db.meta(conn, "chunker_version")
    finally:
        conn.close()


def _under(path: str, names: set[str]) -> bool:
    """Whether the path, or a folder above it, is one of the names."""
    parts = path.split("/")
    return any("/".join(parts[:n]) in names for n in range(1, len(parts) + 1))


def _remove_gone(
    conn: sqlite3.Connection,
    sources: list[contracts.Source],
    listing: Listing,
    progress: _Progress,
) -> int:
    """Drop the files that are gone or may no longer be read, and say how many. Meetings are
    not files."""
    present = {(f.source_id, db.storable(f.file)) for f in listing.found}
    unreadable: dict[str, set[str]] = {}
    listed: dict[str, set[str]] = {}
    for item in listing.skipped:
        into = unreadable if item.reason == "unreadable" else listed
        into.setdefault(item.source_id, set()).add(db.storable(item.file.rstrip("/")))
    # What the owner excluded leaves the index even while its source cannot be reached.
    excluded = {s["id"]: set(walk._excluded_names(s)) for s in sources}
    rows = conn.execute("SELECT source_id, path FROM files WHERE kind = 'document'").fetchall()
    gone = []
    for source_id, path in rows:
        if (source_id, path) in present or _under(path, unreadable.get(source_id, set())):
            continue
        if source_id in listing.unavailable:
            if not _under(path.casefold(), excluded[source_id]):
                continue
        elif source_id in listing.over_limit and not _under(path, listed.get(source_id, set())):
            continue
        gone.append((source_id, path))
    for done, (source_id, path) in enumerate(gone, 1):
        db.remove_file(conn, source_id, path)
        progress("words", done, len(gone))
    return len(gone)


def _changed(
    conn: sqlite3.Connection, listing: Listing
) -> tuple[list[walk.Found], dict[tuple[str, str], list]]:
    """The files to read, and the earlier read failures that still hold."""
    known = {
        (source_id, path): (size, mtime_ns, index_only)
        for source_id, path, size, mtime_ns, index_only in conn.execute(
            "SELECT source_id, path, size, mtime_ns, index_only FROM files WHERE kind = 'document'"
        )
    }
    before = {(e[0], e[1]): e for e in _load_skipped(conn) if e[3] is not None}
    failed = {k: e for k, e in before.items() if k[0] in listing.unavailable}
    todo, flags = [], []
    for found in listing.found:
        key = (found.source_id, db.storable(found.file))
        old, error = known.get(key), before.get(key)
        if error and error[3:] == [found.size, found.mtime_ns]:
            failed[key] = error
        elif old is None or old[:2] != (found.size, found.mtime_ns):
            todo.append(found)
        elif bool(old[2]) != found.index_only:
            flags.append((int(found.index_only), *key))
    if flags:
        with db.transaction(conn):
            conn.executemany(
                "UPDATE files SET index_only = ? WHERE source_id = ? AND path = ?", flags
            )
    # Text first and small before large, so that most files are searchable soon.
    todo.sort(key=lambda f: (f.path.suffix.lower() in walk.DOCUMENT_EXTENSIONS, f.size))
    return todo, failed


def _read_changed(
    conn: sqlite3.Connection,
    listing: Listing,
    tokenizer: Any,
    progress: _Progress,
    removed: int,
) -> None:
    """Read the new and changed files. The `removed` ones count as work already done."""
    todo, failed = _changed(conn, listing)
    listed = [[s.source_id, db.storable(s.file), s.reason, None, None] for s in listing.skipped]
    _save_skipped(conn, failed, listed)
    saved = time.monotonic()
    total = removed + len(todo)
    progress("words", removed, total)
    for done, (found, passages, reason) in enumerate(_read(todo, tokenizer), removed + 1):
        key = (found.source_id, db.storable(found.file))
        if reason is None:
            db.replace_file(
                conn,
                found.source_id,
                found.file,
                passages,
                index_only=found.index_only,
                size=found.size,
                mtime_ns=found.mtime_ns,
            )
        else:
            # A file that is only locked keeps its earlier passages and is read next time.
            if reason != "unreadable":
                db.remove_file(conn, found.source_id, found.file)
            stamp = [found.size, found.mtime_ns] if reason in _LASTING else [None, None]
            failed[key] = [*key, reason, *stamp]
            if time.monotonic() - saved >= _SKIPPED_SAVE_SECONDS:
                _save_skipped(conn, failed, listed)
                saved = time.monotonic()
        progress("words", done, total)
    _save_skipped(conn, failed, listed)


def _read(
    todo: list[walk.Found], tokenizer: Any
) -> Iterator[tuple[walk.Found, list[db.NewPassage], str | None]]:
    """Read and split the files, several at a time; yields them as they are ready."""
    if not todo:
        return
    readers = max(1, min(MAX_READERS, (os.cpu_count() or 2) // 2, len(todo)))
    local = threading.local()
    boxes: list[sandbox.Sandbox] = []

    def read(found: walk.Found) -> tuple[walk.Found, list[db.NewPassage], str | None]:
        box = getattr(local, "box", None)
        if box is None:
            box = local.box = sandbox.Sandbox()
            boxes.append(box)
        try:
            blocks = box.read(found.root, found.path)
        except ReadError as error:
            return found, [], error.reason
        parts = chunk.chunk(blocks, tokenizer)
        return found, [db.NewPassage(p.text, p.location) for p in parts], None

    pool = ThreadPoolExecutor(readers)
    try:
        waiting = iter(todo)
        running = set()
        while True:
            # Only a few ahead: what is read waits in memory until it is stored.
            for found in waiting:
                running.add(pool.submit(read, found))
                if len(running) >= 2 * readers:
                    break
            if not running:
                return
            ready, running = wait(running, return_when=FIRST_COMPLETED)
            for future in ready:
                yield future.result()
    finally:
        pool.shutdown(cancel_futures=True)
        for box in boxes:
            with contextlib.suppress(OSError):
                box.close()


def _embed(conn: sqlite3.Connection, progress: _Progress) -> None:
    """The vectors, when some are missing and the search model is there."""
    state = db.counts(conn)
    done, total = state["embedded_chunks"], state["chunks"]
    if done >= total:
        return
    embedder = embed.load_embedder()
    if embedder is None:
        return
    progress("meaning", done, total)
    embed.embed_pending(conn, embedder, progress=lambda d, t: progress("meaning", d, t))
