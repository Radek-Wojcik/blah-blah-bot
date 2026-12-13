"""Tests for task assignment rules, Polish name inflections/diminutives, and no-guessing behavior."""

from __future__ import annotations

import pytest

from bbb_worker import assignment, dedup, prompts, schema
from bbb_worker.steps import extract, reduce
from bbb_worker.windows import Line, Window

PARTICIPANTS = [
    {"id": "radek", "name": "Radosław Wójcik"},
    {"id": "patryk", "name": "Patryk Dudziński"},
    {"id": "bartek", "name": "Bartosz Kowalski"},
    {"id": "marek", "name": "Marek Nowak"},
    {"id": "kasia", "name": "Katarzyna Zielińska"},
    {"id": "krzysiek", "name": "Krzysztof Wiśniewski"},
    {"id": "maciek", "name": "Maciej Kamiński"},
    {"id": "piotr", "name": "Piotr Lewandowski"},
    {"id": "pawel", "name": "Paweł Szymański"},
    {"id": "kuba", "name": "Jakub Wójcik"},
]


def _ctx(
    *,
    participants: list[dict[str, str]] | None = None,
    owner_id: str | None = "radek",
) -> dict:
    c: dict = {
        "cycle_id": "TEST-1",
        "cycle_name": "Test project",
        "meeting_date": "2026-11-30",
        "mode": "fixed",
        "instruction": "",
        "sections": [],
        "participants": participants if participants is not None else PARTICIPANTS,
        "glossary": [],
        "open_topics": [],
        "open_issues": [],
        "previous_items": [],
    }
    if owner_id is not None:
        c["owner_participant_id"] = owner_id
    return c


def _task_item(
    quote: str,
    *,
    speaker: str = "Radosław Wójcik",
    track: str = "mic",
    text: str = "Do the task",
    assignee: str | None = None,
    assignees: list[str] | None = None,
    assign_everyone: bool = False,
    assignee_name: str | None = None,
    assignee_certainty: str = "unknown",
) -> dict:
    return {
        "id": "i-01",
        "type": "task",
        "text": text,
        "assignee": assignee,
        "assignees": list(assignees or []),
        "assign_everyone": assign_everyone,
        "assignee_name": assignee_name,
        "due": None,
        "certainty": {"assignee": assignee_certainty, "due": "unknown"},
        "section": None,
        "relates_to": None,
        "source": {
            "track": track,
            "speaker": speaker,
            "t_start_ms": 1000,
            "t_end_ms": 4000,
            "quote": quote,
            "verified": True,
            "match": 1.0,
        },
    }


# --- Polish inflections and diminutives --------------------------------------------------


@pytest.mark.parametrize(
    ("spoken", "expected_id"),
    [
        ("Patrykiem", "patryk"),
        ("Patryka", "patryk"),
        ("Patrykowi", "patryk"),
        ("Markiem", "marek"),
        ("Marka", "marek"),
        ("Radkiem", "radek"),
        ("Radek", "radek"),
        ("Bartkiem", "bartek"),
        ("Bartek", "bartek"),
        ("Kasią", "kasia"),
        ("Kasi", "kasia"),
        ("Kasia", "kasia"),
        ("Piotrkiem", "piotr"),
        ("Krzyśkiem", "krzysiek"),
        ("Maćkiem", "maciek"),
        ("Kubą", "kuba"),
        ("Pawłem", "pawel"),
    ],
)
def test_polish_inflections_and_diminutives_match_participant(
    spoken: str, expected_id: str
) -> None:
    res = assignment.match_participant(spoken, PARTICIPANTS)
    assert res.participant_id == expected_id
    assert not res.ambiguous


def test_surname_disambiguates_duplicate_first_names() -> None:
    two_patryks = [
        {"id": "patryk-d", "name": "Patryk Dudziński"},
        {"id": "patryk-k", "name": "Patryk Kowalski"},
    ]
    amb = assignment.match_participant("Patrykiem", two_patryks)
    assert amb.participant_id is None
    assert amb.ambiguous is True
    assert set(amb.candidates) == {"patryk-d", "patryk-k"}

    disamb = assignment.match_participant("Patrykiem Dudzińskim", two_patryks)
    assert disamb.participant_id == "patryk-d"
    assert not disamb.ambiguous


# --- Core Polish sentence set ------------------------------------------------------------


