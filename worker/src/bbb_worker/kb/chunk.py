"""Splitting the text of a file into passages of the search model's tokens.

The readers produce `Block`s (a line, a paragraph, a page, a table row); this module joins and
cuts them into passages that know where they are in the file.
"""

from __future__ import annotations

import re
from collections.abc import Iterable
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

# Changes when the same file gives different passages: the index is then built again.
CHUNK_VERSION = 2

# The hard limit of the search model, special tokens included.
MAX_TOKENS = 512
# A passage is closed at a paragraph boundary once it has this many tokens.
MIN_TOKENS = 300
# A passage is never grown past this.
TARGET_TOKENS = 400

# Longer text is cut before it is given to the tokenizer.
_ENCODE_CHARS = 4000
_MAX_HEADER_CHARS = 80
_MAX_SECTION_CHARS = 200


@dataclass(frozen=True)
class Block:
    """A piece of text as a reader found it."""

    text: str
    # The part of the place shared by neighbours: "page 3", "sheet Parts", a heading path.
    section: str = ""
    # "line", "paragraph" or "row", with `number` counted from 1.
    unit: str = ""
    number: int = 0
    # A paragraph starts here: a good place to begin a new passage.
    start: bool = False
    # A table row as (column name, value); `text` is then built from it.
    cells: tuple[tuple[str, str], ...] = ()
    # The last number when neighbours were joined into one block; 0 for a single one.
    last: int = 0


@dataclass(frozen=True)
class Chunk:
    text: str
    location: str


def row_block(
    cells: Iterable[tuple[str, str]], section: str, number: int, start: bool = False
) -> Block:
    """A table row that carries the names of its columns."""
    kept = tuple((name[:_MAX_HEADER_CHARS], value) for name, value in cells if value)
    text = "; ".join(f"{name}: {value}" if name else value for name, value in kept)
    return Block(text, section=section, unit="row", number=number, start=start, cells=kept)


def load_tokenizer(model_dir: Path) -> Any:
    """The tokenizer of the search model, without its own truncation and padding."""
    from tokenizers import Tokenizer

    tokenizer = Tokenizer.from_file(str(Path(model_dir) / "tokenizer.json"))
    tokenizer.no_truncation()
    tokenizer.no_padding()
    return tokenizer


PIECE = re.compile(r"\w{1,3}|[^\w\s]")


class ApproximateTokenizer:
    """Stands in while the search model is not downloaded: search is by words only.

    It counts more tokens than the model does for ordinary text, so passages stay within the
    limit. The index is built again with the real one once the model is there.
    """

    @dataclass
    class Encoding:
        ids: list[int]
        offsets: list[tuple[int, int]]

    def encode(self, text: str) -> ApproximateTokenizer.Encoding:
        offsets = [(0, 0), *(m.span() for m in PIECE.finditer(text)), (0, 0)]
        return self.Encoding([0] * len(offsets), offsets)


def count_tokens(tokenizer: Any, text: str) -> int:
    return len(tokenizer.encode(text).ids)


def chunk(blocks: Iterable[Block], tokenizer: Any) -> list[Chunk]:
    """Passages of at most `MAX_TOKENS` tokens, in the order of the file."""
    chunks: list[Chunk] = []
    pending: list[Block] = []
    size = 0

    def flush() -> None:
        nonlocal size
        if pending:
            text = "\n".join(b.text for b in pending)
            location = _location(pending)
            chunks.extend(Chunk(part, location) for part in _fit(tokenizer, text, MAX_TOKENS))
            pending.clear()
            size = 0

    for block in blocks:
        if not block.text.strip():
            continue
        for part, tokens in _parts(tokenizer, block):
            if pending:
                first = pending[0]
                other_place = (part.section, part.unit) != (first.section, first.unit)
                full = size + tokens + 1 > TARGET_TOKENS
                if other_place or full or (part.start and size >= MIN_TOKENS):
                    flush()
            pending.append(part)
            size += tokens + 1
    flush()
    return chunks


def _location(blocks: list[Block]) -> str:
    first, last = blocks[0], blocks[-1]
    parts = [first.section[:_MAX_SECTION_CHARS]] if first.section else []
    if first.unit:
        end = last.last or last.number
        if first.number == end:
            parts.append(f"{first.unit} {first.number}")
        else:
            parts.append(f"{first.unit}s {first.number}-{end}")
    return ", ".join(parts)


def _parts(tokenizer: Any, block: Block) -> Iterable[tuple[Block, int]]:
    """The block, or its pieces when it is too long, each with its token count."""
    if len(block.text) <= _ENCODE_CHARS:
        tokens = count_tokens(tokenizer, block.text)
        if tokens <= TARGET_TOKENS:
            yield block, tokens
            return
    for text in _split_row(tokenizer, block) if block.cells else _fit(tokenizer, block.text):
        yield replace(block, text=text, cells=()), count_tokens(tokenizer, text)


def _split_row(tokenizer: Any, block: Block) -> Iterable[str]:
    """Cut a long row between cells; a long cell repeats its column name on every piece."""
    line = ""
    for name, value in block.cells:
        prefix = f"{name}: " if name else ""
        room = TARGET_TOKENS - (count_tokens(tokenizer, prefix) if prefix else 0)
        for piece in _fit(tokenizer, value, max(room, 32)):
            cell = prefix + piece
            joined = f"{line}; {cell}" if line else cell
            short = len(joined) <= _ENCODE_CHARS
            if line and not (short and count_tokens(tokenizer, joined) <= TARGET_TOKENS):
                yield line
                joined = cell
            line = joined
    if line:
        yield line


def _fit(tokenizer: Any, text: str, limit: int = TARGET_TOKENS) -> Iterable[str]:
    """Cut a text into pieces of at most `limit` tokens, between words where possible."""
    rest = text.strip()
    while rest:
        window = rest[:_ENCODE_CHARS]
        encoding = tokenizer.encode(window)
        if len(encoding.ids) <= limit:
            cut = len(window)
        else:
            # Special tokens have an empty offset; keep two tokens of room for them.
            starts = [start for start, end in encoding.offsets if end > start]
            cut = starts[min(limit - 2, len(starts) - 1)] if starts else len(window) // 2
        if cut < len(rest):
            space = max(rest.rfind(" ", 0, cut + 1), rest.rfind("\n", 0, cut + 1))
            if space > cut // 2:
                cut = space
        cut = max(cut, 1)
        # A piece can count differently on its own than inside the longer text.
        while cut > 1 and count_tokens(tokenizer, rest[:cut].strip()) > limit:
            cut = cut * 3 // 4
        piece = rest[:cut].strip()
        if piece:
            yield piece
        rest = rest[cut:].strip()
