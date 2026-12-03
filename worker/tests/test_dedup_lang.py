from bbb_worker import dedup, lang


def item(text, window, start_s, *, type="task", assignee=None, due=None, verified=True, match=1.0):
    return {
        "type": type,
        "text": text,
        "assignee": assignee,
        "due": due,
        "certainty": {
            "assignee": "stated" if assignee else "unknown",
            "due": "stated" if due else "unknown",
        },
        "section": None,
        "relates_to": None,
        "window": window,
        "source": {
            "track": "mic",
            "speaker": "user",
            "t_start_ms": start_s * 1000,
            "t_end_ms": start_s * 1000 + 5000,
            "quote": text,
            "verified": verified,
            "match": match,
        },
    }


def test_duplicates_across_the_overlap_collapse():
    a = item("Alex prepares the monitor mount design", 0, 890)
    b = item("Alex prepares the monitor mount design.", 1, 892)
    merged = dedup.merge_duplicates([a, b])
    assert len(merged) == 1


def test_distinct_items_stay():
    a = item("Alex prepares the monitor mount design", 0, 890)
    b = item("Sam orders the aluminium profiles", 1, 892)
    c = item("Alex prepares the monitor mount design", 1, 4000)  # same text, far in time
    d = item("Alex prepares the monitor mount design", 1, 893, type="decision")
    assert len(dedup.merge_duplicates([a, b, c, d])) == 4


def test_items_of_one_window_are_never_merged():
    a = item("Alex prepares the monitor mount design", 0, 100)
    b = item("Alex prepares the monitor mount design", 0, 105)
    assert len(dedup.merge_duplicates([a, b])) == 2


def test_containment_merges_a_shortened_statement():
    a = item("Order the aluminium profiles for the mount", 0, 890)
    b = item("Order the aluminium profiles for the mount from the new supplier", 1, 895)
    assert len(dedup.merge_duplicates([a, b])) == 1


def test_short_containment_does_not_merge():
    a = item("Fix it", 0, 890)
    b = item("Fix it in the staging environment before the release", 1, 895)
    assert len(dedup.merge_duplicates([a, b])) == 2


def test_verified_item_wins_and_takes_over_missing_fields():
    unverified = item(
        "Alex prepares the mount design",
        0,
        890,
        assignee="alex",
        due="2026-11-20",
        verified=False,
        match=0.5,
    )
    verified = item("Alex prepares the mount design", 1, 892)
    (merged,) = dedup.merge_duplicates([unverified, verified])
    assert merged["source"]["verified"] is True
    assert merged["assignee"] == "alex" and merged["due"] == "2026-11-20"
    assert merged["certainty"] == {"assignee": "stated", "due": "stated"}


def test_more_complete_item_wins_and_certainty_takes_the_best():
    a = item("Alex prepares the mount design", 0, 890, assignee="alex")
    a["certainty"]["assignee"] = "inferred"
    b = item("Alex prepares the mount design", 1, 892, assignee="alex", due="2026-11-20")
    (merged,) = dedup.merge_duplicates([a, b])
    assert merged["due"] == "2026-11-20"
    assert merged["certainty"]["assignee"] == "stated"


def test_merge_does_not_mutate_the_inputs():
    a = item("Alex prepares the mount design", 0, 890)
    b = item("Alex prepares the mount design", 1, 892, assignee="alex")
    dedup.merge_duplicates([a, b])
    assert a["assignee"] is None and a["certainty"]["assignee"] == "unknown"


def test_result_is_ordered_by_time():
    items = [item("third thing to do soon", 0, 500), item("first thing to do", 0, 10)]
    assert [i["text"] for i in dedup.merge_duplicates(items)] == [
        "first thing to do",
        "third thing to do soon",
    ]


