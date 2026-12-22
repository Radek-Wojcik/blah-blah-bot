import json
import re

import pytest

from bbb_worker import draft, llm_client, schema
from bbb_worker.steps import extract, read_json, reduce

from .llm_support import (
    FakeLlm,
    by_kind,
    context_doc,
    extraction_for,
    llm_options,
    long_transcript,
    make_meeting,
    segment,
    transcript_doc,
)

MOUNT = "Alex, can you have the mount ready by next Friday?"
PROFILES = "We decided to use aluminium profiles."
BUDGET = "The budget for the supplier is two thousand euro."
BOB = "Bob will send the invoice."
OLD = "Sam checks the old schedule."
SPECIAL = {88: MOUNT, 30: PROFILES, 190: BUDGET, 50: BOB, 120: OLD}  # lines of 10 s: 14:40 ...

RULES = [
    {
        "quote": MOUNT,
        "text": "Alex prepares the monitor mount",
        "fields": {"assignee": "alex", "due": "2026-11-20", "relates_to": "#12"},
    },
    {
        "quote": PROFILES,
        "text": "Use aluminium profiles",
        "fields": {"type": "decision", "relates_to": "does-not-exist"},
    },
    {"quote": BUDGET, "text": "Supplier budget is 2000 euro", "fields": {"type": "budget"}},
    {
        "quote": BOB,
        "text": "Bob sends the invoice",
        "fields": {"assignee": "bob", "due": "2026-11-18"},
    },
    {
        "quote": OLD,
        "text": "Sam checks the schedule",
        "fields": {"assignee": "sam", "due": "2020-01-01"},
    },
]

SECTIONS = [
    {"id": "hardware", "title": "Hardware", "description": "Mounts and profiles"},
    {"id": "money", "title": "Money", "description": "Budgets and invoices"},
    {"id": "planning", "title": "Planning", "description": "Schedules"},
]


def sections_answer(body, n):
    text = body["messages"][1]["content"]
    pick = {"mount": "hardware", "aluminium": "hardware", "budget": "money", "invoice": "money"}
    assignments = []
    for item_id, label in re.findall(r"^(i\d+) \[\w+\] (.*)$", text, re.MULTILINE):
        section = next((v for k, v in pick.items() if k in label.lower()), "planning")
        assignments.append({"item": item_id, "section": section})
    return {"sections": SECTIONS, "assignments": assignments}


def handler(summary=lambda b, n: {"summary": "The meeting in four sentences."}, sections=None):
    return by_kind(
        extraction=extraction_for(RULES),
        summary=summary,
        sections=sections or sections_answer,
        assignments=lambda b, n: {"assignments": []},
    )


def run_both(tmp_path, fake, ctx=None, transcript=None, files=None):
    m = make_meeting(
        tmp_path,
        transcript or long_transcript(35, SPECIAL),
        ctx or context_doc(mode="auto"),
        llm_options(fake.url),
        files,
    )
    extract.run(m)
    reduce.run(m)
    return m


def read_draft(m, name="draft.json"):
    return read_json(m.work_dir / name)


def test_end_to_end_auto_draft_validates_and_is_consistent(tmp_path):
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake)
        kinds = fake.kinds()
    doc = read_draft(m)
    schema.validate("meeting", doc)
    assert (doc["meeting_id"], doc["cycle"], doc["date"]) == ("m1", "TEAM", "2026-11-16")
    assert (doc["language"], doc["mode"]) == ("en", "auto")
    assert doc["summary"] == "The meeting in four sentences."
    assert [s["id"] for s in doc["sections"]] == ["hardware", "money", "planning"]
    # the mount task sits in the overlap of two windows and is reported once
    texts = [i["text"] for i in doc["items"]]
    assert texts.count("Alex prepares the monitor mount") == 1
    assert len(doc["items"]) == 5
    assert [i["id"] for i in doc["items"]] == ["i001", "i002", "i003", "i004", "i005"]
    starts = [i["source"]["t_start_ms"] for i in doc["items"]]
    assert starts == sorted(starts)
    by_text = {i["text"]: i for i in doc["items"]}
    assert by_text["Alex prepares the monitor mount"]["section"] == "hardware"
    assert by_text["Supplier budget is 2000 euro"]["section"] == "money"
    assert all(i["edited"] is False and i["source"]["verified"] for i in doc["items"])
    assert kinds.count("extraction") >= 3 and "summary" in kinds and "sections" in kinds


