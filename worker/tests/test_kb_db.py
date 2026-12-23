"""The index database: replacing files, versions, and surviving a killed process."""

import sqlite3
import subprocess
import sys
from pathlib import Path

import pytest

from bbb_worker.kb import contracts, db, embed

from .kb_index_support import WordEmbedder, add, open_index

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
    db.store_vectors(conn, [(old_id, b"\x01")])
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
