"""Passages: the token limits and the place of each."""

import os
from pathlib import Path

import pytest
from tokenizers import Regex, Tokenizer, models, pre_tokenizers, processors

from bbb_worker.kb import chunk
from bbb_worker.kb.chunk import Block, row_block


def _tokenizer(pattern):
    tokenizer = Tokenizer(models.WordLevel({"<unk>": 0, "<bos>": 1}, unk_token="<unk>"))
    tokenizer.pre_tokenizer = pre_tokenizers.Split(Regex(pattern), "removed", invert=True)
    tokenizer.post_processor = processors.TemplateProcessing(
        single="<bos> $A", special_tokens=[("<bos>", 1)]
    )
    return tokenizer


WORDS = _tokenizer(r"\S+")
# Every character is a token: the worst case for text without spaces.
CHARS = _tokenizer(r".")


def _check(chunks, tokenizer):
    assert chunks
    assert max(chunk.count_tokens(tokenizer, c.text) for c in chunks) <= chunk.MAX_TOKENS


def test_lines_are_joined_and_keep_their_numbers():
    blocks = [
        Block(f"word{n} " * 20, section="Power", unit="line", number=n, start=n % 5 == 1)
        for n in range(1, 101)
    ]
    chunks = chunk.chunk(blocks, WORDS)
    _check(chunks, WORDS)
    assert chunks[0].location == "Power, lines 1-15"
    assert chunks[1].location.startswith("Power, lines 16-")
    assert chunks[-1].location.endswith("-100")


def test_a_new_section_starts_a_new_passage():
    chunks = chunk.chunk([Block("a", section="page 1"), Block("b", section="page 2")], WORDS)
    assert [(c.text, c.location) for c in chunks] == [("a", "page 1"), ("b", "page 2")]


@pytest.mark.parametrize("tokenizer", [WORDS, CHARS])
def test_no_passage_is_over_the_limit_and_nothing_is_lost(tokenizer):
    text = " ".join(f"w{n}" for n in range(3000)) + " " + "x" * 20_000
    chunks = chunk.chunk([Block(text, section="page 1")], tokenizer)
    _check(chunks, tokenizer)
    assert "".join(c.text for c in chunks).replace(" ", "") == text.replace(" ", "")
    assert {c.location for c in chunks} == {"page 1"}


def test_rows_carry_their_column_names_even_when_cut():
    long = " ".join(["value"] * 900)
    blocks = [
        row_block([("Part", "R1"), ("Note", long)], "sheet Parts", 2),
        row_block([("Part", "R2"), ("Note", "")], "sheet Parts", 3),
    ]
    chunks = chunk.chunk(blocks, WORDS)
    _check(chunks, WORDS)
    assert chunks[0].text.startswith("Part: R1")
    assert all("Note: value" in c.text for c in chunks[:-1])
    assert chunks[-1].text.endswith("Part: R2")
    assert chunks[-1].location == "sheet Parts, rows 2-3"


@pytest.mark.models
def test_the_real_tokenizer_keeps_the_limit():
    folder = os.environ.get("BBB_SEARCH_MODEL_DIR")
    if not folder:
        pytest.skip("BBB_SEARCH_MODEL_DIR is not set")
    tokenizer = chunk.load_tokenizer(Path(folder))
    texts = [
        "Zażółć gęślą jaźń. " * 4000,
        "x" * 30_000,
        "漢字テスト" * 3000,
        "a,b;c|" * 5000,
        "\U0001f600 " * 3000,
    ]
    for text in texts:
        chunks = chunk.chunk([Block(text)], tokenizer)
        _check(chunks, tokenizer)
        kept = "".join("".join(c.text.split()) for c in chunks)
        assert kept == "".join(text.split())
    rows = [row_block([("Opis", "rezystor " * 700)], "", 2)]
    _check(chunk.chunk(rows, tokenizer), tokenizer)