def test_items_are_validated_against_the_context(tmp_path):
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake)
    doc = read_draft(m)
    by_text = {i["text"]: i for i in doc["items"]}
    mount = by_text["Alex prepares the monitor mount"]
    assert mount["assignee"] == "alex" and mount["due"] == "2026-11-20"
    assert mount["relates_to"] == "#12"
    assert by_text["Use aluminium profiles"]["relates_to"] is None  # unknown link
    bob = by_text["Bob sends the invoice"]
    assert bob["assignee"] is None and bob["assignee_name"] == "Bob"
    assert bob["certainty"]["assignee"] == "stated"
    assert bob["due"] == "2026-11-18" and bob["certainty"]["due"] == "stated"
    old = by_text["Sam checks the schedule"]
    assert old["assignee"] == "sam" and old["due"] is None
    assert old["certainty"] == {"assignee": "stated", "due": "unknown"}
    codes = [w["code"] for w in doc["warnings"]]
    assert codes.count("assignee_unknown") == 1
    assert "Bob" in next(w for w in doc["warnings"] if w["code"] == "assignee_unknown")["message"]


def test_summary_is_reduced_in_groups_for_many_windows(tmp_path):
    with FakeLlm(handler()) as fake:
        backend = llm_client.Backend(fake.url, "fake")
        summaries = [f"Part {i} was discussed. More detail." for i in range(30)]
        text = reduce.summarize(backend, summaries, "en")
        kinds = fake.kinds()
        first_prompt = fake.requests[0]["messages"][1]["content"]
    assert text == "The meeting in four sentences."
    assert kinds == ["summary"] * 5  # 4 groups of 8 (30 -> 4), then the final one
    assert "Part 0 was discussed" in first_prompt and "Part 8 was" not in first_prompt


def summary_requests(fake):
    return [
        (r["messages"][0]["content"], r["messages"][1]["content"])
        for r in fake.requests
        if r["response_format"]["json_schema"]["name"] == "summary"
    ]


def test_the_summary_prompt_names_the_people_who_have_a_name(tmp_path):
    transcript = long_transcript(35, SPECIAL)
    named = long_transcript(35, SPECIAL)
    # Two voices: one named by the user, one not.
    named["speakers"][1]["label"] = "Radek Wójcik"
    named["speakers"].append(
        {"id": "mic:SPEAKER_01", "label": "Speaker 2", "kind": "voice", "track": "mic"}
    )
    for seg in named["segments"][::2]:
        seg["speaker"] = "mic:SPEAKER_00"
    for seg in named["segments"][1::4]:
        seg["speaker"] = "mic:SPEAKER_01"
    with FakeLlm(handler()) as fake:
        run_both(tmp_path, fake, transcript=transcript, files={"transcript.named.json": named})
        calls = summary_requests(fake)
    assert calls
    for system, user in calls:
        assert 'never replace a name by a general word like "participant"' in system
        assert "People in the meeting (use these names): Radek Wójcik\n" in user


def test_the_summary_prompt_has_no_people_line_without_names(tmp_path):
    with FakeLlm(handler()) as fake:
        run_both(tmp_path, fake)
        calls = summary_requests(fake)
    assert calls and all("People in the meeting" not in user for _system, user in calls)


def test_summary_failure_falls_back_to_first_sentences_with_a_warning(tmp_path):
    with FakeLlm(handler(summary=lambda b, n: {"nope": 1})) as fake:
        m = run_both(tmp_path, fake)
    doc = read_draft(m)
    schema.validate("meeting", doc)
    assert doc["summary"].startswith("Summary of a window with")
    assert "summary_failed" in [w["code"] for w in doc["warnings"]]


