"""The index database: replacing files, versions, and surviving a killed process."""

import sqlite3
import subprocess
import sys
from pathlib import Path

import pytest

from bbb_worker.kb import contracts, db, embed, search

from .kb_index_support import REVISION, WordEmbedder, add, open_index

WORKER = Path(__file__).resolve().parents[1]


def _fts_rows(conn):
    return conn.execute("SELECT count(*) FROM passages_fts").fetchone()[0]


def _healthy(conn):
    assert conn.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
    assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
    conn.execute("INSERT INTO passages_fts (passages_fts) VALUES ('integrity-check')")
    assert _fts_rows(conn) == db.counts(conn)["chunks"]


def test_a_file_is_replaced_and_removed_with_all_its_rows(tmp_path):
    conn = open_index(tmp_path)
    add(conn, "a.md", "alpha one", "alpha two", size=10, mtime_ns=5, digest="d")
    add(conn, "b.md", "beta")
    embed.embed_pending(conn, WordEmbedder())
    add(conn, "a.md", "alpha new")
    assert db.counts(conn) == {
        "files": 2,
        "chunks": 2,
        "embedded_chunks": 1,
        "last_scan_unix_ms": None,
    }
    assert [t for _, t in db.pending_chunks(conn, 10)] == ["alpha new"]
    assert db.file_states(conn)["s1", "a.md"] == (0, 0, "", False)
    db.remove_file(conn, "s1", "a.md")
    db.mark_scanned(conn)
    counts = db.counts(conn)
    assert (counts["files"], counts["chunks"], counts["embedded_chunks"]) == (1, 1, 1)
    assert counts["last_scan_unix_ms"] > 0
    _healthy(conn)


def test_a_failed_replacement_keeps_the_earlier_passages(tmp_path):
    conn = open_index(tmp_path)
    add(conn, "a.md", "old text")

    def broken():
        yield db.NewPassage("half", "line 1")
        raise RuntimeError("reader failed")

    with pytest.raises(RuntimeError):
        db.replace_file(conn, "s1", "a.md", broken())
    assert [t for _, t in db.pending_chunks(conn, 10)] == ["old text"]
    _healthy(conn)


def test_a_vector_of_a_removed_passage_is_not_stored_or_reused(tmp_path):
    conn = open_index(tmp_path)
    add(conn, "a.md", "old")
    ((old_id, _),) = db.pending_chunks(conn, 10)
    add(conn, "a.md", "new")
    assert db.store_vectors(conn, [(old_id, b"\x01")], revision=REVISION)
    assert db.counts(conn)["embedded_chunks"] == 0
    assert db.pending_chunks(conn, 10)[0][0] != old_id


@pytest.mark.parametrize("change", [{"revision": "other"}, {"chunker": "2"}])
def test_another_model_or_splitting_builds_the_index_again(tmp_path, change):
    conn = open_index(tmp_path)
    add(conn, "a.md", "text")
    conn.close()
    conn = open_index(tmp_path)
    assert db.counts(conn)["chunks"] == 1
    conn.close()
    conn = open_index(tmp_path, **change)
    assert db.counts(conn)["files"] == 0
    _healthy(conn)


def test_a_newer_database_is_refused_and_left_alone(tmp_path):
    conn = open_index(tmp_path)
    add(conn, "a.md", "text")
    conn.execute(f"PRAGMA user_version = {db.SCHEMA_VERSION + 1}")
    conn.close()
    before = (tmp_path / db.DB_NAME).read_bytes()
    for opener in (open_index, db.open_reader):
        with pytest.raises(contracts.KbError) as error:
            opener(tmp_path)
        assert error.value.code == "newer_database"
    assert (tmp_path / db.DB_NAME).read_bytes() == before


def test_searching_needs_an_index_and_creates_nothing(tmp_path):
    with pytest.raises(contracts.KbError) as error:
        db.open_reader(tmp_path)
    assert error.value.code == "no_knowledge_base"
    assert list(tmp_path.iterdir()) == []
    open_index(tmp_path).close()
    with pytest.raises(sqlite3.OperationalError):
        add(db.open_reader(tmp_path), "a.md", "text")


