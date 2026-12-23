"""Task descriptions (`details`) and rated status changes (`confidence`, `auto_approved`).
A mock server stands in for the model; nothing here needs a model or a GPU."""

import json

import pytest

from bbb_worker import dedup, draft, prompts, schema
from bbb_worker.steps import extract, read_json, reduce

from .llm_support import (
    FakeLlm,
    by_kind,
    context_doc,
    llm_options,
    make_meeting,
    raw_item,
    raw_status,
    segment,
    transcript_doc,
)
from .test_contracts import FIXTURES, fixture

DONE = "The prototype of the mount is done, I tested it yesterday."
ORDER = "I will order four profiles for the frame."


def run(tmp_path, confidence, *, quote=DONE, details="Four of them, 40x40."):
    def answer(body, n):
        task = raw_item("order profiles", ORDER, "00:00:20")
        task["details"] = f"  {details}  "
        note = raw_item("the mount is ready", DONE, "00:00:10", type="note")
        note["details"] = "Not a task."
        change = raw_status("#12", quote, "00:00:10")
        if confidence is not None:
            change["confidence"] = confidence
        return {"summary": "s", "items": [task, note], "status_changes": [change]}

    handler = by_kind(extraction=answer, summary=lambda b, n: {"summary": "Ok."})
    transcript = transcript_doc(
        [segment(0, 10_000, 18_000, DONE), segment(1, 20_000, 24_000, ORDER)]
    )
    with FakeLlm(handler) as fake:
        m = make_meeting(tmp_path, transcript, context_doc(), llm_options(fake.url))
        extract.run(m)
        reduce.run(m)
    return m


def read_draft(m, name="draft.json"):
    return read_json(m.work_dir / name)


@pytest.mark.parametrize(
    ("confidence", "quote", "decision", "kept"),
    [
        (90, DONE, "approved", 90),
        (89, DONE, "proposed", 89),
        (250, DONE, "approved", 100),
        (-3, DONE, "proposed", 0),
        (100, "Something nobody ever said at all.", "proposed", 100),
        (None, DONE, "proposed", None),
    ],
)
def test_only_a_confident_and_verified_change_is_pre_approved(
    tmp_path, confidence, quote, decision, kept
):
    (proposal,) = read_draft(run(tmp_path, confidence, quote=quote))["status_proposals"]
    assert proposal["decision"] == decision
    assert proposal.get("confidence") == kept
    assert proposal.get("auto_approved", False) is (decision == "approved")
    assert ("auto_approved" in proposal) is (decision == "approved")
    assert proposal["edited"] is False


def test_descriptions_reach_the_draft_for_tasks_only(tmp_path):
    items = {i["type"]: i for i in read_draft(run(tmp_path, 95))["items"]}
    assert items["task"]["details"] == "Four of them, 40x40."
    assert "details" not in items["note"]


@pytest.mark.parametrize("details", ["", "   ", "x" * 3000])
def test_an_empty_description_is_left_out_and_a_long_one_is_cut(tmp_path, details):
    items = read_draft(run(tmp_path, 95, details=details))["items"]
    task = next(i for i in items if i["type"] == "task")
    if details.strip():
        assert len(task["details"]) == dedup.MAX_DETAILS_CHARS
    else:
        assert "details" not in task


def test_reprocessing_overwrites_an_untouched_automatic_approval(tmp_path):
    m = run(tmp_path, 95)
    doc = read_draft(m)
    assert draft.write_draft(m.work_dir, doc).name == "draft.json"
    assert not (m.work_dir / "draft.new.json").exists()


def test_reprocessing_keeps_a_withdrawn_automatic_approval(tmp_path):
    m = run(tmp_path, 95)
    doc = read_draft(m)
    withdrawn = json.loads(json.dumps(doc))
    proposal = withdrawn["status_proposals"][0]
    # What the application writes after a click on a pre-approved change.
    proposal.update(decision="proposed", edited=True)
    del proposal["auto_approved"]
    (m.work_dir / "draft.json").write_text(json.dumps(withdrawn), encoding="utf-8")
    assert draft.write_draft(m.work_dir, doc).name == "draft.new.json"