def test_section_failure_falls_back_to_type_sections(tmp_path):
    with FakeLlm(handler(sections=lambda b, n: "garbage")) as fake:
        m = run_both(tmp_path, fake)
    doc = read_draft(m)
    schema.validate("meeting", doc)
    assert [s["id"] for s in doc["sections"]] == ["decisions", "tasks", "budgets"]
    by_text = {i["text"]: i for i in doc["items"]}
    assert by_text["Use aluminium profiles"]["section"] == "decisions"
    assert by_text["Alex prepares the monitor mount"]["section"] == "tasks"


def test_polish_fallback_sections_are_in_polish(tmp_path):
    items = [{"type": "task"}, {"type": "decision"}]
    titles = [s["title"] for s in draft.type_sections(items, "pl")]
    assert titles == ["Decyzje", "Zadania"]


def test_fixed_mode_has_no_sections_and_makes_no_section_call(tmp_path):
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake, ctx=context_doc(mode="fixed"))
        assert "sections" not in fake.kinds()
    doc = read_draft(m)
    assert doc["sections"] == [] and all(i["section"] is None for i in doc["items"])


def test_template_mode_takes_sections_from_the_context(tmp_path):
    sections = [
        {"id": "hardware", "title": "Hardware", "description": "Parts"},
        {"id": "other", "title": "Other", "description": ""},
    ]
    ctx = context_doc(mode="template", template="tech", meeting_type="technical", sections=sections)

    def with_sections(body, n):
        out = extraction_for(RULES)(body, n)
        for item in out["items"]:
            item["section"] = "hardware" if item["type"] == "task" else "ghost"
        return out

    h = by_kind(
        extraction=with_sections,
        summary=lambda b, n: {"summary": "Done."},
        sections=sections_answer,
    )
    with FakeLlm(h) as fake:
        m = run_both(tmp_path, fake, ctx=ctx)
        assert "sections" not in fake.kinds()
    doc = read_draft(m)
    schema.validate("meeting", doc)
    assert doc["sections"] == sections
    assert (doc["template"], doc["meeting_type"]) == ("tech", "technical")
    got = {i["type"]: i["section"] for i in doc["items"]}
    assert got["task"] == "hardware" and got["decision"] is None


def test_single_window_without_auto_needs_no_model_in_reduce(tmp_path):
    small = transcript_doc(
        [segment(0, 0, 5_000, MOUNT), segment(1, 10_000, 15_000, "Yes, I will do it.")]
    )
    with FakeLlm(handler()) as fake:
        m = make_meeting(tmp_path, small, context_doc(mode="fixed"), llm_options(fake.url))
        extract.run(m)
        before = len(fake.requests)
        reduce.run(m)
        assert len(fake.requests) == before
    doc = read_draft(m)
    assert len(doc["items"]) == 1 and doc["summary"].startswith("Summary of a window")


def test_long_item_lists_are_assigned_in_batches(tmp_path):
    items = [
        {
            "id": f"i{n:03d}",
            "type": "task",
            "text": f"Task {n} about a mount",
            "section": None,
        }
        for n in range(1, 131)
    ]

    def assign(body, n):
        listed = re.findall(r"^(i\d+) ", body["messages"][1]["content"], re.MULTILINE)
        return {"assignments": [{"item": i, "section": "hardware"} for i in listed]}

    h = by_kind(sections=sections_answer, assignments=assign)
    with FakeLlm(h) as fake:
        backend = llm_client.Backend(fake.url, "fake")
        sections = reduce.propose_sections(backend, items, context_doc(), "en")
        kinds = fake.kinds()
    assert kinds == ["sections", "assignments", "assignments"]
    assert len(sections) == 3
    assert all(i["section"] == "hardware" for i in items)


def test_existing_draft_with_edits_is_not_overwritten(tmp_path):
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake)
        mine = read_draft(m)
        mine["items"][0]["text"] = "Edited by the user"
        mine["items"][0]["edited"] = True
        (m.work_dir / "draft.json").write_text(json.dumps(mine), encoding="utf-8")
        before = (m.work_dir / "draft.json").read_bytes()
        reduce.run(m)
    assert (m.work_dir / "draft.json").read_bytes() == before
    new = read_draft(m, "draft.new.json")
    schema.validate("meeting", new)
    assert new["items"][0]["text"] != "Edited by the user"