# Dies without any cleanup, in the middle of a transaction or between two vector batches.
_KILLED = """
import os, sys
from bbb_worker.kb import db, embed
from tests.kb_index_support import WordEmbedder, add, open_index

conn = open_index(sys.argv[1])
if sys.argv[2] == "write":
    add(conn, "a.md", "first version")

    def passages():
        for i in range(2000):
            yield db.NewPassage("second version " * 100, str(i))
        os._exit(9)

    db.replace_file(conn, "s1", "a.md", passages())
else:
    add(conn, "a.md", *[f"passage {i}" for i in range(embed.COMMIT_SIZE * 2)])

    class Dies(WordEmbedder):
        calls = 0

        def embed(self, texts):
            self.calls += 1
            if self.calls == 2:
                os._exit(9)
            return super().embed(texts)

    embed.embed_pending(conn, Dies())
"""


def _kill(tmp_path, what):
    env_path = str(WORKER / "src")
    code = f"import sys; sys.path[:0] = [{env_path!r}, {str(WORKER)!r}]\n" + _KILLED
    done = subprocess.run([sys.executable, "-B", "-c", code, str(tmp_path), what], check=False)
    assert done.returncode == 9


def test_a_process_killed_while_writing_leaves_the_earlier_version(tmp_path):
    _kill(tmp_path, "write")
    conn = open_index(tmp_path)
    assert [t for _, t in db.pending_chunks(conn, 10)] == ["first version"]
    _healthy(conn)


def test_a_process_killed_while_embedding_continues_where_it_stopped(tmp_path):
    _kill(tmp_path, "embed")
    conn = open_index(tmp_path)
    assert db.counts(conn)["embedded_chunks"] == embed.COMMIT_SIZE
    _healthy(conn)
    seen = []
    stored = embed.embed_pending(conn, WordEmbedder(), progress=lambda *p: seen.append(p))
    assert stored == embed.COMMIT_SIZE
    assert seen == [(embed.COMMIT_SIZE * 2, embed.COMMIT_SIZE * 2)]


# Words that occur in no file of SQLite and in no other passage. The word index stores three-letter
# pieces, shortened by what they share with the one before: a Greek word of three letters shares
# nothing with the Latin ones, so its bytes show whether the index still holds it.
INDEX_PIECE = "ψξζ"
SECRET_TEXT = "Zyxqvantar Wolumbrix ψξζ haslo "
SECRET_NAME = "kvorplax.md"
SECRET_VECTOR = bytes(range(65, 91)) * 4


def _bytes_of_the_index(folder):
    return b"".join(p.read_bytes() for p in sorted(folder.iterdir()))


def _left_behind(folder, conn):
    raw = _bytes_of_the_index(folder)
    words = ("zyxqvantar", "Zyxqvantar", "wolumbrix", "kvorplax", INDEX_PIECE)
    traces = [word for word in words if word.encode() in raw]
    if SECRET_VECTOR in raw:
        traces.append("vector")
    conn.execute("INSERT INTO passages_fts (passages_fts) VALUES ('integrity-check')")
    return traces


def _index_with_a_secret(folder):
    conn = open_index(folder)
    for i in range(30):
        add(conn, f"other{i}.md", "an ordinary passage about the gearbox " * 20)
    add(conn, SECRET_NAME, *[SECRET_TEXT * 40] * 5)
    ids = [i for i, text in db.pending_chunks(conn, 100) if "Zyxqvantar" in text]
    db.store_vectors(conn, [(i, SECRET_VECTOR) for i in ids], revision=REVISION)
    db.purge(conn)
    assert b"Zyxqvantar" in _bytes_of_the_index(folder)
    assert SECRET_VECTOR in _bytes_of_the_index(folder)
    return conn


@pytest.mark.parametrize("sqlite_is", ["current", "too old for FTS5 secure-delete"])
@pytest.mark.parametrize("removal", ["remove", "replace", "rebuild"])
def test_removed_text_leaves_no_bytes_behind(tmp_path, monkeypatch, removal, sqlite_is):
    if sqlite_is != "current":
        monkeypatch.setattr(db, "SECURE_DELETE_SQLITE", (99, 0, 0))
    conn = _index_with_a_secret(tmp_path)
    if removal == "remove":
        db.remove_file(conn, "s1", SECRET_NAME)
    elif removal == "replace":
        add(conn, SECRET_NAME, "nothing private")
        db.remove_file(conn, "s1", SECRET_NAME)
    else:
        conn.close()
        conn = open_index(tmp_path, chunker="2")
    # While the connection is open: nothing relies on closing it.
    assert _left_behind(tmp_path, conn) == []