@pytest.mark.parametrize("case", json.loads((FIXTURES / "edit-detection.json").read_bytes()))
def test_edit_detection_agrees_with_the_application(tmp_path, case):
    proposal = {k: case[k] for k in ("decision", "edited", "auto_approved")}
    path = tmp_path / "draft.json"
    path.write_text(json.dumps({"items": [], "status_proposals": [proposal]}), encoding="utf-8")
    assert draft.has_user_edits(path) is case["touched"]


def part(window, start_ms, details, **over):
    item = {
        "type": "task",
        "text": "order the frame profiles",
        "assignee": None,
        "due": None,
        "certainty": {"assignee": "unknown", "due": "unknown"},
        "section": None,
        "relates_to": None,
        "window": window,
        "source": {
            "t_start_ms": start_ms,
            "t_end_ms": start_ms + 1000,
            "verified": True,
            "match": 1.0,
        },
        **over,
    }
    if details is not None:
        item["details"] = details
    return item


def test_duplicates_join_their_distinct_descriptions_in_time_order():
    (merged,) = dedup.merge_duplicates(
        [
            part(2, 30_000, "Then cut them."),
            part(1, 10_000, "Four pieces."),
            part(3, 50_000, "four pieces"),
            part(4, 60_000, None),
        ]
    )
    assert merged["details"] == "Four pieces. Then cut them."
    (long,) = dedup.merge_duplicates([part(1, 10_000, "a" * 900), part(2, 20_000, "b" * 900)])
    assert len(long["details"]) == dedup.MAX_DETAILS_CHARS
    (bare,) = dedup.merge_duplicates([part(1, 10_000, None), part(2, 20_000, None)])
    assert "details" not in bare


def test_a_joint_task_keeps_both_descriptions():
    (merged,) = dedup.merge_joint_tasks(
        [
            part(1, 10_000, "The left side.", assignee="alex"),
            part(1, 10_000, "The right side.", assignee="sam"),
        ]
    )
    assert merged["details"] == "The left side. The right side."


def test_the_prompt_asks_for_descriptions_and_confidence():
    system = prompts.extract_system("pl")
    assert "`details` is for tasks only" in system
    assert "Always return `confidence`" in system


def test_previous_descriptions_are_clipped_and_budgeted_in_the_prompt():
    previous = [
        {"meeting": "2026-11-09", "type": "task", "text": f"task {n}", "details": "d" * 400}
        for n in range(10)
    ]
    user = prompts.extract_user(context_doc(previous_items=previous), "[00:00:01] You: hi")
    lines = [ln for ln in user.splitlines() if "; details: " in ln or "(details: " in ln]
    assert len(lines) == prompts.PREVIOUS_DETAILS_BUDGET // prompts.PREVIOUS_DETAILS_CHARS
    assert "d" * prompts.PREVIOUS_DETAILS_CHARS not in user


def test_old_and_new_documents_match_the_schemas():
    schema.validate("meeting", fixture("meeting.details.valid.json"))
    schema.validate("meeting", fixture("meeting.proposals.valid.json"))
    schema.validate("extraction", fixture("extraction.details.valid.json"))
    schema.validate("extraction", fixture("extraction.status.valid.json"))
    schema.validate("cycle-context", fixture("cycle-context.details.valid.json"))


def test_windows_written_before_the_fields_existed_still_reduce():
    change = {"target": "#12", "status": "done", "reason": "r"}
    change["source"] = {"t_start_ms": 1, "t_end_ms": 2, "verified": True, "match": 1.0}
    (proposal,) = reduce.build_status_proposals([{"status_changes": [change]}], context_doc())[0]
    assert proposal["decision"] == "proposed"
    assert "confidence" not in proposal and "auto_approved" not in proposal