def test_existing_draft_without_edits_is_replaced(tmp_path):
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake)
        doc = read_draft(m)
        doc["summary"] = "stale"
        (m.work_dir / "draft.json").write_text(json.dumps(doc), encoding="utf-8")
        (m.work_dir / draft.BASE_HASH).unlink()  # a draft from before the hash existed
        reduce.run(m)
    assert read_draft(m)["summary"] == "The meeting in four sentences."
    assert not (m.work_dir / "draft.new.json").exists()


def test_unreadable_draft_is_not_overwritten(tmp_path):
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake)
        (m.work_dir / "draft.json").write_text("{broken", encoding="utf-8")
        reduce.run(m)
    assert (m.work_dir / "draft.json").read_text(encoding="utf-8") == "{broken"
    assert (m.work_dir / "draft.new.json").exists()


def test_unverified_items_stay_with_a_warning_and_are_not_double_counted(tmp_path):
    rules = [
        *RULES[:1],
        {"quote": "never said anywhere", "text": "Ghost task", "fields": {}},
    ]

    def ghost(body, n):
        window = body["messages"][1]["content"]
        out = extraction_for(rules)(body, n)
        if MOUNT in window:
            out["items"].append(
                {
                    **out["items"][0],
                    "text": "Ghost task",
                    "quote": "never said anywhere",
                }
            )
        return out

    h = by_kind(extraction=ghost, summary=lambda b, n: {"summary": "ok"}, sections=sections_answer)
    with FakeLlm(h) as fake:
        m = run_both(tmp_path, fake)
    doc = read_draft(m)
    ghosts = [i for i in doc["items"] if i["text"] == "Ghost task"]
    assert len(ghosts) == 1 and not ghosts[0]["source"]["verified"]
    assert [w["code"] for w in doc["warnings"]].count("quote_unverified") == 1


def test_skipped_windows_are_carried_into_the_draft(tmp_path):
    def broken_first(body, n):
        if "Filler talk number 0 " in body["messages"][1]["content"]:
            return {"summary": 1}
        return extraction_for(RULES)(body, n)

    h = by_kind(
        extraction=broken_first, summary=lambda b, n: {"summary": "ok"}, sections=sections_answer
    )
    with FakeLlm(h) as fake:
        m = run_both(tmp_path, fake)
    doc = read_draft(m)
    schema.validate("meeting", doc)
    skipped = [w for w in doc["warnings"] if w["code"] == "window_skipped"]
    assert len(skipped) == 1 and skipped[0]["t_start_ms"] == 0


def test_cloud_reduce_is_refused_without_confirmation(tmp_path, monkeypatch):
    monkeypatch.setenv("BBB_LLM_API_KEY", "k")
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake)
        count = len(fake.requests)
        opts = llm_options(fake.url, "cloud")
        refused = make_meeting(tmp_path / "other", long_transcript(35), context_doc(), opts)
        with pytest.raises(llm_client.LlmError, match="not confirmed"):
            reduce.run(refused)
        assert len(fake.requests) == count
    assert read_draft(m)["items"]


def test_helpers():
    parts = [{"name": "Alex Kowalski", "id": "alex"}]
    assert reduce.resolve_assignee("Alex Kowalski", parts) == "alex"
    assert reduce.resolve_assignee("ALEX", parts) == "alex"
    assert reduce.resolve_assignee("bob", parts) is None
    assert reduce.valid_due("2026-11-15", "2026-11-16")  # the day before is allowed
    assert not reduce.valid_due("2026-11-14", "2026-11-16")
    assert not reduce.valid_due("2026-02-30", "2026-11-16")
    assert not reduce.valid_due("tomorrow", "2026-11-16")
    assert reduce.first_sentence("One two. Three four.") == "One two."
    assert reduce.first_sentence("No end") == "No end"


