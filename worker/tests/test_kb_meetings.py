"""Approved meetings and tasks as a source of the index."""

from __future__ import annotations

import copy
import json
import socket
import sqlite3

import pytest

from bbb_worker import models
from bbb_worker.kb import chunk, contracts, db, meetings, search

from .kb_index_support import open_index
from .test_kb_chunk import WORDS

MEETING = {
    "id": "m1",
    "title": "Motor choice",
    "date": "2026-12-01",
    "summary": "We talked about the drive.",
    "items": [
        {
            "type": "decision",
            "text": "Use the brushless motor",
            "details": None,
            "assignees": [],
            "due": None,
            "done": False,
        },
        {
            "type": "task",
            "text": "Order the gearbox",
            "details": "Two pieces",
            "assignees": ["Alex Example"],
            "due": "2026-12-08",
            "done": False,
        },
    ],
    "corrections": [],
    "transcript": [
        {"speaker": "Alex", "start_ms": 1000, "text": "Maybe a brushless motor."},
        {"speaker": "Sam", "start_ms": 190_000, "text": "The gearbox is expensive."},
    ],
}


def meeting(**changes):
    return {**copy.deepcopy(MEETING), **changes}


@pytest.fixture
def conn(tmp_path):
    conn = open_index(tmp_path)
    yield conn
    conn.close()


def sync(conn, *found):
    meetings.sync(conn, list(found), lambda: WORDS)


def stored(conn):
    return conn.execute(
        "SELECT f.path, f.kind, f.meeting_id, c.location, c.weight, c.text, c.id"
        " FROM files f JOIN chunks c ON c.file_id = f.id ORDER BY c.id"
    ).fetchall()


def found(conn, question, allowed=("m1",)):
    return search.Searcher(conn, allowed_meetings=allowed).search(question)


def test_report_tasks_and_transcript_become_passages(conn):
    sync(conn, meeting())
    rows = stored(conn)
    by_location = {row[3]: row for row in rows}
    assert by_location["decision"][4] == meetings.DECISION_WEIGHT
    assert by_location["summary"][4] == 1.0
    assert by_location["transcript, minutes 0-3"][4] == 1.0
    task = by_location["task"]
    assert task[0] == "Motor choice (m1), tasks"
    assert task[1:3] == ("task", "m1")
    assert task[5] == (
        "Task (open): Order the gearbox\nTwo pieces\nAssigned to: Alex Example\nDue: 2026-12-08"
    )
    assert {p["kind"] for p in found(conn, "gearbox")} == {"meeting", "task"}


def test_a_decision_outranks_talk_about_the_same_thing(conn):
    sync(conn, meeting())
    assert found(conn, "brushless motor")[0]["location"] == "decision"


def test_a_meeting_outside_the_allowed_list_is_not_found(conn):
    sync(conn, meeting())
    assert found(conn, "gearbox", allowed=()) == []
    assert found(conn, "gearbox", allowed=("other",)) == []


def test_an_unchanged_meeting_is_not_written_again(conn):
    sync(conn, meeting())
    before = stored(conn)
    meetings.sync(conn, [meeting()], lambda: pytest.fail("nothing to split"))
    assert stored(conn) == before


def test_a_deleted_meeting_leaves_the_index_and_documents_stay(conn):
    db.replace_file(conn, "s1", "plan.txt", [db.NewPassage("gearbox plan", "line 1")])
    sync(conn, meeting(), meeting(id="m2"))
    sync(conn, meeting(id="m2"))
    assert {row[2] for row in stored(conn)} == {None, "m2"}
    meetings.sync(conn, [], lambda: pytest.fail("removing needs no model"))
    assert [row[0] for row in stored(conn)] == ["plan.txt"]


def test_excluded_text_leaves_the_index_even_without_the_model(conn, tmp_path):
    secret = {"speaker": "Sam", "start_ms": 5000, "text": "quetzalcoatl"}
    sync(conn, meeting(transcript=[*MEETING["transcript"], secret]))
    assert found(conn, "quetzalcoatl")

    def missing():
        raise contracts.KbError("model_missing")

    with pytest.raises(contracts.KbError, match="model_missing"):
        meetings.sync(conn, [meeting()], missing)
    assert found(conn, "quetzalcoatl") == []
    for file in tmp_path.glob(db.DB_NAME + "*"):
        assert b"quetzalcoatl" not in file.read_bytes()


def test_a_correction_carries_its_own_date_and_weight(conn):
    correction = {"date": "2026-12-05", "text": "Use the stepper motor instead"}
    sync(conn, meeting(corrections=[correction]))
    passage = found(conn, "stepper motor")[0]
    assert passage["date"] == "2026-12-05"
    assert passage["location"] == "correction"
    assert passage["text"] == "Correction 2026-12-05: Use the stepper motor instead"