def test_first_person_goes_to_recognized_speaker_not_owner() -> None:
    # Bartek is recognized; Radek is marked owner -> must assign Bartek, NOT Radek.
    item = _task_item(
        "Ja zrobię wycenę do piątku.",
        speaker="Bartosz Kowalski",
        track="discord",
        text="Przygotować wycenę",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignee"] == "bartek"
    assert item["assignees"] == []
    assert item["assign_everyone"] is False
    assert item["certainty"]["assignee"] == "stated"


def test_first_person_unrecognized_speaker_falls_back_to_owner() -> None:
    item = _task_item(
        "Ja zrobię to jutro rano.",
        speaker="Speaker 1",
        track="mic",
        text="Zrobić to jutro rano",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignee"] == "radek"
    assert item["certainty"]["assignee"] == "stated"


def test_first_person_unrecognized_speaker_without_owner_keeps_speaker_placeholder() -> None:
    item = _task_item(
        "Ja zrobię raport po spotkaniu.",
        speaker="Speaker 12",
        track="mic",
        text="Zrobić raport po spotkaniu",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id=None))
    assert item["assignee"] is None
    assert item["assignees"] == []
    assert item["assign_everyone"] is False
    assert item["assignee_name"] == "Speaker 12"
    assert item["certainty"]["assignee"] == "unknown"
    assert len(warnings) == 1
    assert warnings[0]["code"] == "assignee_unknown"


def test_meet_with_assigns_speaker_and_inflected_target() -> None:
    item = _task_item(
        "Spotkam się z Patrykiem w czwartek w sprawie CNC.",
        speaker="Radosław Wójcik",
        text="Spotkanie w sprawie CNC",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignee"] == "radek"
    assert item["assignees"] == ["radek", "patryk"]
    assert item["assign_everyone"] is False
    assert item["certainty"]["assignee"] == "stated"


def test_meet_with_uses_recognized_speaker_and_diminutive() -> None:
    # Bartek says "Umówię się z Kasią" -> assigns Bartek and Kasia (not owner Radek).
    item = _task_item(
        "Umówię się z Kasią na przegląd projektu.",
        speaker="Bartek",
        track="discord",
        text="Przegląd projektu",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignees"] == ["bartek", "kasia"]
    assert item["assignee"] == "bartek"
    assert item["certainty"]["assignee"] == "stated"


def test_third_person_assigns_named_participant() -> None:
    item = _task_item(
        "Patryk zleci CNC jeszcze w tym tygodniu.",
        speaker="Radosław Wójcik",
        text="Zlecić CNC",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignee"] == "patryk"
    assert item["assignees"] == []
    assert item["assign_everyone"] is False
    assert item["certainty"]["assignee"] == "stated"


def test_third_person_with_to_particle_and_diminutive() -> None:
    item = _task_item(
        "Kasia to sprawdzi przed wdrożeniem.",
        speaker="Marek Nowak",
        text="Sprawdzić przed wdrożeniem",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignee"] == "kasia"
    assert item["certainty"]["assignee"] == "stated"


def test_multi_subject_assigns_multiple_participants() -> None:
    item = _task_item(
        "Patryk i Marek przygotują dokumentację techniczną.",
        speaker="Radosław Wójcik",
        text="Przygotować dokumentację techniczną",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignees"] == ["patryk", "marek"]
    assert item["assignee"] == "patryk"
    assert item["assign_everyone"] is False


def test_everyone_sets_assign_everyone() -> None:
    item = _task_item(
        "Wszyscy sprawdzą dokumentację przed piątkiem.",
        speaker="Radosław Wójcik",
        text="Sprawdzić dokumentację przed piątkiem",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assign_everyone"] is True
    assert item["assignee"] is None
    assert item["assignees"] == []
    assert item["certainty"]["assignee"] == "stated"


# --- No guessing under uncertainty -------------------------------------------------------


def test_impersonal_utterance_stays_unassigned_with_hint() -> None:
    item = _task_item(
        "Trzeba zamówić nowe łożyska do prototypu.",
        speaker="Radosław Wójcik",
        text="Zamówić nowe łożyska do prototypu",
        assignee="radek",
        assignee_certainty="inferred",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] is None
    assert item["assignees"] == []
    assert item["assign_everyone"] is False
    assert item["certainty"]["assignee"] == "unknown"
    assert len(warnings) == 1
    assert warnings[0]["code"] == "assignee_unknown"


def test_ambiguous_name_stays_unassigned_with_hint() -> None:
    two_patryks = [
        {"id": "radek", "name": "Radosław Wójcik"},
        {"id": "patryk-d", "name": "Patryk Dudziński"},
        {"id": "patryk-k", "name": "Patryk Kowalski"},
    ]
    item = _task_item(
        "Spotkam się z Patrykiem jutro.",
        speaker="Radosław Wójcik",
        text="Spotkanie z Patrykiem",
    )
    warnings = assignment.resolve_item_assignment(
        item, _ctx(participants=two_patryks, owner_id="radek")
    )
    assert item["assignee"] is None
    assert item["assignees"] == []
    assert item["certainty"]["assignee"] == "unknown"
    assert len(warnings) == 1
    assert warnings[0]["code"] == "assignee_unknown"


def test_meet_with_full_name_disambiguates_two_patryks() -> None:
    two_patryks = [
        {"id": "radek", "name": "Radosław Wójcik"},
        {"id": "patryk-d", "name": "Patryk Dudziński"},
        {"id": "patryk-k", "name": "Patryk Kowalski"},
    ]
    item = _task_item(
        "Spotkam się z Patrykiem Dudzińskim jutro.",
        speaker="Radosław Wójcik",
        text="Spotkanie z Patrykiem Dudzińskim",
    )
    warnings = assignment.resolve_item_assignment(
        item, _ctx(participants=two_patryks, owner_id="radek")
    )
    assert warnings == []
    assert item["assignees"] == ["radek", "patryk-d"]
    assert item["assignee"] == "radek"


# --- Integration: extract -> dedup -> reduce -> meeting schema ---------------------------


def test_extract_dedup_reduce_pipeline_preserves_multi_assignee_everyone_and_hints() -> None:
    ctx = _ctx(owner_id="radek")
    window = Window(
        index=0,
        span_start_ms=0,
        span_end_ms=20_000,
        lines=(
            Line(
                1000,
                4000,
                "mic",
                "voice-radek",
                "Radosław Wójcik",
                "Spotkam się z Patrykiem w sprawie CNC.",
                speaker_kind="voice",
            ),
            Line(
                5000,
                8000,
                "discord",
                "voice-bartek",
                "Bartosz Kowalski",
                "Ja zrobię wycenę do piątku.",
                speaker_kind="voice",
            ),
            Line(
                9000,
                12000,
                "mic",
                "voice-radek",
                "Radosław Wójcik",
                "Patryk zleci CNC w poniedziałek.",
                speaker_kind="voice",
            ),
            Line(
                13000,
                16000,
                "mic",
                "voice-radek",
                "Radosław Wójcik",
                "Wszyscy sprawdzą dokumentację.",
                speaker_kind="voice",
            ),
            Line(
                17000,
                19000,
                "mic",
                "mic-user",
                "You",
                "Ktoś musi zamówić śruby.",
                speaker_kind="user",
            ),
        ),
    )
    data = {
        "items": [
            {
                "type": "task",
                "text": "Spotkanie w sprawie CNC",
                "assignee": None,
                "due": None,
                "certainty": {"assignee": "unknown", "due": "unknown"},
                "section": None,
                "relates_to": None,
                "quote": "Spotkam się z Patrykiem w sprawie CNC.",
                "time": "00:00:01",
            },
            {
                "type": "task",
                "text": "Przygotować wycenę",
                "assignee": None,
                "due": None,
                "certainty": {"assignee": "unknown", "due": "unknown"},
                "section": None,
                "relates_to": None,
                "quote": "Ja zrobię wycenę do piątku.",
                "time": "00:00:05",
            },
            {
                "type": "task",
                "text": "Zlecić CNC",
                "assignee": None,
                "due": None,
                "certainty": {"assignee": "unknown", "due": "unknown"},
                "section": None,
                "relates_to": None,
                "quote": "Patryk zleci CNC w poniedziałek.",
                "time": "00:00:09",
            },
            {
                "type": "task",
                "text": "Sprawdzić dokumentację",
                "assignee": None,
                "due": None,
                "certainty": {"assignee": "unknown", "due": "unknown"},
                "section": None,
                "relates_to": None,
                "quote": "Wszyscy sprawdzą dokumentację.",
                "time": "00:00:13",
            },
            {
                "type": "task",
                "text": "Zamówić śruby",
                "assignee": None,
                "due": None,
                "certainty": {"assignee": "unknown", "due": "unknown"},
                "section": None,
                "relates_to": None,
                "quote": "Ktoś musi zamówić śruby.",
                "time": "00:00:17",
            },
        ]
    }

    built, extract_warnings = extract.build_items(data, window, ctx)
    merged = dedup.merge_duplicates(built)
    reduce_warnings = reduce.validate_items(merged, ctx)
    reduce.number_items(merged)
    final_items = [reduce.draft_item(it) for it in merged]

    by_text = {it["text"]: it for it in final_items}
    assert by_text["Spotkanie w sprawie CNC"]["assignees"] == ["radek", "patryk"]
    assert by_text["Spotkanie w sprawie CNC"]["assignee"] == "radek"
    assert by_text["Przygotować wycenę"]["assignee"] == "bartek"
    assert by_text["Zlecić CNC"]["assignee"] == "patryk"
    assert by_text["Sprawdzić dokumentację"]["assign_everyone"] is True
    assert by_text["Sprawdzić dokumentację"]["assignee"] is None
    assert by_text["Zamówić śruby"]["assignee"] is None
    assert by_text["Zamówić śruby"]["certainty"]["assignee"] == "unknown"

    all_warnings = extract_warnings + reduce_warnings
    assert any(w["code"] == "assignee_unknown" for w in all_warnings)

    # Validate final draft document against meeting.schema.json.
    doc = {
        "version": 1,
        "meeting_id": "20261130-100000",
        "cycle": "TEST-1",
        "short_title": "Test",
        "date": "2026-11-30",
        "language": "pl",
        "mode": "fixed",
        "template": None,
        "meeting_type": None,
        "summary": "Summary.",
        "sections": [{"id": "tasks", "title": "Tasks", "description": ""}],
        "items": final_items,
        "warnings": [],
    }
    schema.validate("meeting", doc)


def test_prompts_include_owner_and_assignment_rules() -> None:
    sys_prompt = prompts.extract_system("pl")
    assert "assign_everyone" in sys_prompt
    assert "App owner" in sys_prompt

    user_prompt = prompts.extract_user(
        _ctx(owner_id="radek"), "[00:00:00] Speaker 1: Ja zrobię raport.", []
    )
    assert "owner (used only for first-person tasks when speaker is unnamed): radek" in user_prompt


def test_prompts_without_owner_do_not_leak_none() -> None:
    user_prompt = prompts.extract_user(
        _ctx(owner_id=None), "[00:00:00] Speaker 1: Ja zrobię raport.", []
    )
    assert "App owner" not in user_prompt
    assert "None" not in user_prompt


# --- First person: pro-drop, recorder voice, unknown speakers ----------------------------


def test_pro_drop_first_person_goes_to_recognized_speaker() -> None:
    item = _task_item("Zrobię wycenę do piątku.", speaker="Bartosz Kowalski", track="discord")
    assert assignment.resolve_item_assignment(item, _ctx(owner_id="radek")) == []
    assert item["assignee"] == "bartek"


def test_recorder_voice_first_person_goes_to_owner() -> None:
    item = _task_item("Zrobię to jutro.", speaker="You", track="mic")
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"), speaker_kind="user")
    assert warnings == []
    assert item["assignee"] == "radek"
    assert item["certainty"]["assignee"] == "stated"


@pytest.mark.parametrize(
    ("speaker", "track", "kind", "expected_placeholder"),
    [
        ("Unknown", "discord", "unknown", None),
        ("Discord", "discord", "source", None),
        ("Speaker 2", "discord", "voice", "Speaker 2"),
    ],
)
def test_remote_unrecognized_speaker_never_falls_to_owner(
    speaker: str, track: str, kind: str, expected_placeholder: str | None
) -> None:
    item = _task_item("Ja zrobię raport.", speaker=speaker, track=track)
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"), speaker_kind=kind)
    assert item["assignee"] is None
    assert item["assignee_name"] == expected_placeholder
    assert item["certainty"]["assignee"] == "unknown"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


def test_recognized_source_speaker_maps_to_that_participant() -> None:
    item = _task_item("Ja zrobię raport.", speaker="Marek Nowak", track="discord")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"), speaker_kind="source")
    assert item["assignee"] == "marek"


def test_first_person_with_object_names_the_speaker_not_the_object() -> None:
    item = _task_item("Wyślę to Patrykowi jutro.", speaker="Marek Nowak", track="discord")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] == "marek"


def test_dative_object_before_verb_is_not_the_assignee() -> None:
    item = _task_item("Patrykowi wyślę plik.", speaker="Marek Nowak", track="discord")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] == "marek"


def test_joint_task_with_unknown_speaker_stays_unassigned_with_hint() -> None:
    item = _task_item("Spotkam się z Patrykiem.", speaker="Unknown", track="discord")
    warnings = assignment.resolve_item_assignment(
        item, _ctx(owner_id="radek"), speaker_kind="unknown"
    )
    assert item["assignee"] is None
    assert item["assignees"] == []
    assert item["certainty"]["assignee"] == "unknown"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


# --- Outsiders, non-tasks, third person --------------------------------------------------


def test_named_outsider_is_kept_by_name_and_not_replaced_by_a_guess() -> None:
    item = _task_item(
        "Ewa zrobi analizę.",
        speaker="Marek Nowak",
        assignee="radek",
        assignee_certainty="inferred",
    )
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] is None
    assert item["assignee_name"] == "Ewa"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


@pytest.mark.parametrize("kind", ["decision", "note"])
def test_non_task_items_get_no_assignee_hint(kind: str) -> None:
    two = [
        {"id": "patryk-d", "name": "Patryk Dudziński"},
        {"id": "patryk-k", "name": "Patryk Kowalski"},
    ]
    item = _task_item("Patryk zdecyduje.", assignee="Patryk")
    item["type"] = kind
    warnings = assignment.resolve_item_assignment(item, _ctx(participants=two))
    assert warnings == []


def test_jutro_prefix_is_not_part_of_the_name() -> None:
    item = _task_item("Jutro Patryk zleci CNC.", speaker="Marek Nowak")
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert warnings == []
    assert item["assignee"] == "patryk"


def test_full_name_subjects_are_all_assigned() -> None:
    item = _task_item("Patryk Dudziński i Marek Nowak przygotują raport.", speaker="Bartosz")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignees"] == ["patryk", "marek"]


# --- Everyone only in an assignment construction -----------------------------------------


@pytest.mark.parametrize(
    "quote",
    [
        "Patryk wyśle raport, żeby wszyscy widzieli.",
        "Wszyscy mają dostęp do repozytorium.",
        "Każdy wie, co robić.",
    ],
)
def test_incidental_everyone_does_not_assign_everyone(quote: str) -> None:
    item = _task_item(quote, speaker="Marek Nowak")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assign_everyone"] is False


def test_patryk_with_everyone_clause_is_assigned_to_patryk() -> None:
    item = _task_item("Patryk wyśle raport, żeby wszyscy widzieli.", speaker="Marek Nowak")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] == "patryk"


@pytest.mark.parametrize(
    "quote", ["Każdy z nas musi sprawdzić umowę.", "Everyone should review the draft."]
)
def test_everyone_constructions_are_recognized(quote: str) -> None:
    item = _task_item(quote, speaker="Marek Nowak")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assign_everyone"] is True


# --- Name matching: surnames, collisions, false substrings -------------------------------


def test_surname_only_matches_one_participant() -> None:
    assert assignment.match_participant("Kowalskim", PARTICIPANTS).participant_id == "bartek"
    assert assignment.match_participant("Nowakiem", PARTICIPANTS).participant_id == "marek"


def test_surname_only_shared_by_two_people_is_ambiguous() -> None:
    res = assignment.match_participant("Wójcikiem", PARTICIPANTS)
    assert res.participant_id is None
    assert res.ambiguous is True


def test_meet_with_surname_only() -> None:
    item = _task_item("Spotkam się z Kowalskim w piątek.", speaker="Radosław Wójcik")
    assert assignment.resolve_item_assignment(item, _ctx(owner_id="radek")) == []
    assert item["assignees"] == ["radek", "bartek"]


def test_two_part_query_does_not_match_a_one_part_participant() -> None:
    people = [{"id": "jan", "name": "Jan"}, {"id": "adam", "name": "Adam Nowak"}]
    res = assignment.match_participant("Jan Nowak", people)
    assert res.participant_id is None
    assert not res.ambiguous


def test_given_name_does_not_match_a_different_surname() -> None:
    people = [{"id": "jan", "name": "Jan Kowalski"}]
    assert assignment.match_participant("Jan Nowak", people).participant_id is None


@pytest.mark.parametrize(
    ("query", "participant_name", "should_match"),
    [
        ("Karolina", "Karol Nowak", False),
        ("Karol", "Karolina Nowak", False),
        ("Karola", "Karol Nowak", True),
        ("Hania", "Anna Nowak", False),
        ("Bartosz", "Bartłomiej Nowak", False),
        ("Bartłomieja", "Bartosz Nowak", False),
        ("Bartek", "Bartosz Nowak", True),
        ("Ewy", "Ewa Nowak", True),
        ("Oli", "Aleksandra Nowak", True),
        ("Mar", "Marek Nowak", False),
        ("Tom", "Tomasz Nowak", False),
        ("Nowa", "Adam Nowak", False),
    ],
)
def test_name_collisions_and_false_substrings(
    query: str, participant_name: str, should_match: bool
) -> None:
    people = [{"id": "p", "name": participant_name}]
    res = assignment.match_participant(query, people)
    assert (res.participant_id == "p") is should_match


def test_bartek_with_both_bartlomiej_and_bartosz_is_ambiguous() -> None:
    people = [
        {"id": "b1", "name": "Bartłomiej Nowak"},
        {"id": "b2", "name": "Bartosz Kowalski"},
    ]
    assert assignment.match_participant("Bartek", people).ambiguous is True


def test_diacritics_fold_in_participant_names() -> None:
    people = [{"id": "lukasz", "name": "Łukasz Żółć"}]
    assert assignment.match_participant("Lukasza", people).participant_id == "lukasz"
    assert assignment.match_participant("ŁUKASZ ŻÓŁĆ", people).participant_id == "lukasz"


# --- normalize_item_assignees ------------------------------------------------------------


def test_unresolved_multi_assignee_list_is_cleared_and_flagged() -> None:
    item = _task_item("x", assignees=["Zenon", "Waldemar"])
    warnings = assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] is None
    assert item["assignees"] == []
    assert item["assign_everyone"] is False
    assert item["certainty"]["assignee"] == "unknown"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


def test_mixed_assignee_list_keeps_only_participants_and_flags_the_rest() -> None:
    item = _task_item("x", assignees=["patryk", "Zenon"], assignee_certainty="stated")
    warnings = assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] == "patryk"
    assert item["assignees"] == []
    assert item["certainty"]["assignee"] == "inferred"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


def test_one_element_assignees_list_is_resolved() -> None:
    item = _task_item("x", assignees=["Patryka"])
    assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] == "patryk"
    assert item["assignees"] == []


