"""The `kb.sqlite` database of a project. Only the worker writes it.

Every file is replaced in one transaction and vectors are stored in batches, so a killed process
leaves a database that opens and continues: a passage without a vector is simply still pending.
"""

from __future__ import annotations

import sqlite3
import time
import unicodedata
from collections.abc import Iterable, Iterator, Sequence
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from . import contracts

DB_NAME = "kb.sqlite"
SCHEMA_VERSION = 1

_TABLES = (
    "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    """CREATE TABLE files (
        id INTEGER PRIMARY KEY,
        source_id TEXT NOT NULL,
        path TEXT NOT NULL,
        kind TEXT NOT NULL CHECK (kind IN ('document', 'meeting', 'task')),
        meeting_id TEXT,
        date TEXT,
        index_only INTEGER NOT NULL,
        size INTEGER NOT NULL,
        mtime_ns INTEGER NOT NULL,
        digest TEXT NOT NULL,
        UNIQUE (source_id, path)
    )""",
    # AUTOINCREMENT: the id of a removed passage is never given to another one, so a vector
    # computed for old text cannot land on new text.
    """CREATE TABLE chunks (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        file_id INTEGER NOT NULL REFERENCES files (id) ON DELETE CASCADE,
        seq INTEGER NOT NULL,
        location TEXT NOT NULL,
        text TEXT NOT NULL,
        weight REAL NOT NULL
    )""",
    "CREATE INDEX chunks_file ON chunks (file_id)",
    """CREATE TABLE vectors (
        chunk_id INTEGER PRIMARY KEY REFERENCES chunks (id) ON DELETE CASCADE,
        v BLOB NOT NULL
    )""",
    # Holds the folded text (see `fold`), with the rowid of the passage.
    "CREATE VIRTUAL TABLE passages_fts USING fts5 (path, body, tokenize = 'trigram')",
)
_DROP = ("passages_fts", "vectors", "chunks", "files", "meta")


@dataclass(frozen=True)
class NewPassage:
    """One passage of a file, as the reader and splitter give it."""

    text: str
    # Page, slide, heading, sheet and row, or line, as text for the reader.
    location: str
    # Above 1 ranks the passage higher (for example a decision of a meeting).
    weight: float = 1.0


def fold(text: str) -> str:
    """Lowercase without diacritics and line breaks, the form that is indexed and searched.

    Done here rather than by the FTS tokenizer: it needs a newer SQLite for trigrams and does
    not fold the Polish l with a stroke.
    """
    decomposed = unicodedata.normalize("NFD", text.casefold().replace("ł", "l"))
    plain = "".join(c for c in decomposed if unicodedata.category(c) != "Mn")
    # One space, so that a pair of words is found across a line break.
    return " ".join(plain.split())


def storable(text: str) -> str:
    """Text that SQLite accepts: lone surrogates of a badly decoded file are replaced."""
    return text.encode("utf-8", "replace").decode("utf-8")


@contextmanager
def transaction(conn: sqlite3.Connection) -> Iterator[None]:
    conn.execute("BEGIN IMMEDIATE")
    try:
        yield
        conn.execute("COMMIT")
    except BaseException:
        conn.execute("ROLLBACK")
        raise


def _connect(path: Path) -> sqlite3.Connection:
    conn = sqlite3.connect(path, isolation_level=None, timeout=30)
    conn.execute("PRAGMA foreign_keys = ON")
    return conn


def _version(conn: sqlite3.Connection) -> int:
    version = conn.execute("PRAGMA user_version").fetchone()[0]
    if version > SCHEMA_VERSION:
        conn.close()
        raise contracts.KbError("newer_database")
    return version


def meta(conn: sqlite3.Connection, key: str) -> str | None:
    row = conn.execute("SELECT value FROM meta WHERE key = ?", (key,)).fetchone()
    return row[0] if row else None


def open_writer(kb_dir: Path, *, model_revision: str, chunker_version: str) -> sqlite3.Connection:
    """Open the index for writing, creating it or building it again when it does not fit.

    A different schema, search model commit or splitting version empties the index, so the next
    scan reads every file again. A database of a newer version is refused and left untouched.
    """
    kb_dir = Path(kb_dir)
    kb_dir.mkdir(parents=True, exist_ok=True)
    conn = _connect(kb_dir / DB_NAME)
    _version(conn)
    conn.execute("PRAGMA journal_mode = WAL")
    conn.execute("PRAGMA synchronous = NORMAL")
    wanted = {"model_revision": model_revision, "chunker_version": chunker_version}
    with transaction(conn):
        fits = _version(conn) == SCHEMA_VERSION and all(
            meta(conn, k) == v for k, v in wanted.items()
        )
        if not fits:
            for table in _DROP:
                conn.execute(f"DROP TABLE IF EXISTS {table}")
            for statement in _TABLES:
                conn.execute(statement)
            conn.executemany("INSERT INTO meta VALUES (?, ?)", wanted.items())
            conn.execute(f"PRAGMA user_version = {SCHEMA_VERSION}")
    return conn


def open_reader(kb_dir: Path) -> sqlite3.Connection:
    """Open an existing index for searching; nothing is ever rebuilt here."""
    path = Path(kb_dir) / DB_NAME
    if not path.is_file():
        raise contracts.KbError("no_knowledge_base")
    conn = _connect(path)
    if _version(conn) != SCHEMA_VERSION:
        conn.close()
        raise contracts.KbError("no_knowledge_base")
    conn.execute("PRAGMA query_only = ON")
    # Word search reads much of a large index; mapped memory saves a fifth of its time.
    conn.execute("PRAGMA mmap_size = 2000000000")
    return conn


def _delete_file(conn: sqlite3.Connection, file_id: int) -> None:
    conn.execute(
        "DELETE FROM passages_fts WHERE rowid IN (SELECT id FROM chunks WHERE file_id = ?)",
        (file_id,),
    )
    # Passages and vectors follow by the foreign keys.
    conn.execute("DELETE FROM files WHERE id = ?", (file_id,))


def _file_id(conn: sqlite3.Connection, source_id: str, path: str) -> int | None:
    row = conn.execute(
        "SELECT id FROM files WHERE source_id = ? AND path = ?", (source_id, path)
    ).fetchone()
    return row[0] if row else None


def replace_file(
    conn: sqlite3.Connection,
    source_id: str,
    path: str,
    passages: Iterable[NewPassage],
    *,
    kind: str = "document",
    meeting_id: str | None = None,
    date: str | None = None,
    index_only: bool = False,
    size: int = 0,
    mtime_ns: int = 0,
    digest: str = "",
) -> None:
    """Put the passages of one file in place of its earlier ones, all or nothing.

    A meeting or task passage is only ever returned by a search that allows its `meeting_id`.
    """
    path = storable(path)
    with transaction(conn):
        old = _file_id(conn, source_id, path)
        if old is not None:
            _delete_file(conn, old)
        file_id = conn.execute(
            "INSERT INTO files (source_id, path, kind, meeting_id, date, index_only, size,"
            " mtime_ns, digest) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (source_id, path, kind, meeting_id, date, int(index_only), size, mtime_ns, digest),
        ).lastrowid
        folded_path = fold(path)
        for seq, passage in enumerate(passages):
            text, location = storable(passage.text), storable(passage.location)
            chunk_id = conn.execute(
                "INSERT INTO chunks (file_id, seq, location, text, weight) VALUES (?, ?, ?, ?, ?)",
                (file_id, seq, location, text, passage.weight),
            ).lastrowid
            conn.execute(
                "INSERT INTO passages_fts (rowid, path, body) VALUES (?, ?, ?)",
                (chunk_id, folded_path, fold(text)),
            )


def remove_file(conn: sqlite3.Connection, source_id: str, path: str) -> None:
    with transaction(conn):
        file_id = _file_id(conn, source_id, storable(path))
        if file_id is not None:
            _delete_file(conn, file_id)


def file_states(conn: sqlite3.Connection) -> dict[tuple[str, str], tuple[int, int, str, bool]]:
    """`(source_id, path)` -> `(size, mtime_ns, digest, index_only)`, to find changed files."""
    rows = conn.execute("SELECT source_id, path, size, mtime_ns, digest, index_only FROM files")
    return {(s, p): (size, mtime, digest, bool(only)) for s, p, size, mtime, digest, only in rows}


def pending_chunks(conn: sqlite3.Connection, limit: int) -> list[tuple[int, str]]:
    """Passages that have no vector yet, oldest first."""
    return conn.execute(
        "SELECT c.id, c.text FROM chunks c LEFT JOIN vectors v ON v.chunk_id = c.id"
        " WHERE v.chunk_id IS NULL ORDER BY c.id LIMIT ?",
        (limit,),
    ).fetchall()


def store_vectors(conn: sqlite3.Connection, vectors: Sequence[tuple[int, bytes]]) -> None:
    """Store a batch; a passage removed in the meantime is skipped."""
    with transaction(conn):
        conn.executemany(
            "INSERT OR REPLACE INTO vectors (chunk_id, v)"
            " SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM chunks WHERE id = ?1)",
            vectors,
        )


def mark_scanned(conn: sqlite3.Connection) -> None:
    conn.execute(
        "INSERT OR REPLACE INTO meta VALUES ('last_scan_unix_ms', ?)",
        (str(int(time.time() * 1000)),),
    )


def counts(conn: sqlite3.Connection) -> dict[str, int | None]:
    """The data of a `status` event."""

    def count(table: str) -> int:
        return conn.execute(f"SELECT count(*) FROM {table}").fetchone()[0]

    last = meta(conn, "last_scan_unix_ms")
    return {
        "files": count("files"),
        "chunks": count("chunks"),
        "embedded_chunks": count("vectors"),
        "last_scan_unix_ms": int(last) if last else None,
    }