def _raw_task(assignee=None, assignee_name=None, cert="unknown"):
    return {
        "text": "Send the invoice",
        "assignee": assignee,
        "assignee_name": assignee_name,
        "due": None,
        "certainty": {"assignee": cert, "due": "unknown"},
        "relates_to": None,
    }


def test_validate_items_keeps_an_outside_assignee_name_as_inferred():
    it = _raw_task(assignee_name="  Marta   Outside ")
    assert reduce.validate_items([it], context_doc()) == []
    assert it["assignee"] is None
    assert it["assignee_name"] == "Marta Outside"
    assert it["certainty"]["assignee"] == "inferred"


def test_validate_items_resolves_a_name_to_a_participant_and_raises_certainty():
    it = _raw_task(assignee_name="alex kowalski")
    reduce.validate_items([it], context_doc())
    assert it["assignee"] == "alex"
    assert it["assignee_name"] is None
    assert it["certainty"]["assignee"] == "inferred"


@pytest.mark.parametrize("label", ["Speaker", "unknown", "  "])
def test_validate_items_drops_non_numbered_generic_speaker_labels(label):
    it = _raw_task(assignee_name=label)
    reduce.validate_items([it], context_doc())
    assert it["assignee_name"] is None
    assert it["certainty"]["assignee"] == "unknown"


@pytest.mark.parametrize(
    ("label", "expected"),
    [
        ("SPEAKER_00", "Speaker_00"),
        ("Speaker_1", "Speaker_01"),
        ("SPEAKER_11", "Speaker_11"),
        ("mic:SPEAKER_00", "mic:Speaker_00"),
        ("sys:SPEAKER_00", "sys:Speaker_00"),
        ("speaker 2", "Speaker 2"),
        ("Mówca 3", "Speaker 3"),
        ("SPEAKER_01, SPEAKER_02", "Speaker_01, Speaker_02"),
        ("Speaker_01, Jan", "Speaker_01, Jan"),
    ],
)
def test_validate_items_keeps_numbered_speaker_placeholders(label, expected):
    it = _raw_task(assignee_name=label)
    it["certainty"]["assignee"] = "stated"
    reduce.validate_items([it], context_doc())
    assert it["assignee_name"] == expected
    assert it["certainty"]["assignee"] == "unknown"


def test_numbering_keeps_the_ids_of_items_of_the_previous_draft():
    items = [
        {"text": "Order the wheels", "source": {"quote": "q-a"}},
        {"text": "Design the mount (reworded)", "source": {"quote": "q-b"}},
        {"text": "Brand new task", "source": {"quote": "q-c"}},
    ]
    previous = [
        {"id": "i002", "text": "order the  wheels", "source": {"quote": "other"}},
        {"id": "i001", "text": "Design the mount", "source": {"quote": "q-b"}},
        {"id": "i007", "text": "Dropped task", "source": {"quote": "q-z"}},
    ]
    reduce.number_items(items, previous)
    assert [i["id"] for i in items] == ["i002", "i001", "i008"]


def test_reprocessing_keeps_item_ids_although_the_list_is_renumbered(tmp_path):
    with FakeLlm(handler()) as fake:
        m = run_both(tmp_path, fake)
        doc = read_draft(m)
        count = len(doc["items"])
        assert count > 1
        # The published draft carries ids that differ from a fresh numbering.
        for n, item in enumerate(doc["items"]):
            item["id"] = f"i{count - n + 10:03d}"
        before = {i["text"]: i["id"] for i in doc["items"]}
        (m.work_dir / "draft.json").write_text(json.dumps(doc), encoding="utf-8")
        (m.work_dir / draft.BASE_HASH).unlink()
        reduce.run(m)
    after = {i["text"]: i["id"] for i in read_draft(m)["items"]}
    assert after == before


