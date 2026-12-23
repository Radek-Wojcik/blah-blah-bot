"""The knowledge base skeleton: schemas, the `kb` command and the optional search model."""

import json
import os

import jsonschema
import pytest

from bbb_worker import cli, models, protocol, schema
from bbb_worker.kb import contracts

SECRET = "zanzibar-quokka-7731"


@pytest.fixture
def events(monkeypatch):
    out = []
    monkeypatch.setattr(protocol, "emit", lambda event, **f: out.append({"event": event, **f}))
    # `cli.main` replaces stdout and `kb.main` changes the environment.
    monkeypatch.setattr("sys.stdout", __import__("sys").stdout)
    monkeypatch.setattr(os, "environ", dict(os.environ))
    return out


def _request(tmp_path, **fields):
    doc = {"version": 1, "op": "ask", "kb_dir": str(tmp_path), **fields}
    path = tmp_path / "request.json"
    path.write_text(json.dumps(doc), encoding="utf-8")
    return path


def _ask(tmp_path, **more):
    fields = {"question": SECRET, "llm": {"kind": "managed"}, "allowed_meetings": []}
    return _request(tmp_path, **{**fields, **more})


def test_the_schemas_name_the_same_values_as_the_code():
    request = schema.load("knowledge-request")
    assert tuple(request["properties"]["op"]["enum"]) == contracts.OPS
    event = schema.load("knowledge-event")
    assert tuple(event["properties"]["kind"]["enum"]) == contracts.EVENT_KINDS
    text = json.dumps(event)
    for value in (*contracts.SKIP_REASONS, *contracts.MARKS, *contracts.SCAN_PHASES):
        assert f'"{value}"' in text
    for name in ("knowledge-request", "knowledge-event", "knowledge-sources"):
        jsonschema.Draft202012Validator.check_schema(schema.load(name))


def test_events_and_sources_match_their_schemas():
    answer = {"mark": "project", "text": "t", "facts": [{"text": "f", "passage": 0}], "note": None}
    schema.validate("knowledge-event", {"event": "kb", "kind": "answer", "data": answer})
    with pytest.raises(jsonschema.ValidationError):
        bad = {**answer, "mark": "sure"}
        schema.validate("knowledge-event", {"event": "kb", "kind": "answer", "data": bad})
    source = {"id": "s1", "path": "D:\\docs", "kind": "folder", "index_only": False, "exclude": []}
    schema.validate("knowledge-sources", {"version": 1, "sources": [source]})


@pytest.mark.parametrize(
    "op",
    [
        op
        for op, (module, _) in contracts.HANDLERS.items()
        if module not in ("bbb_worker.kb.scan", "bbb_worker.kb.meetings", "bbb_worker.kb.brief")
        and op != "ask"
    ],
)
def test_a_stub_operation_reports_a_code_only(op, tmp_path, events, capsys):
    path = _ask(tmp_path, op=op, sources=[], meetings_path="m.json")
    assert cli.main(["kb", op, "--request", str(path)]) == 1
    assert events == [{"event": "error", "step": "kb", "message": "not_implemented"}]
    assert SECRET not in capsys.readouterr().err


def test_a_rejected_request_is_not_quoted(tmp_path, events, capsys):
    path = _ask(tmp_path, llm={"kind": "cloud"})
    assert cli.main(["kb", "ask", "--request", str(path)]) == 1
    assert events[-1]["message"] == "bad_request"
    out = capsys.readouterr()
    assert SECRET not in out.err + out.out + json.dumps(events)


def test_an_unexpected_failure_hides_its_message_and_gets_no_token(
    tmp_path, events, monkeypatch, capsys
):
    from bbb_worker.answer import engine

    seen = {}

    def explode(request):
        seen.update(os.environ)
        raise RuntimeError(f"cannot read {request['question']}")

    monkeypatch.setattr(engine, "run", explode)
    os.environ["HF_TOKEN"] = "hf_test"
    os.environ["HUGGING_FACE_HUB_TOKEN"] = "hf_test"
    assert cli.main(["kb", "ask", "--request", str(_ask(tmp_path))]) == 1
    assert events[-1]["message"] == "internal"
    assert SECRET not in capsys.readouterr().err
    assert "HF_TOKEN" not in seen and "HUGGING_FACE_HUB_TOKEN" not in seen
    assert seen["HF_HUB_OFFLINE"] == "1"


def test_the_search_model_is_optional_and_lists_its_files():
    spec = models.MODELS["search"]
    assert not spec.gated
    assert spec.patterns and not any("*" in p for p in spec.patterns)
    assert all("search" not in needed for needed in models.STEP_MODELS.values())