def test_reduce_never_passes_unvalidated_multi_assignees_into_the_draft() -> None:
    item = _task_item("x", assignees=["Zenon", "Waldemar"])
    warnings = reduce.validate_items([item], _ctx())
    draft = reduce.draft_item({**item, "id": "i001", "edited": False})
    assert "assignees" not in draft
    assert draft["assignee"] is None
    assert any(w["code"] == "assignee_unknown" for w in warnings)


# --- dedup and hints after dedup ---------------------------------------------------------


def _dup(window: int, **kw) -> dict:
    it = _task_item("Wszyscy sprawdzą dokumentację.", text="Sprawdzić dokumentację", **kw)
    it["window"] = window
    it["part"] = ""
    it["source"]["t_start_ms"] = 1000 + window * 100
    it["source"]["t_end_ms"] = 4000 + window * 100
    return it


def test_dedup_everyone_never_keeps_a_single_assignee() -> None:
    plain = _dup(0)
    everyone = _dup(1, assign_everyone=True, assignee_certainty="stated")
    merged = dedup.merge_duplicates([plain, everyone])
    assert len(merged) == 1
    assert merged[0]["assign_everyone"] is True
    assert merged[0]["assignee"] is None
    assert merged[0]["assignees"] == []
    assert merged[0]["assignee_name"] is None


