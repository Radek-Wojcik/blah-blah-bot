"""The scan of a project from its folders to its index."""

import json
import os
import shutil
import sys

import pytest

from bbb_worker import cli, models, protocol, schema
from bbb_worker.kb import brief, contracts, db, embed, sandbox, scan, search, walk
from bbb_worker.kb.parse_text import ReadError

from .kb_index_support import WordEmbedder


@pytest.fixture(autouse=True)
def environment(monkeypatch):
    """No downloaded model, and the temporary folder is allowed as a source."""

    def missing(key):
        raise models.ModelMissing(key)

    monkeypatch.setattr(models, "local_path", missing)
    monkeypatch.setattr(walk, "forbidden_folders", lambda: ())
    monkeypatch.setattr(embed, "load_embedder", lambda: None)


@pytest.fixture
def events(monkeypatch):
    out = []

    def emit(event, **fields):
        if event == "kb":
            schema.validate("knowledge-event", {"event": event, **fields})
        out.append({"event": event, **fields})

    monkeypatch.setattr(protocol, "emit", emit)
    return out


@pytest.fixture
def reads(monkeypatch):
    """The names of the files that were opened."""
    names = []
    real = sandbox.Sandbox.read

    def read(self, root, path):
        names.append(path.name)
        return real(self, root, path)

    monkeypatch.setattr(sandbox.Sandbox, "read", read)
    return names


@pytest.fixture
def project(tmp_path):
    docs = tmp_path / "docs"
    (docs / "sub").mkdir(parents=True)
    (docs / "power.md").write_text("# Power\nThe board uses a quokka regulator.\n", "utf-8")
    (docs / "sub" / "motor.txt").write_text("The motor is a zanzibar stepper.\n", "utf-8")
    return tmp_path


def _source(path, source_id="s1", **more):
    fields = {"id": source_id, "path": str(path), "kind": "folder"}
    return {**fields, "index_only": False, "exclude": [], **more}


def _request(project, *sources, op="scan"):
    sources = list(sources) or [_source(project / "docs")]
    return {"version": 1, "op": op, "kb_dir": str(project / "kb"), "sources": sources}


def _scan(project, *sources):
    scan.run(_request(project, *sources))


def _find(project, question):
    conn = db.open_reader(project / "kb")
    try:
        return [p["file"] for p in search.Searcher(conn).search(question)]
    finally:
        conn.close()


def _files(project):
    conn = db.open_reader(project / "kb")
    try:
        return sorted(p for (p,) in conn.execute("SELECT path FROM files"))
    finally:
        conn.close()


def _status(project, events):
    events.clear()
    scan.status({"kb_dir": str(project / "kb")})
    assert events[0]["kind"] == "status"
    skipped = [f for e in events[1:] for f in e["data"]["files"]]
    assert {e["kind"] for e in events[1:]} == {"skipped"}
    return events[0]["data"], {f["file"]: f["reason"] for f in skipped}


def test_a_scan_reads_words_first_and_computes_vectors_after(project, events, monkeypatch):
    monkeypatch.setattr(embed, "load_embedder", WordEmbedder)
    (project / "docs" / "photo.png").write_bytes(b"png")
    (project / "docs" / ".env").write_text("TOKEN=1", "utf-8")
    request = project / "request.json"
    request.write_text(json.dumps(_request(project)), "utf-8")
    monkeypatch.setattr("sys.stdout", sys.stdout)
    monkeypatch.setattr(os, "environ", dict(os.environ))

    assert cli.main(["kb", "scan", "--request", str(request)]) == 0

    assert events[-1] == {"event": "done", "step": "kb"}
    phases = [e["data"]["phase"] for e in events[:-1]]
    assert phases == sorted(phases, reverse=True) and set(phases) == {"words", "meaning"}
    assert events[-2]["data"] == {"phase": "meaning", "done": 2, "total": 2}
    assert _find(project, "quokka regulator")[0] == "power.md"
    counts, skipped = _status(project, events)
    assert (counts["files"], counts["chunks"], counts["embedded_chunks"]) == (2, 2, 2)
    assert counts["last_scan_unix_ms"]
    assert skipped == {".env": "secret", "photo.png": "unsupported"}