def test_project_style_reaches_prompts_and_keeps_manual_sections():
    from bbb_worker import prompts

    style = {
        "sections": [
            {"id": "progress", "title": "Progress", "description": "Done since last week"},
            {"id": "risks", "title": "Risks", "manual": True},
        ],
        "item_style": "Concise bullet items (~8 words); tasks include assignees.",
    }
    ctx = {
        "version": 1,
        "cycle": "NOMAD",
        "name": "Nomad",
        "meeting_date": "2026-11-20",
        "participants": [],
        "glossary": [],
        "instruction": "",
        "output_language": "en",
        "mode": "auto",
        "template": None,
        "meeting_type": None,
        "sections": [],
        "open_topics": [],
        "open_issues": [],
        "previous_items": [],
        "project_style": style,
    }

    ext_prompt = prompts.extract_user(ctx, "00:00:01 Alex: Let's ship it.")
    assert "Project report style" in ext_prompt
    assert "Concise bullet items" in ext_prompt
    # Extraction gets the item phrasing only; the section list is for the reduce step.
    assert "risks: Risks" not in ext_prompt
    assert "progress: Progress" not in ext_prompt

    sec_prompt = prompts.sections_user(
        [{"id": "i001", "type": "note", "text": "Finished testing"}],
        "",
        project_style=style,
    )
    assert "Project report style" in sec_prompt
    assert "progress: Progress" in sec_prompt
    assert "risks: Risks [manual]" in sec_prompt

    # Even when the meeting has no items, manual sections persist in Auto mode.
    empty_sections, _ = reduce.layout(None, [], ctx, "en")
    assert [s["id"] for s in empty_sections] == ["risks"]

    # When the model proposes sections omitting the manual one, it is still kept in style order.
    merged = reduce._apply_project_style_sections(
        [
            {"id": "extra", "title": "Extra", "description": ""},
            {"id": "progress", "title": "Progress", "description": ""},
        ],
        style,
    )
    assert [s["id"] for s in merged] == ["progress", "risks", "extra"]

    # Without project_style, prompts do not include the project style block.
    ctx_no_style = dict(ctx)
    ctx_no_style.pop("project_style")
    assert "Project report style" not in prompts.extract_user(ctx_no_style, "00:00:01 Alex: hi")
    assert "Project report style" not in prompts.sections_user(
        [{"id": "i001", "type": "note", "text": "hi"}], ""
    )


def test_project_style_null_values_do_not_raise_or_print_none():
    from bbb_worker import prompts

    assert prompts._project_style_lines({"sections": None, "item_style": None}) == []
    lines = prompts._project_style_lines(
        {"sections": [{"id": "a", "title": None, "description": None}, {"id": None, "title": "T"}]}
    )
    assert lines == []
    assert reduce._apply_project_style_sections([], {"sections": None}) == []
    out = reduce._apply_project_style_sections(
        [], {"sections": [{"id": "risks", "title": None, "manual": True}]}
    )
    assert out == [{"id": "risks", "title": "risks", "description": ""}]


def test_manual_section_matches_proposed_section_by_title():
    style = {"sections": [{"id": "risks", "title": "Risks", "manual": True}]}
    out = reduce._apply_project_style_sections(
        [{"id": "risk-list", "title": "risks", "description": ""}], style
    )
    assert [s["id"] for s in out] == ["risk-list"]


def test_extract_prompt_skips_project_style_outside_auto_mode():
    from bbb_worker import prompts

    ctx = {
        "meeting_date": "2026-11-20",
        "participants": [],
        "glossary": [],
        "instruction": "",
        "mode": "template",
        "sections": [],
        "open_topics": [],
        "open_issues": [],
        "previous_items": [],
        "project_style": {"item_style": "Short bullets."},
    }
    assert "Project report style" not in prompts.extract_user(ctx, "00:00:01 Alex: hi")


class _Calls:
    def __init__(self, replies):
        self.replies = list(replies)
        self.users = []

    def __call__(self, backend, *, system, user, schema, name, max_tokens, **kw):
        self.users.append((name, user))
        reply = self.replies.pop(0)
        if isinstance(reply, Exception):
            raise reply
        return reply


class _Done:
    def __init__(self, data):
        self.data = data


def _style_ctx(mode="auto"):
    return {
        "mode": mode,
        "instruction": "",
        "sections": [],
        "project_style": {
            "sections": [
                {"id": "progress", "title": "Progress"},
                {"id": "risks", "title": "Risks", "manual": True},
            ],
            "item_style": "Short.",
        },
    }