def test_dedup_takes_over_multiple_assignees() -> None:
    plain = _dup(0)
    multi = _dup(1, assignees=["patryk", "marek"], assignee_certainty="stated")
    multi["assignee"] = "patryk"
    merged = dedup.merge_duplicates([plain, multi])
    assert len(merged) == 1
    assert merged[0]["assignees"] == ["patryk", "marek"]
    assert merged[0]["assignee"] == "patryk"


def test_assignee_hints_are_recomputed_after_dedup() -> None:
    unowned = _dup(0)
    owned = _dup(1, assignee="marek", assignee_certainty="stated")
    hints = [
        {"code": "assignee_unknown", "message": "m", "t_start_ms": 1000, "t_end_ms": 4000},
        {"code": "assignee_unknown", "message": "m", "t_start_ms": 1000, "t_end_ms": 4000},
    ]
    merged = dedup.merge_duplicates([unowned, owned])
    assert merged[0]["assignee"] == "marek"
    assert reduce.current_assignee_hints(hints, merged) == []

    still_open = dedup.merge_duplicates([_dup(0)])
    assert len(reduce.current_assignee_hints(hints, still_open)) == 1


# --- Schemas ------------------------------------------------------------------------------


def test_meeting_schema_accepts_old_tasks_without_multi_assignee_fields() -> None:
    old = reduce.draft_item(
        {**_task_item("Ja zrobię.", assignee="radek"), "id": "i001", "edited": False}
    )
    old.pop("assignees", None)
    old.pop("assign_everyone", None)
    doc = {
        "version": 1,
        "meeting_id": "20261130-100000",
        "cycle": "TEST-1",
        "short_title": "Test",
        "date": "2026-11-30",
        "language": "pl",
        "mode": "fixed",
        "template": None,
        "meeting_type": None,
        "summary": "Summary.",
        "sections": [{"id": "tasks", "title": "Tasks", "description": ""}],
        "items": [old],
        "warnings": [],
    }
    schema.validate("meeting", doc)