def test_assignee_name_merges_and_conflicts_without_keyerror():
    a = item("Opróżnić plecak", 0, 100)
    a["assignee_name"] = None
    b = item("Opróżnić plecak", 1, 105)
    b["assignee_name"] = "Marek"
    b["certainty"]["assignee"] = "stated"
    (merged,) = dedup.merge_duplicates([a, b])
    assert merged["assignee"] is None
    assert merged["assignee_name"] == "Marek"
    assert merged["certainty"]["assignee"] == "stated"

    c = item("Opróżnić plecak", 0, 200)
    c["assignee_name"] = "Marek"
    c["certainty"]["assignee"] = "stated"
    d = item("Opróżnić plecak", 1, 205)
    d["assignee_name"] = "Tomek"
    d["certainty"]["assignee"] = "stated"
    assert len(dedup.merge_duplicates([c, d])) == 2


def test_identical_tasks_from_same_utterance_for_two_people_merge_into_one_multi_assignee_task():
    a = item("Przygotować prezentację", 0, 1000, assignee="aleks")
    a["certainty"]["assignee"] = "stated"
    b = item("Przygotować prezentację", 0, 1000, assignee="paulina")
    b["certainty"]["assignee"] = "stated"
    merged = dedup.merge_duplicates([a, b])
    assert len(merged) == 1
    assert merged[0]["assignee"] == "aleks"
    assert merged[0]["assignees"] == ["aleks", "paulina"]
    assert merged[0]["certainty"]["assignee"] == "stated"


# Language ----------------------------------------------------------------------------------

PL = [
    "Dobrze, ustalmy to jeszcze dzisiaj, bo mamy mało czasu.",
    "Zrobię to na piątek, jak będzie można.",
]
EN = [
    "Okay, we need to decide this today because we are running out of time.",
    "I will do it by Friday.",
]


def test_explicit_language_wins():
    assert lang.resolve("pl", "en", EN) == "pl"
    assert lang.resolve("en", "pl", PL) == "en"


def test_auto_follows_the_text():
    assert lang.resolve("auto", "und", PL) == "pl"
    assert lang.resolve("auto", "und", EN) == "en"
    assert lang.resolve("auto", "en", PL) == "pl"  # ASR said English, the text is Polish


def test_auto_uses_the_asr_language_when_the_text_does_not_decide():
    assert lang.resolve("auto", "pl", ["ok", "mhm"]) == "pl"
    assert lang.resolve("auto", "en", []) == "en"


def test_auto_tie_goes_to_english():
    assert lang.resolve("auto", "und", []) == "en"
    assert lang.resolve("auto", "de", ["xyz"]) == "en"


def test_mixed_speech_with_a_clear_majority():
    mixed = [*PL, *PL, EN[1]]
    assert lang.resolve("auto", "en", mixed) == "pl"


def test_a_whitespace_assignee_name_does_not_make_an_item_more_complete():
    blank = item("Opróżnić plecak", 0, 100)
    blank["assignee_name"] = "   "
    empty = item("Opróżnić plecak", 1, 105)
    assert dedup._completeness(blank) == dedup._completeness(empty)


def test_merging_an_equal_name_keeps_the_best_certainty():
    a = item("Opróżnić plecak", 0, 100)
    a["assignee_name"] = "Marek"
    a["certainty"]["assignee"] = "stated"
    b = item("Opróżnić plecak", 1, 105)
    b["assignee_name"] = "marek"
    b["certainty"]["assignee"] = "inferred"
    (merged,) = dedup.merge_duplicates([a, b])
    assert merged["certainty"]["assignee"] == "stated"


def test_distinct_similar_tasks_in_one_segment_are_not_glued_together():
    a = item("Aleks wyśle raport do klienta", 0, 5000, assignee="aleks")
    b = item("Paulina wyśle raport do zarządu", 0, 5000, assignee="paulina")
    merged = dedup.merge_joint_tasks([a, b])
    assert len(merged) == 2
    assert {m["assignee"] for m in merged} == {"aleks", "paulina"}
    assert all(not m.get("assignees") for m in merged)