def test_a_rescan_reads_only_what_changed(project, events, reads):
    _scan(project)
    assert sorted(reads) == ["motor.txt", "power.md"]
    reads.clear()
    _scan(project)
    _scan(project, _source(project / "docs", index_only=True))
    assert reads == []
    conn = db.open_reader(project / "kb")
    assert conn.execute("SELECT DISTINCT index_only FROM files").fetchall() == [(1,)]
    conn.close()

    (project / "docs" / "power.md").write_text("Now it is a wombat converter.\n", "utf-8")
    (project / "docs" / "sub" / "motor.txt").unlink()
    _scan(project)

    assert reads == ["power.md"]
    assert _files(project) == ["power.md"]
    assert _find(project, "quokka") == [] == _find(project, "zanzibar")
    assert _find(project, "wombat") == ["power.md"]


def test_excluded_files_and_removed_sources_leave_the_index(project, events):
    other = project / "other"
    other.mkdir()
    (other / "note.txt").write_text("A numbat note.\n", "utf-8")
    docs = _source(project / "docs")
    _scan(project, docs, _source(other, "s2"))

    _scan(project, _source(project / "docs", exclude=["sub"]))

    assert _files(project) == ["power.md"]


def test_a_source_that_cannot_be_reached_keeps_its_index(project, events):
    _scan(project)
    shutil.move(project / "docs", project / "away")

    _scan(project)

    assert _files(project) == ["power.md", "sub/motor.txt"]
    assert _status(project, events)[1] == {".": "unreadable"}

    # An exclusion still applies while the drive is away.
    _scan(project, _source(project / "docs", exclude=["SUB"]))
    assert _files(project) == ["power.md"]


def test_a_folder_that_cannot_be_listed_keeps_its_index(project, events, monkeypatch):
    _scan(project)
    real = os.scandir

    def scandir(path):
        if os.fspath(path).endswith("sub"):
            raise PermissionError("denied")
        return real(path)

    monkeypatch.setattr(os, "scandir", scandir)
    _scan(project)

    assert _files(project) == ["power.md", "sub/motor.txt"]
    assert _status(project, events)[1] == {"sub/": "unreadable"}


def test_too_many_files_remove_nothing_unseen(project, events, monkeypatch):
    _scan(project)
    monkeypatch.setattr(walk, "MAX_FILES", 1)

    _scan(project)

    assert _files(project) == ["power.md", "sub/motor.txt"]
    assert _status(project, events)[1] == {".": "too_large"}


def test_meetings_are_not_files_of_a_source(project, events):
    _scan(project)
    conn = db.open_writer(
        project / "kb",
        model_revision=models.MODELS["search"].revision,
        chunker_version=f"{scan.chunk.CHUNK_VERSION}-approx",
    )
    db.replace_file(
        conn, "meetings", "Kickoff", [db.NewPassage("t", "")], kind="meeting", meeting_id="m1"
    )
    conn.close()

    _scan(project)

    assert "Kickoff" in _files(project)


@pytest.mark.parametrize(
    ("reason", "kept", "retried"), [("unreadable", True, True), ("corrupt", False, False)]
)
def test_a_changed_file_that_cannot_be_read(project, events, monkeypatch, reason, kept, retried):
    _scan(project)
    (project / "docs" / "power.md").write_text("changed and longer than it was before\n" * 3)
    opened = []

    def read(self, root, path):
        opened.append(path.name)
        raise ReadError(reason)

    monkeypatch.setattr(sandbox.Sandbox, "read", read)
    _scan(project)
    assert ("power.md" in _files(project)) is kept
    _scan(project)

    assert len(opened) == (2 if retried else 1)
    assert _status(project, events)[1] == {"power.md": reason}