def test_extraction_schema_accepts_null_multi_assignee_fields() -> None:
    item = {
        "type": "task",
        "text": "Do it",
        "assignee": None,
        "assignees": None,
        "assign_everyone": None,
        "assignee_name": None,
        "due": None,
        "certainty": {"assignee": "unknown", "due": "unknown"},
        "section": None,
        "relates_to": None,
        "quote": "Do it now.",
        "time": "00:00:01",
    }
    schema.validate("extraction", {"summary": "S.", "items": [item], "status_changes": []})
    line = Line(1000, 4000, "mic", "u", "You", "Do it now.", speaker_kind="user")
    window = Window(0, 0, 5000, (line,))
    built, _ = extract.build_items({"items": [item]}, window, _ctx())
    assert built[0]["assignees"] == []
    assert built[0]["assign_everyone"] is False


# --- Round 2: other subjects, discourse words, nouns, conflicting cues ---------------------

_WITH_KAROLINA = [*PARTICIPANTS, {"id": "karolina", "name": "Karolina Mak"}]


@pytest.mark.parametrize(
    "quote",
    [
        "On przygotuje raport.",
        "Ona napisze maila.",
        "Ktoś przygotuje ofertę.",
        "Kto napisze?",
        "Trzeba zaktualizować plan.",
        "Zrobi to, a ona napisze maila.",
    ],
)
def test_sentences_about_someone_else_are_not_assigned_to_the_speaker(quote: str) -> None:
    item = _task_item(quote, speaker="Bartosz Kowalski", track="discord", assignee="marek")
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] is None
    assert item["assignee_name"] is None
    assert item["certainty"]["assignee"] == "unknown"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


