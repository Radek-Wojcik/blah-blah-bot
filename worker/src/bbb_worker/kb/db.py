"""The `kb.sqlite` database of a project. Only the worker writes it.

Every file is replaced in one transaction and vectors are stored in batches, so a killed process
leaves a database that opens and continues: a passage without a vector is simply still pending.

Text that is removed from the index must not stay in the file: freed space is overwritten
(`secure_delete`), the word index removes its entries in place (FTS5 `secure-delete`) and the
write-ahead log, which holds earlier pages, is emptied after every removal.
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
BUSY_SECONDS = 30
# A search holds the log only for a moment; a scan must not stall on every changed file.
PURGE_WAIT_MS = 2000
# FTS5 removes entries in place from this version; older ones need the whole index merged.
SECURE_DELETE_SQLITE = (3, 42, 0)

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
    conn = sqlite3.connect(path, isolation_level=None, timeout=BUSY_SECONDS)
    try:
        conn.execute("PRAGMA foreign_keys = ON")
        conn.execute("PRAGMA secure_delete = ON")
        # Statement journals would otherwise copy passages into the temp directory.
        conn.execute("PRAGMA temp_store = MEMORY")
    except BaseException:
        conn.close()
        raise
    return conn


def is_corrupt(error: sqlite3.DatabaseError) -> bool:
    """Whether the file is damaged, as opposed to locked, full or unreadable."""
    name = getattr(error, "sqlite_errorname", "") or ""
    return name.startswith(("SQLITE_CORRUPT", "SQLITE_NOTADB"))


@contextmanager
def reading() -> Iterator[None]:
    """A damaged index is reported to a reader as no knowledge base: a scan builds it again."""
    try:
        yield
    except sqlite3.DatabaseError as e:
        if not is_corrupt(e):
            raise
        raise contracts.KbError("no_knowledge_base") from None


def purge(conn: sqlite3.Connection) -> bool:
    """Empty the write-ahead log, which still holds pages of removed text.

    `False` when a search running at the same time kept it: the next removal, scan or writer
    tries again, and closing the last connection does it too.
    """
    conn.execute(f"PRAGMA busy_timeout = {PURGE_WAIT_MS}")
    try:
        busy = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()[0]
    finally:
        conn.execute(f"PRAGMA busy_timeout = {BUSY_SECONDS * 1000}")
    return not busy


def _version(conn: sqlite3.Connection) -> int:
    version = conn.execute("PRAGMA user_version").fetchone()[0]
    if version > SCHEMA_VERSION:
        raise contracts.KbError("newer_database")
    return version


def meta(conn: sqlite3.Connection, key: str) -> str | None:
    row = conn.execute("SELECT value FROM meta WHERE key = ?", (key,)).fetchone()
    return row[0] if row else None


def open_writer(
    kb_dir: Path,
    *,
    model_revision: str,
    chunker_version: str,
    check: bool = True,
    keep: bool = False,
) -> sqlite3.Connection:
    """Open the index for writing, creating it or building it again when it does not fit.

    A different schema, search model commit or splitting version empties the index, so the next
    scan reads every file again. A damaged database is removed and created again. A database of
    a newer version is refused and left untouched.

    `check` reads the whole database to find damaged pages (seconds for a large one); a short
    operation that is not a scan may skip it. With `keep` an index of this schema is never
    emptied, whatever model commit and splitting version it has: the two values are only for a
    new one. Decided under the write lock, so a scan that rebuilds meanwhile is not undone.
    """
    kb_dir = Path(kb_dir)
    kb_dir.mkdir(parents=True, exist_ok=True)
    wanted = {"model_revision": model_revision, "chunker_version": chunker_version}
    try:
        return _open_writer(kb_dir / DB_NAME, wanted, check, keep)
    except sqlite3.DatabaseError as error:
        if not is_corrupt(error):
            raise
    # The index only repeats the files, so nothing is lost. Only its own files are removed.
    for suffix in ("", "-wal", "-shm", "-journal"):
        (kb_dir / (DB_NAME + suffix)).unlink(missing_ok=True)
    return _open_writer(kb_dir / DB_NAME, wanted, check, keep)


def _open_writer(path: Path, wanted: dict[str, str], check: bool, keep: bool) -> sqlite3.Connection:
    existed = path.is_file()
    conn = _connect(path)
    try:
        _version(conn)  # a newer database is refused before anything is changed
        conn.execute("PRAGMA journal_mode = WAL")
        conn.execute("PRAGMA synchronous = NORMAL")
        if check and existed and conn.execute("PRAGMA quick_check(1)").fetchone()[0] != "ok":
            error = sqlite3.DatabaseError("quick_check failed")
            error.sqlite_errorname = "SQLITE_CORRUPT"
            raise error
        with transaction(conn):
            # Read again under the write lock: another process may have written meanwhile.
            fits = _version(conn) == SCHEMA_VERSION and all(
                meta(conn, k) is not None if keep else meta(conn, k) == v for k, v in wanted.items()
            )
            if not fits:
                _create(conn, wanted)
        purge(conn)
    except BaseException:
        conn.close()
        raise
    return conn


def _last_id(conn: sqlite3.Connection) -> int:
    if not conn.execute("SELECT 1 FROM sqlite_master WHERE name = 'sqlite_sequence'").fetchone():
        return 0
    row = conn.execute("SELECT seq FROM sqlite_sequence WHERE name = 'chunks'").fetchone()
    return row[0] if row else 0


def _create(conn: sqlite3.Connection, wanted: dict[str, str]) -> None:
    # A rebuild must not give out the ids of the passages it drops: a process still computing
    # vectors of the old ones would put them on new text. The clock covers a removed database.
    first = max(_last_id(conn), int(time.time() * 1000))
    for table in _DROP:
        conn.execute(f"DROP TABLE IF EXISTS {table}")
    for statement in _TABLES:
        conn.execute(statement)
    conn.execute("INSERT INTO sqlite_sequence (name, seq) VALUES ('chunks', ?)", (first,))
    if sqlite3.sqlite_version_info >= SECURE_DELETE_SQLITE:
        conn.execute("INSERT INTO passages_fts (passages_fts, rank) VALUES ('secure-delete', 1)")
    conn.executemany("INSERT INTO meta VALUES (?, ?)", wanted.items())
    conn.execute(f"PRAGMA user_version = {SCHEMA_VERSION}")


def open_reader(kb_dir: Path) -> sqlite3.Connection:
    """Open an existing index for searching; nothing is ever rebuilt here."""
    path = Path(kb_dir) / DB_NAME
    if not path.is_file():
        raise contracts.KbError("no_knowledge_base")
    with reading():
        conn = _connect(path)
        try:
            if _version(conn) != SCHEMA_VERSION:
                raise contracts.KbError("no_knowledge_base")
            conn.execute("PRAGMA query_only = ON")
            # Word search reads much of a large index; mapped memory saves a fifth of its time.
            conn.execute("PRAGMA mmap_size = 2000000000")
        except BaseException:
            conn.close()
            raise
    return conn


def _delete_file(conn: sqlite3.Connection, file_id: int) -> None:
    # One row at a time: with `rowid IN (...)` FTS5 reads the whole index for each file.
    conn.executemany(
        "DELETE FROM passages_fts WHERE rowid = ?",
        conn.execute("SELECT id FROM chunks WHERE file_id = ?", (file_id,)).fetchall(),
    )
    # Passages and vectors follow by the foreign keys.
    conn.execute("DELETE FROM files WHERE id = ?", (file_id,))
    in_place = conn.execute(
        "SELECT 1 FROM passages_fts_config WHERE k = 'secure-delete' AND v = 1"
    ).fetchone()
    if not in_place:
        # Without it a removal only marks the words as deleted; merging drops them.
        conn.execute("INSERT INTO passages_fts (passages_fts) VALUES ('optimize')")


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
    if old is not None:
        purge(conn)


def remove_file(conn: sqlite3.Connection, source_id: str, path: str) -> None:
    with transaction(conn):
        file_id = _file_id(conn, source_id, storable(path))
        if file_id is not None:
            _delete_file(conn, file_id)
    if file_id is not None:
        purge(conn)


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


def store_vectors(
    conn: sqlite3.Connection, vectors: Sequence[tuple[int, bytes]], *, revision: str
) -> bool:
    """Store a batch; a passage removed in the meantime is skipped.

    Nothing is stored, and `False` returned, when the index now belongs to another model commit.
    """
    with transaction(conn):
        if meta(conn, "model_revision") != revision:
            return False
        conn.executemany(
            "INSERT OR REPLACE INTO vectors (chunk_id, v)"
            " SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM chunks WHERE id = ?1)",
            vectors,
        )
    return True


def mark_scanned(conn: sqlite3.Connection) -> None:
    conn.execute(
        "INSERT OR REPLACE INTO meta VALUES ('last_scan_unix_ms', ?)",
        (str(int(time.time() * 1000)),),
    )
    purge(conn)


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
