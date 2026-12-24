"""Search by words and by meaning over an index, without the real model."""

import random

import numpy as np
import pytest

from bbb_worker import models
from bbb_worker.kb import db, embed, rank, search

from .kb_index_support import REVISION, WordEmbedder, add, open_index


def _files(found):
    return [p["file"] for p in found]


def _index(tmp_path, embedder=None):
    conn = open_index(tmp_path)
    add(conn, "docs/motor.md", "Silnik napędowy łazika ma moment 46 Nm")
    add(conn, "docs/battery.md", "The battery pack holds 480 Wh")
    add(conn, "notes/plan.md", "Plan spotkania zespołu w piątek")
    if embedder:
        embed.embed_pending(conn, embedder)
    return conn


def test_words_match_without_a_model_across_diacritics_and_endings(tmp_path):
    searcher = search.Searcher(_index(tmp_path))
    assert _files(searcher.search("Jaki moment ma SILNIK NAPEDOWY?"))[0] == "docs/motor.md"
    assert _files(searcher.search("lazik"))[0] == "docs/motor.md"
    # Another form of the word than in the text.
    assert _files(searcher.search("spotkanie zespole")) == ["notes/plan.md"]
    # The path is searched too.
    assert _files(searcher.search("battery")) == ["docs/battery.md"]
    assert searcher.search("zzzz") == []
    passage = searcher.search("battery")[0]
    assert passage == {
        "kind": "document",
        "file": "docs/battery.md",
        "location": "line 1",
        "date": None,
        "text": "The battery pack holds 480 Wh",
    }


@pytest.mark.parametrize(
    "question",
    [
        '"', "'", '""battery""', "battery OR", "NEAR(battery, 2)", "a:b*", "^bat", "-", "(", "AND",
        "path:battery", "{body}: x", "\x00battery", "\udcff battery", "🔋🔋🔋", "   ", "ab", "%_",
        "battery; DROP TABLE chunks; --", "x" * 2000, "co to jest",
    ],
)  # fmt: skip
def test_no_character_of_a_question_breaks_the_query(tmp_path, question):
    embedder = WordEmbedder()
    conn = _index(tmp_path, embedder)
    assert isinstance(search.Searcher(conn, embedder).search(question), list)
    assert db.counts(conn)["chunks"] == 3


def test_random_questions_do_not_break_the_query(tmp_path):
    searcher = search.Searcher(_index(tmp_path))
    chars = [chr(c) for c in range(0x250)] + ['"', "*", "(", ")", ":", "^", "+", "\u2028"]
    random.seed(1)
    for _ in range(500):
        searcher.search("".join(random.choices(chars, k=random.randint(1, 40))))


def test_compound_names_are_searched_whole_and_in_parts():
    query = search.fts_query("Gdzie jest KS-204.1 w pliku main_loop?")
    assert '"ks-204.1"' in query and '"main_loop"' in query and '"204"' in query
    assert "gdzie" not in query
    assert search.fts_query("?!") is None


def test_a_pair_of_words_finds_the_name_across_a_line_break(tmp_path):
    conn = open_index(tmp_path)
    for i in range(8):
        add(conn, f"raven{i}.md", "raven falcon torque")
        add(conn, f"weasel{i}.md", "otter weasel torque")
    add(
        conn,
        "target.md",
        "The torque of the Raven\n  Weasel assembly is listed in this longer text",
    )
    assert 'NEAR("raven" "weasel", 5)' in search.fts_query("torque of Raven Weasel")
    assert _files(search.Searcher(conn).search("torque of Raven Weasel"))[0] == "target.md"


def test_an_inflected_pair_of_names_finds_the_passage_that_has_both(tmp_path):
    conn = open_index(tmp_path)
    for i in range(12):
        add(conn, f"falcon{i}.md", "raven falcon pressure")
        add(conn, f"amber{i}.md", "amber otter pressure")
    add(conn, "target.md", "The nominal pressure of the Amber Falcon assembly is 512 kPa, checked")
    found = search.Searcher(conn).search("Pod jakim ciśnieniem pracuje Ambera Falcona?")
    assert _files(found)[0] == "target.md"