@pytest.mark.parametrize(
    "quote",
    [
        "Przygotuje raport jutro.",
        "Napisze to po spotkaniu.",
    ],
)
def test_ascii_form_without_ja_is_not_a_first_person_commitment(quote: str) -> None:
    item = _task_item(quote, speaker="Bartosz Kowalski", track="discord")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] is None


def test_ja_form_without_diacritics_is_still_first_person() -> None:
    item = _task_item("Ja przygotuje raport.", speaker="Bartosz Kowalski", track="discord")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] == "bartek"


@pytest.mark.parametrize(
    ("quote", "expected"),
    [
        ("Czyli Patryk zleci CNC.", "patryk"),
        ("Dlatego Patryk zrobi to.", "patryk"),
        ("Natomiast Karolina zrobi to.", "karolina"),
    ],
)
def test_sentence_initial_discourse_word_does_not_stick_to_the_name(
    quote: str, expected: str
) -> None:
    item = _task_item(quote, speaker="Marek Nowak")
    warnings = assignment.resolve_item_assignment(
        item, _ctx(participants=_WITH_KAROLINA, owner_id="radek")
    )
    assert warnings == []
    assert item["assignee"] == expected
    assert item["assignee_name"] is None


@pytest.mark.parametrize(
    "quote",
    [
        "Projekt musi być gotowy.",
        "System sprawdzi wszystko.",
        "Dokumentację zaktualizuje Patryk.",
    ],
)
def test_capitalized_nouns_are_not_outsider_persons(quote: str) -> None:
    item = _task_item(quote, speaker="Marek Nowak", assignee="patryk", assignee_certainty="stated")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] == "patryk"
    assert item["assignee_name"] is None


@pytest.mark.parametrize(
    "quote",
    [
        "Ja zrobię model, a Patryk sprawdzi rysunki.",
        "Zrobię to, jak Patryk sprawdzi.",
    ],
)
def test_conflicting_first_and_third_person_cues_stay_unassigned(quote: str) -> None:
    item = _task_item(quote, speaker="Marek Nowak", track="discord")
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] is None
    assert item["certainty"]["assignee"] == "unknown"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


def test_one_word_name_is_ambiguous_with_a_longer_participant() -> None:
    people = [{"id": "p1", "name": "Jan"}, {"id": "p2", "name": "Jan Nowak"}]
    res = assignment.match_participant("Jan", people)
    assert res.participant_id is None
    assert res.ambiguous is True
    assert assignment.match_participant("Jan Nowak", people).participant_id == "p2"


def test_recognized_voice_that_is_not_a_participant_does_not_get_the_owner() -> None:
    item = _task_item("Zrobię to jutro.", speaker="Ola", track="mic")
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"), speaker_kind="user")
    assert item["assignee"] is None
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


@pytest.mark.parametrize(
    "quote",
    [
        "Aleks, you do the deployment checklist.",
        "Aleks, zrób checklistę wdrożenia.",
        "Aleks, ty przygotujesz raport.",
    ],
)
def test_direct_address_assigns_spoken_name_without_voice_profile(quote: str) -> None:
    item = _task_item(quote, speaker="Speaker 1", track="discord")
    warnings = assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee"] is None
    assert item["assignee_name"] == "Aleks"
    assert item["certainty"]["assignee"] == "stated"
    assert [w["code"] for w in warnings] == ["assignee_unknown"]


def test_direct_address_matches_existing_participant_by_name() -> None:
    people = [*PARTICIPANTS, {"id": "aleks", "name": "Aleksander Nowak"}]
    item = _task_item("Aleks, you do the slides.", speaker="Speaker 1", track="discord")
    warnings = assignment.resolve_item_assignment(item, _ctx(participants=people, owner_id="radek"))
    assert warnings == []
    assert item["assignee"] == "aleks"
    assert item["assignee_name"] is None
    assert item["certainty"]["assignee"] == "stated"


def test_model_spoken_name_in_assignee_field_is_kept_as_assignee_name() -> None:
    item = _task_item("Omówiliśmy budżet.", assignee="Aleks")
    assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] is None
    assert item["assignee_name"] == "Aleks"
    assert item["certainty"]["assignee"] == "inferred"