def test_a_stopped_scan_continues_where_it_was(project, events, reads, monkeypatch):
    real = db.replace_file

    def stop_after_one(*args, **kwargs):
        real(*args, **kwargs)
        monkeypatch.setattr(db, "replace_file", stop)

    def stop(*args, **kwargs):
        raise KeyboardInterrupt

    monkeypatch.setattr(db, "replace_file", stop_after_one)
    with pytest.raises(KeyboardInterrupt):
        _scan(project)
    monkeypatch.setattr(db, "replace_file", real)
    assert len(_files(project)) == 1
    reads.clear()

    _scan(project)

    assert len(reads) == 1 and len(_files(project)) == 2


def test_the_index_is_split_again_once_the_model_is_there(project, events, reads, monkeypatch):
    _scan(project)
    monkeypatch.setattr(models, "local_path", lambda key: project)
    monkeypatch.setattr(scan.chunk, "load_tokenizer", lambda _: scan.chunk.ApproximateTokenizer())
    reads.clear()
    _scan(project)
    assert len(reads) == 2

    # Removing the model later keeps what was split with it.
    def missing(key):
        raise models.ModelMissing(key)

    monkeypatch.setattr(models, "local_path", missing)
    reads.clear()
    _scan(project)
    assert reads == []


def test_long_text_is_split_within_the_limit_without_the_model():
    tokenizer = scan.chunk.ApproximateTokenizer()
    blocks = [scan.chunk.Block("zażółć gęślą jaźń 12345,67 " * 2000)]
    parts = scan.chunk.chunk(blocks, tokenizer)
    assert len(parts) > 1
    assert all(len(tokenizer.encode(p.text).ids) <= scan.chunk.MAX_TOKENS for p in parts)


def test_preview_counts_and_creates_nothing(project, events):
    (project / "docs" / "photo.png").write_bytes(b"png")

    scan.preview(_request(project, _source(project / "docs"), _source(project / "gone", "s2")))

    data = events[-1]["data"]
    assert data["files"] == 2 and data["pages"] == 2 and data["bytes"] > 0
    assert data["skipped"] == [
        {"reason": "unreadable", "count": 1},
        {"reason": "unsupported", "count": 1},
    ]
    assert not (project / "kb").exists()


def test_status_without_an_index_creates_nothing(project, events):
    with pytest.raises(contracts.KbError) as error:
        scan.status({"kb_dir": str(project / "kb")})
    assert error.value.code == "no_knowledge_base"
    assert not (project / "kb").exists()


def test_an_index_held_by_a_search_is_reported_as_busy(project, events, monkeypatch):
    def held(*args, **kwargs):
        raise PermissionError("in use")

    monkeypatch.setattr(db, "open_writer", held)
    with pytest.raises(contracts.KbError) as error:
        _scan(project)
    assert error.value.code == "index_busy"


def test_a_scan_without_sources_empties_the_index_and_the_summary(project, events):
    _scan(project)
    kb_dir = project / "kb"
    request = {**_request(project), "allowed_meetings": [], "language": "en"}
    conn = db.open_reader(kb_dir)
    try:
        keys = [d.key for d in brief.documents(conn, request)]
    finally:
        conn.close()
    (kb_dir / brief.BRIEF_FILE).write_text("The motor is a zanzibar stepper.", "utf-8")
    (kb_dir / brief.STATE_FILE).write_text(json.dumps({"keys": keys}), "utf-8")

    scan.run(request)
    assert (kb_dir / brief.BRIEF_FILE).is_file(), "nothing was removed, so it stays"

    emptied = {**request, "sources": []}
    schema.validate("knowledge-request", emptied)
    scan.run(emptied)

    assert _files(project) == [] and _find(project, "zanzibar") == []
    assert not (kb_dir / brief.BRIEF_FILE).exists()


def test_a_rescan_that_only_removes_files_reports_its_progress(project, events):
    _scan(project)
    (project / "docs" / "power.md").unlink()
    (project / "docs" / "sub" / "motor.txt").unlink()
    events.clear()

    _scan(project)

    words = [e["data"] for e in events if e.get("kind") == "progress"]
    assert words[-1] == {"phase": "words", "done": 2, "total": 2}
    assert all(w["total"] == 2 for w in words)