def _items(n):
    return [
        {"id": f"i{k:03d}", "type": "note", "text": f"note {k}", "section": None} for k in range(n)
    ]


def test_propose_sections_multi_batch_lets_later_batches_fill_manual_sections(monkeypatch):
    n = reduce.prompts.SECTION_BATCH + 5
    items = _items(n)
    first = _Done(
        {
            "sections": [{"id": "progress", "title": "Progress", "description": ""}],
            "assignments": [],
        }
    )
    batch_replies = [
        _Done({"assignments": [{"item": it["id"], "section": "risks"} for it in group]})
        for group in reduce.chunks(items, reduce.prompts.SECTION_BATCH)
    ]
    calls = _Calls([first, *batch_replies])
    monkeypatch.setattr(reduce.llm_client, "complete_json", calls)
    sections = reduce.propose_sections(None, items, _style_ctx(), "en")
    assert [s["id"] for s in sections] == ["progress", "risks"]
    assert all(it["section"] == "risks" for it in items)
    assert "risks: Risks" in calls.users[1][1]


def test_layout_fallback_keeps_manual_sections(monkeypatch):
    items = _items(2)
    calls = _Calls([llm_client.LlmError("boom")])
    monkeypatch.setattr(reduce.llm_client, "complete_json", calls)
    sections, note = reduce.layout(object(), items, _style_ctx(), "en")
    assert "model failed" in note
    assert "risks" in [s["id"] for s in sections]


def test_layout_and_propose_skip_project_style_outside_auto(monkeypatch):
    items = _items(1)
    done = _Done(
        {
            "sections": [{"id": "a", "title": "A", "description": ""}],
            "assignments": [{"item": "i000", "section": "a"}],
        }
    )
    calls = _Calls([done])
    monkeypatch.setattr(reduce.llm_client, "complete_json", calls)
    sections = reduce.propose_sections(None, items, _style_ctx("by_type"), "en")
    assert [s["id"] for s in sections] == ["a"]
    assert "Project report style" not in calls.users[0][1]


def test_propose_sections_single_batch_keeps_assignment_to_manual_section(monkeypatch):
    items = _items(2)
    done = _Done(
        {
            "sections": [{"id": "progress", "title": "Progress", "description": ""}],
            "assignments": [
                {"item": "i000", "section": "progress"},
                {"item": "i001", "section": "risks"},
            ],
        }
    )
    monkeypatch.setattr(reduce.llm_client, "complete_json", _Calls([done]))
    sections = reduce.propose_sections(None, items, _style_ctx(), "en")
    assert [s["id"] for s in sections] == ["progress", "risks"]
    assert [it["section"] for it in items] == ["progress", "risks"]


def test_missing_mode_fails_closed_for_project_style():
    ctx = _style_ctx()
    del ctx["mode"]
    assert reduce._style_of(ctx) is None


@pytest.mark.parametrize("word", ["wszyscy", "team", "Zespół", "everyone"])
def test_validate_items_maps_whole_group_words_to_assign_everyone(word):
    for it in (_raw_task(assignee=word), _raw_task(assignee_name=word)):
        reduce.validate_items([it], context_doc())
        assert it["assign_everyone"] is True
        assert it["assignee"] is None
        assert it["assignee_name"] is None


@pytest.mark.parametrize("word", ["@chłopaki", "guys", "everyone else"])
def test_validate_items_leaves_subgroup_words_unassigned(word):
    for it in (_raw_task(assignee=word), _raw_task(assignee_name=word)):
        reduce.validate_items([it], context_doc())
        assert not it.get("assign_everyone")
        assert it["assignee"] is None
        assert it["assignee_name"] is None
        assert it["certainty"]["assignee"] == "unknown"


def test_validate_items_keeps_a_participant_named_like_a_collective_word():
    ctx = context_doc(participants=[{"id": "t1", "name": "Team"}, {"id": "sam", "name": "Sam"}])
    it = _raw_task(assignee_name="Team")
    reduce.validate_items([it], ctx)
    assert it["assignee"] == "t1"
    assert not it.get("assign_everyone")