def test_compound_names_split_into_separate_participants_or_names() -> None:
    people = [
        {"id": "aleks", "name": "Aleks"},
        {"id": "paulina", "name": "Paulina"},
    ]
    # Both in participants -> one task with two assignees.
    it_both = _task_item("Aleks i Paulina przygotują prezentację.", assignee_name="Aleks i Paulina")
    warnings = assignment.resolve_item_assignment(it_both, _ctx(participants=people))
    assert warnings == []
    assert it_both["assignee"] == "aleks"
    assert it_both["assignees"] == ["aleks", "paulina"]
    assert it_both["assignee_name"] is None

    # Compound assignee_name in normalize_item_assignees splits into both participants.
    it_norm = _task_item("Prezentacja.", assignee_name="Aleks i Paulina")
    warnings_norm = assignment.normalize_item_assignees(it_norm, people)
    assert warnings_norm == []
    assert it_norm["assignee"] == "aleks"
    assert it_norm["assignees"] == ["aleks", "paulina"]
    assert it_norm["assignee_name"] is None

    # Neither in participants -> split into comma-separated separate names, never "Aleks i Paulina".
    it_out = _task_item("Aleks i Paulina przygotują prezentację.", assignee_name="Aleks i Paulina")
    assignment.normalize_item_assignees(it_out, PARTICIPANTS)
    assert it_out["assignee"] is None
    assert it_out["assignees"] == []
    assert it_out["assignee_name"] == "Aleks, Paulina"


@pytest.mark.parametrize(
    "quote",
    [
        "Słuchaj, zrób checklistę wdrożenia.",
        "Wiesz, sprawdź budżet.",
        "Proszę, przygotuj raport.",
        "Okay, check the deployment.",
        "Guys, update the board.",
        "Team, update the board.",
    ],
)
def test_vocative_filler_words_do_not_create_fake_people(quote: str) -> None:
    item = _task_item(quote, speaker="Speaker 1", track="discord")
    assignment.resolve_item_assignment(item, _ctx(owner_id="radek"))
    assert item["assignee_name"] is None
    assert item["assignee"] is None


def test_aleks_does_not_cross_ola_and_olek() -> None:
    people = [{"id": "aleks", "name": "Aleks"}, {"id": "ola", "name": "Ola"}]
    item = _task_item("Ola zrobi raport.", speaker="Speaker 1", track="discord")
    warnings = assignment.resolve_item_assignment(item, _ctx(participants=people, owner_id="radek"))
    assert item["assignee"] == "ola"
    assert not any(w["code"] == "assignee_ambiguous" for w in warnings)
    people2 = [{"id": "aleks", "name": "Aleks"}, {"id": "olek", "name": "Olek"}]
    item2 = _task_item("Olek zrobi raport.", speaker="Speaker 1", track="discord")
    assignment.resolve_item_assignment(item2, _ctx(participants=people2, owner_id="radek"))
    assert item2["assignee"] == "olek"


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("SPEAKER_00", "Speaker_00"),
        ("SPEAKER_0", "Speaker_00"),
        ("SPEAKER_01", "Speaker_01"),
        ("Speaker_1", "Speaker_01"),
        ("SPEAKER_11", "Speaker_11"),
        ("mic:SPEAKER_00", "mic:Speaker_00"),
        ("sys:SPEAKER_00", "sys:Speaker_00"),
        ("discord:SPEAKER_11", "discord:Speaker_11"),
        ("Speaker 1", "Speaker 1"),
        ("Mówca 3", "Speaker 3"),
        ("MÓWCA_01", "Speaker_01"),
        ("Speaker", None),
        ("Alice", None),
    ],
)
def test_speaker_placeholder_normalizes_padding_tracks_and_localized_labels(
    raw: str, expected: str | None
) -> None:
    assert assignment.speaker_placeholder(raw) == expected


def test_joint_task_with_placeholder_speaker_keeps_matched_and_unmatched_targets() -> None:
    # Matched participant + unnamed speaker -> keeps both participant and placeholder.
    it_matched = _task_item(
        "Spotkam się z Markiem jutro.",
        speaker="sys:SPEAKER_01",
        track="sys",
    )
    warnings = assignment.resolve_item_assignment(
        it_matched, _ctx(owner_id=None), speaker_kind="voice"
    )
    assert it_matched["assignee"] == "marek"
    assert it_matched["assignee_name"] == "sys:Speaker_01"
    assert it_matched["certainty"]["assignee"] == "unknown"
    assert len(warnings) == 1

    # Unmatched outsider + unnamed speaker -> keeps BOTH placeholder and unmatched name.
    it_unmatched = _task_item(
        "Spotkam się z Tomkiem jutro.",
        speaker="sys:SPEAKER_01",
        track="sys",
    )
    warnings2 = assignment.resolve_item_assignment(
        it_unmatched, _ctx(owner_id=None), speaker_kind="voice"
    )
    assert it_unmatched["assignee"] is None
    assert it_unmatched["assignee_name"] == "sys:Speaker_01, Tomkiem"
    assert it_unmatched["certainty"]["assignee"] == "unknown"
    assert len(warnings2) == 1


def test_normalize_item_assignees_collects_all_placeholders_and_track_prefixes() -> None:
    # Track-prefixed generic speaker id is recognized as placeholder (not ordinary name).
    it_track = _task_item("Do work.", assignee="discord:SPEAKER_00")
    assignment.normalize_item_assignees(it_track, PARTICIPANTS)
    assert it_track["assignee"] is None
    assert it_track["assignee_name"] == "discord:Speaker_00"
    assert it_track["certainty"]["assignee"] == "unknown"

    # Multiple placeholders in assignees are all preserved.
    it_multi = _task_item("Do work.")
    it_multi["assignees"] = ["SPEAKER_00", "SPEAKER_01"]
    assignment.normalize_item_assignees(it_multi, PARTICIPANTS)
    assert it_multi["assignee"] is None
    assert it_multi["assignees"] == []
    assert it_multi["assignee_name"] == "Speaker_00, Speaker_01"
    assert it_multi["certainty"]["assignee"] == "unknown"

    # Mixed real participant + placeholder preserves both.
    it_mixed = _task_item("Do work.")
    it_mixed["assignees"] = ["Marek Nowak", "SPEAKER_00"]
    assignment.normalize_item_assignees(it_mixed, PARTICIPANTS)
    assert it_mixed["assignee"] == "marek"
    assert it_mixed["assignee_name"] == "Speaker_00"
    assert it_mixed["certainty"]["assignee"] == "unknown"