def test_a_single_word_name_is_not_outvoted_by_passages_close_in_meaning(tmp_path):
    embedder = WordEmbedder()
    conn = open_index(tmp_path)
    for i in range(30):
        add(conn, f"other{i}.md", "trzeba dokręcić śruby w zespole z siłą")
    add(conn, "target.md", "Moment dokręcania dla Vakofe wynosi 95 Nm, w długim opisie części")
    embed.embed_pending(conn, embedder)
    question = "Z jaką siłą trzeba dokręcić śruby w zespole Vakofe?"
    assert "target.md" in _files(search.Searcher(conn, embedder).search(question))


def test_a_name_keeps_all_but_its_case_ending(tmp_path):
    conn = open_index(tmp_path)
    for i in range(search.RARE_PASSAGES + 4):
        add(conn, f"a{i}.md", f"zezeka {i} ciśnienie robocze")
    add(conn, "target.md", "Ciśnienie robocze zespołu Zezemi wynosi 512 kPa, w dłuższym opisie")
    found = search.Searcher(conn).search("Jakie ciśnienie robocze ma Zezemi?")
    assert _files(found)[0] == "target.md"


def test_names_are_told_apart_by_capitals_and_digits():
    terms = search._proper_terms("Kto zatwierdza zmiany w Amber Vakofe i KS-204?")
    assert '"vakof"' in terms and 'NEAR("amber" "vakof", 5)' in terms and '"ks-204"' in terms
    assert not any("zatwierdz" in t or "kto" in t for t in terms)
    # Without any capital letter nothing tells a name apart.
    assert '"vako"' in search._proper_terms("kto zatwierdza zmiany w vakofe")


def test_a_shared_name_wins_over_many_common_words_of_another_language(tmp_path):
    conn = open_index(tmp_path)
    for i in range(10):
        add(conn, f"pl{i}.md", "po jakim czasie pracy trzeba wymienić ten element")
    add(conn, "en.md", "Service life of the Amber Bison is 633 hours")
    question = "Po jakim czasie pracy trzeba wymienić Amber Bison?"
    assert search.names_query(question).count('NEAR("amber" "bison", 5)') == 1
    assert _files(search.Searcher(conn).search(question))[0] == "en.md"


def test_one_search_alone_can_put_a_passage_among_the_first():
    words, meaning = list(range(50)), list(range(100, 150))
    words[1] = meaning[1] = 999
    first = [i for i, _ in rank.fuse([(1.0, words), (1.0, meaning)])[:6]]
    assert first[0] == 999
    assert {0, 100} <= set(first)


def test_a_very_long_question_is_capped_and_keeps_its_words():
    question = " ".join(f"word{i}x" for i in range(300))
    query = search.fts_query(question)
    assert query.count(" OR ") + 1 == search.MAX_TERMS
    assert '"word0x"' in query and " word1x" not in query


def test_the_model_reads_only_both_ends_of_a_very_long_question(tmp_path):
    read = []

    class Spy(WordEmbedder):
        def embed(self, texts):
            read.extend(texts)
            return super().embed(texts)

    embedder = Spy()
    searcher = search.Searcher(_index(tmp_path, embedder), embedder)
    read.clear()
    searcher.search("first " + "filler " * 500 + "last")
    assert len(read) == 1 and len(read[0]) <= 2 * search.MEANING_CHARS + 1
    assert read[0].startswith("first ") and read[0].endswith(" last")


def test_meaning_finds_what_shares_no_words(tmp_path):
    embedder = WordEmbedder({"akumulator": "battery"})
    conn = _index(tmp_path, embedder)
    assert search.Searcher(conn).search("akumulator") == []
    assert _files(search.Searcher(conn, embedder).search("akumulator"))[0] == "docs/battery.md"


def test_passages_without_a_vector_are_still_found_by_words(tmp_path):
    embedder = WordEmbedder()
    conn = _index(tmp_path, embedder)
    add(conn, "docs/new.md", "gearbox ratio 16:1")
    assert _files(search.Searcher(conn, embedder).search("gearbox"))[0] == "docs/new.md"