def test_a_replaced_text_is_gone_while_the_file_stays(tmp_path):
    conn = _index_with_a_secret(tmp_path)
    add(conn, SECRET_NAME, "nothing private")
    raw = _bytes_of_the_index(tmp_path)
    assert b"Zyxqvantar" not in raw and b"wolumbrix" not in raw and SECRET_VECTOR not in raw


def test_a_search_in_progress_delays_the_emptying_of_the_log(tmp_path, monkeypatch):
    monkeypatch.setattr(db, "PURGE_WAIT_MS", 50)
    conn = _index_with_a_secret(tmp_path)
    reader = db.open_reader(tmp_path)
    reader.execute("BEGIN")
    reader.execute("SELECT count(*) FROM chunks").fetchone()
    db.remove_file(conn, "s1", SECRET_NAME)
    assert db.purge(conn) is False
    reader.execute("COMMIT")
    db.mark_scanned(conn)
    assert b"Zyxqvantar" not in _bytes_of_the_index(tmp_path)


def _damage_header(path):
    path.write_bytes(b"this is not a database " * 200)


def _damage_pages(path):
    raw = bytearray(path.read_bytes())
    raw[4096:] = bytes([0x5A]) * (len(raw) - 4096)
    path.write_bytes(bytes(raw))


@pytest.mark.parametrize("damage", [_damage_header, _damage_pages])
def test_a_damaged_database_is_reported_and_built_again(tmp_path, damage):
    conn = open_index(tmp_path)
    for i in range(50):
        add(conn, f"{i}.md", "some text " * 100)
    conn.close()
    damage(tmp_path / db.DB_NAME)
    with pytest.raises(contracts.KbError) as error:
        reader = db.open_reader(tmp_path)
        try:
            search.Searcher(reader).search("text")
        finally:
            reader.close()
    assert error.value.code == "no_knowledge_base"
    conn = open_index(tmp_path)
    assert db.counts(conn)["chunks"] == 0
    add(conn, "a.md", "fresh")
    _healthy(conn)


def test_a_locked_database_is_not_taken_for_a_damaged_one(tmp_path, monkeypatch):
    conn = open_index(tmp_path)
    add(conn, "a.md", "text")
    conn.execute("BEGIN IMMEDIATE")
    monkeypatch.setattr(db, "BUSY_SECONDS", 0)
    with pytest.raises(sqlite3.OperationalError):
        open_index(tmp_path)
    conn.execute("COMMIT")
    assert db.counts(conn)["chunks"] == 1


@pytest.mark.parametrize("removed", [False, True])
def test_a_rebuilt_index_never_reuses_a_passage_id(tmp_path, monkeypatch, removed):
    monkeypatch.setattr(db.time, "time", lambda: 1000.0)
    conn = open_index(tmp_path)
    add(conn, "a.md", "one", "two")
    old = [i for i, _ in db.pending_chunks(conn, 10)]
    conn.close()
    if removed:
        (tmp_path / db.DB_NAME).unlink()
        monkeypatch.setattr(db.time, "time", lambda: 2000.0)
    conn = open_index(tmp_path, chunker="2")
    add(conn, "b.md", "new")
    assert db.pending_chunks(conn, 10)[0][0] > max(old)


def test_vectors_of_another_model_commit_are_not_stored(tmp_path):
    conn = open_index(tmp_path, revision="newer")
    add(conn, "a.md", "text")
    assert embed.embed_pending(conn, WordEmbedder()) == 0
    ((chunk_id, _),) = db.pending_chunks(conn, 10)
    assert not db.store_vectors(conn, [(chunk_id, b"\x01")], revision=REVISION)
    assert db.counts(conn)["embedded_chunks"] == 0


def test_a_newer_index_written_while_opening_is_left_alone(tmp_path, monkeypatch):
    open_index(tmp_path).close()
    locked = db.transaction

    def newer_app_first(conn):
        other = sqlite3.connect(tmp_path / db.DB_NAME)
        other.execute("PRAGMA user_version = 2")
        other.commit()
        other.close()
        return locked(conn)

    monkeypatch.setattr(db, "transaction", newer_app_first)
    with pytest.raises(contracts.KbError):
        open_index(tmp_path)
    check = sqlite3.connect(tmp_path / db.DB_NAME)
    assert check.execute("PRAGMA user_version").fetchone()[0] == 2
    check.close()