def test_normalize_item_assignees_preserves_conjunction_joined_placeholders() -> None:
    it_pl = _task_item("Do work.", assignee_name="Speaker_01 i Marek Nowak")
    assignment.normalize_item_assignees(it_pl, PARTICIPANTS)
    assert it_pl["assignee"] == "marek"
    assert it_pl["assignee_name"] == "Speaker_01"
    assert it_pl["certainty"]["assignee"] == "unknown"

    it_both = _task_item("Do work.", assignee_name="Speaker_01 and Speaker 4")
    assignment.normalize_item_assignees(it_both, PARTICIPANTS)
    assert it_both["assignee"] is None
    assert it_both["assignee_name"] == "Speaker_01, Speaker 4"
    assert it_both["certainty"]["assignee"] == "unknown"


# --- BUG-36: collective / group assignees ------------------------------------------------


@pytest.mark.parametrize(
    "raw",
    [
        "@chłopaki",
        "chłopaki",
        "Chłopaki",
        "CHŁOPAKI",
        "chlopaki",
        "chłopcy",
        "dziewczyny",
        "guys",
        "Guys",
        "everyone else",
        "Everyone Else",
        "the rest",
        "reszta",
        "pozostali",
        "folks",
        "devs",
        "programiści",
    ],
)
def test_collective_subgroup_assignee_is_dropped(raw: str) -> None:
    for field in ("assignee", "assignee_name"):
        item = _task_item("Do work.", **{field: raw})
        assignment.normalize_item_assignees(item, PARTICIPANTS)
        assert item["assignee"] is None
        assert item["assignees"] == []
        assert item["assign_everyone"] is False
        assert item["assignee_name"] is None
        assert item["certainty"]["assignee"] == "unknown"


@pytest.mark.parametrize(
    "raw",
    [
        "wszyscy",
        "Wszyscy",
        "@wszyscy",
        "każdy",
        "kazdy",
        "zespół",
        "zespol",
        "cały zespół",
        "caly zespol",
        "ekipa",
        "team",
        "@team",
        "whole team",
        "everyone",
        "everybody",
        "all of us",
    ],
)
def test_collective_whole_group_assignee_maps_to_everyone(raw: str) -> None:
    for field in ("assignee", "assignee_name"):
        item = _task_item("Do work.", **{field: raw})
        assignment.normalize_item_assignees(item, PARTICIPANTS)
        assert item["assign_everyone"] is True
        assert item["assignee"] is None
        assert item["assignees"] == []
        assert item["assignee_name"] is None


def test_collective_mixed_with_concrete_person_keeps_only_concrete() -> None:
    item = _task_item("Do work.", assignee_name="Radek i chłopaki")
    assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] == "radek"
    assert item["assignees"] == []
    assert item["assign_everyone"] is False
    assert item["assignee_name"] is None


def test_extract_prompt_forbids_collective_assignees() -> None:
    from bbb_worker import prompts

    assert "chłopaki" in prompts.EXTRACT_SYSTEM
    assert "assign_everyone" in prompts.EXTRACT_SYSTEM
    assert "chłopaki" in assignment.EXTRACT_ASSIGNMENT_PROMPT_RULES


@pytest.mark.parametrize("raw", ["@chłopaki", "wszyscy"])
def test_collective_words_in_the_assignees_list_are_filtered(raw: str) -> None:
    item = _task_item("Do work.", assignees=[raw])
    assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] is None
    assert item["assignees"] == []
    assert item["assign_everyone"] is (raw == "wszyscy")


def test_collective_in_the_assignees_list_keeps_the_concrete_person() -> None:
    item = _task_item("Do work.", assignees=["radek", "chłopaki"])
    assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] == "radek"
    assert item["assign_everyone"] is False


@pytest.mark.parametrize(
    ("raw", "everyone"),
    [
        ("wszyscy / zespół", True),
        ("team + crew", True),
        ("ladies and gentlemen", False),
        ("frontend team", False),
        ("dev team", False),
        ("zespołem", True),
        ("wszystkimi", True),
        ("faceci", False),
        ("kobiety", False),
        ("men", False),
    ],
)
def test_more_collective_forms_never_become_an_assignee(raw: str, everyone: bool) -> None:
    item = _task_item("Do work.", assignee_name=raw)
    assignment.normalize_item_assignees(item, PARTICIPANTS)
    assert item["assignee"] is None
    assert item["assignee_name"] is None
    assert item["assign_everyone"] is everyone


@pytest.mark.parametrize("word", ["Team", "Pan", "Ekipa", "Chłopaki", "Wszyscy"])
def test_a_participant_named_like_a_collective_word_is_kept(word: str) -> None:
    people = [*PARTICIPANTS, {"id": "x1", "name": word}]
    for field in ("assignee", "assignee_name"):
        item = _task_item("Do work.", **{field: word.lower()})
        assignment.normalize_item_assignees(item, people)
        assert item["assignee"] == "x1", (field, word)
        assert item["assign_everyone"] is False