def _request(tmp_path, export):
    path = tmp_path / "export.json"
    path.write_text(export if isinstance(export, str) else json.dumps(export), encoding="utf-8")
    return {
        "version": 1,
        "op": "meetings",
        "kb_dir": str(tmp_path / "kb"),
        "meetings_path": str(path),
    }


def test_run_indexes_without_any_network(tmp_path, monkeypatch):
    def refuse(*_args, **_kwargs):
        raise AssertionError("network used")

    monkeypatch.setattr(socket.socket, "connect", refuse)
    monkeypatch.setattr(models, "local_path", lambda _key: tmp_path)
    monkeypatch.setattr(chunk, "load_tokenizer", lambda _dir: WORDS)
    meetings.run(_request(tmp_path, {"version": 1, "meetings": [meeting()]}))
    reader = db.open_reader(tmp_path / "kb")
    assert db.counts(reader)["files"] == 2
    reader.close()


def test_run_creates_nothing_without_meetings(tmp_path):
    meetings.run(_request(tmp_path, {"version": 1, "meetings": []}))
    assert not (tmp_path / "kb").exists()


@pytest.mark.parametrize(
    "export",
    ["{secret", {"version": 2, "meetings": []}, {"version": 1, "meetings": [{"id": "secret"}]}],
)
def test_a_bad_export_is_one_code_without_its_content(tmp_path, export):
    with pytest.raises(contracts.KbError) as error:
        meetings.run(_request(tmp_path, export))
    assert error.value.code == "bad_request"
    assert error.value.__cause__ is None and error.value.__suppress_context__


def _document(kb_dir, revision, version):
    conn = open_index(kb_dir, revision=revision, chunker=version)
    db.replace_file(conn, "s1", "plan.txt", [db.NewPassage("gearbox plan", "line 1")])
    conn.close()


def _paths(kb_dir):
    reader = db.open_reader(kb_dir)
    paths = {row[0] for row in reader.execute("SELECT path FROM files")}
    versions = db.meta(reader, "model_revision"), db.meta(reader, "chunker_version")
    reader.close()
    return paths, versions


@pytest.mark.parametrize("found", [[], [meeting()]])
@pytest.mark.parametrize(
    ("revision", "version", "model"),
    [
        (models.MODELS["search"].revision, "1", False),
        (models.MODELS["search"].revision, "1-approx", True),
        ("older-commit", "0", True),
    ],
)
def test_documents_survive_a_meetings_run(tmp_path, monkeypatch, found, revision, version, model):
    def local_path(_key):
        if not model:
            raise models.ModelMissing("not downloaded")
        return tmp_path

    monkeypatch.setattr(models, "local_path", local_path)
    monkeypatch.setattr(chunk, "load_tokenizer", lambda _dir: WORDS)
    _document(tmp_path / "kb", revision, version)
    meetings.run(_request(tmp_path, {"version": 1, "meetings": found}))
    paths, versions = _paths(tmp_path / "kb")
    assert "plan.txt" in paths
    assert len(paths) == (3 if found else 1)
    assert versions == (revision, version)


def test_a_new_index_without_the_model_is_marked_approximate(tmp_path, monkeypatch):
    def missing(_key):
        raise models.ModelMissing("not downloaded")

    monkeypatch.setattr(models, "local_path", missing)
    meetings.run(_request(tmp_path, {"version": 1, "meetings": [meeting()]}))
    paths, versions = _paths(tmp_path / "kb")
    assert len(paths) == 2
    assert versions[1] == f"{chunk.CHUNK_VERSION}-approx"


@pytest.mark.parametrize("failure", ["denied", "SQLITE_BUSY", "SQLITE_LOCKED"])
def test_a_busy_index_is_reported_as_busy(tmp_path, monkeypatch, failure):
    def fail(*_args, **_kwargs):
        if failure == "denied":
            raise PermissionError("secret")
        error = sqlite3.OperationalError("secret")
        error.sqlite_errorname = failure
        raise error

    monkeypatch.setattr(db, "open_writer", fail)
    monkeypatch.setattr(models, "local_path", lambda _key: tmp_path)
    monkeypatch.setattr(chunk, "load_tokenizer", lambda _dir: WORDS)
    with pytest.raises(contracts.KbError, match="index_busy"):
        meetings.run(_request(tmp_path, {"version": 1, "meetings": [meeting()]}))


def test_a_scan_that_rebuilds_meanwhile_is_not_undone(tmp_path, monkeypatch):
    revision = models.MODELS["search"].revision
    _document(tmp_path / "kb", revision, "1")
    # What was read before the scan rebuilt the index without "-approx".
    monkeypatch.setattr(meetings, "_index_versions", lambda _dir: (revision, "1-approx"))
    meetings.run(_request(tmp_path, {"version": 1, "meetings": [meeting()]}))
    paths, versions = _paths(tmp_path / "kb")
    assert "plan.txt" in paths
    assert versions == (revision, "1")