def test_vectors_of_another_model_are_not_used(tmp_path):
    embedder = WordEmbedder({"akumulator": "battery"})
    conn = _index(tmp_path, embedder)
    conn.execute("UPDATE meta SET value = 'older' WHERE key = 'model_revision'")
    assert search.Searcher(conn, embedder).search("akumulator") == []


def test_an_embedder_of_another_commit_than_the_index_is_not_used(tmp_path):
    embedder = WordEmbedder({"akumulator": "battery"})
    conn = _index(tmp_path, embedder)
    embedder.revision = "another"
    assert search.Searcher(conn, embedder).search("akumulator") == []


@pytest.mark.parametrize("kind", ["meeting", "task"])
def test_meetings_added_after_the_searcher_was_made_are_not_returned(tmp_path, kind):
    conn = open_index(tmp_path)
    add(conn, "doc.md", "the quarterly budget of the project, in a much longer passage")
    searcher = search.Searcher(conn, allowed_meetings=["ok"])
    for i in range(search.CANDIDATES + 10):
        add(conn, f"m{i}", "quarterly budget", kind=kind, meeting_id=f"m{i}")
    assert _files(searcher.search("quarterly budget")) == ["doc.md"]


def test_every_returned_passage_is_checked_and_later_candidates_fill_the_places(tmp_path):
    conn = open_index(tmp_path)
    add(conn, "secret", "one", kind="meeting", meeting_id="no")
    add(conn, "open", "two", kind="meeting", meeting_id="ok")
    add(conn, "a.md", "three")
    add(conn, "b.md", "four")
    ids = [i for i, _ in db.pending_chunks(conn, 10)]
    searcher = search.Searcher(conn, allowed_meetings=["ok"])
    assert _files(searcher.passages(ids, 2)) == ["open", "a.md"]


@pytest.mark.parametrize("kind", ["meeting", "task"])
def test_meeting_passages_are_only_returned_when_the_meeting_is_allowed(tmp_path, kind):
    embedder = WordEmbedder()
    conn = _index(tmp_path)
    add(conn, "m1", "secret budget decision", kind=kind, meeting_id="m1", date="2026-12-01")
    add(conn, "m2", "secret budget draft", kind=kind, meeting_id="m2")
    add(conn, "lost", "secret budget without a meeting", kind=kind)
    embed.embed_pending(conn, embedder)
    for model in (None, embedder):
        nothing = search.Searcher(conn, model).search("secret budget")
        assert not set(_files(nothing)) & {"m1", "m2", "lost"}
        found = search.Searcher(conn, model, allowed_meetings=["m1"]).search("secret budget")
        assert [p["file"] for p in found if p["kind"] == kind] == ["m1"]
        assert found[0]["date"] == "2026-12-01"


def test_blocked_passages_do_not_take_the_places_of_allowed_ones(tmp_path):
    conn = open_index(tmp_path)
    for i in range(search.CANDIDATES + 10):
        add(conn, f"m{i}", "quarterly budget", kind="meeting", meeting_id=f"m{i}")
    add(conn, "doc.md", "the quarterly budget of the project, in a much longer passage")
    assert _files(search.Searcher(conn).search("quarterly budget")) == ["doc.md"]


def test_a_heavier_passage_ranks_first(tmp_path):
    conn = open_index(tmp_path)
    add(conn, "a.md", "release date of the firmware")
    db.replace_file(
        conn, "s1", "b.md", [db.NewPassage("release date of the firmware", "decision", 1.5)]
    )
    assert _files(search.Searcher(conn).search("firmware release"))[0] == "b.md"


def test_fusion_weighs_the_lists_and_breaks_ties():
    fused = rank.fuse([(1.0, [1, 2]), (1.0, [2, 3])], k=1)
    assert [i for i, _ in fused] == [2, 1, 3]
    assert [i for i, _ in rank.fuse([(1.0, [1]), (3.0, [2])])] == [2, 1]
    assert [i for i, _ in rank.fuse([(1.0, [2]), (1.0, [1])])] == [1, 2]
    assert [i for i, _ in rank.fuse([(1.0, [1, 2])], boosts={2: 2.0})] == [2, 1]


def test_batches_are_built_by_length_and_rows_keep_the_order_of_the_texts():
    class Encoding:
        def __init__(self, text):
            self.ids = [1] * len(text)

    class Tokenizer:
        def encode_batch(self, texts):
            return [Encoding(t) for t in texts]

    batches = []
    model = embed.Embedder.__new__(embed.Embedder)
    model._tokenizer = Tokenizer()

    def run(ids):
        batches.append([len(row) for row in ids])
        return np.array([[len(row)] for row in ids], dtype=np.float32)

    model._run = run
    rows = model.embed(["x" * n for n in (9, 1, 8, 2, 7, 3)])
    assert rows[:, 0].tolist() == [9, 1, 8, 2, 7, 3]
    assert batches == [[1, 2, 3, 7], [8, 9]]
    assert embed.quantize(np.array([[1.0, -1.0, 0.0]])).tolist() == [[127, -127, 0]]


def test_a_missing_model_means_search_by_words(tmp_path, monkeypatch, capsys):
    def missing(key):
        raise models.ModelMissing(f"{tmp_path} is missing")

    monkeypatch.setattr(models, "local_path", missing)
    assert embed.load_embedder() is None
    assert str(tmp_path) not in capsys.readouterr().err


class _Ordered:
    """Vectors that put the passages by meaning in a set order: answer, fillers, then the rest."""

    revision = REVISION

    def embed(self, texts):
        def angle(text):
            if text.endswith("?") or "36 kg" in text:
                return 0.0
            return 0.3 if "filler" in text else 1.2

        return np.array([[np.cos(angle(t)), np.sin(angle(t))] for t in texts], dtype=np.float32)


@pytest.mark.parametrize(
    ("question", "answer", "rival"),
    [
        ("Ile waży cały pojazd?", "The curb mass is 36 kg", "Pojazd stoi w garażu"),
        ("How heavy is the whole vehicle?", "Całkowita masa: 36 kg", "The vehicle is in the shed"),
    ],
)
def test_the_closest_passage_in_the_other_language_comes_first(tmp_path, question, answer, rival):
    conn = open_index(tmp_path)
    add(conn, "rival.md", rival)
    add(conn, "answer.md", answer)
    for i in range(8):
        add(conn, f"filler{i}.md", f"filler {i}")
    embed.embed_pending(conn, _Ordered())
    assert _files(search.Searcher(conn, _Ordered()).search(question))[0] == "answer.md"


def test_the_language_of_a_text_is_told_only_when_it_shows():
    assert search._language("Jaka jest masa łazika?") == "pl"
    assert search._language("What is the mass of the rover?") == "en"
    assert search._language("BLDC-480K 46 Nm") is None


@pytest.mark.parametrize(
    "question",
    [
        "What is this project?",
        "What's this project about?",
        "Describe the project",
        "Jaki jest cel tego projektu?",
        "O czym jest ten projekt?",
        "Co to za projekt?",
        "Na czym polega projekt?",
    ],
)
def test_a_general_question_gets_the_readme(tmp_path, question):
    conn = open_index(tmp_path)
    add(conn, "docs/README.md", "A greenhouse that waters itself.", "It uses rain.")
    add(conn, "vendor/lib/README.md", "Buttons.")
    for i in range(8):
        add(conn, f"notes{i}.md", f"What is this project, projekt cel {i}")
    found = search.Searcher(conn).search(question)
    assert _files(found)[:2] == ["docs/README.md", "docs/README.md"]
    assert found[0]["text"] == "A greenhouse that waters itself."
    assert len(found) == search.TOP_K
    assert "vendor/lib/README.md" not in _files(found)


def test_a_question_about_a_detail_of_the_project_gets_no_extra_place(tmp_path):
    conn = open_index(tmp_path)
    add(conn, "README.md", "A greenhouse that waters itself.")
    add(conn, "budget.md", "The budget of this project is 500.")
    found = search.Searcher(conn).search("What is the budget of this project?")
    assert _files(found) == ["budget.md"]
