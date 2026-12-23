"""Deciding the mark of an answer: every number must be in its source.

The model proposes; this code decides. A checkable token is a number, a date, a month name, a
part number or other word with digits, a version, a time or an all-capitals code. An answer is
marked `project` only when each of its facts names a passage that holds all of the fact's tokens
and the sentence above them adds none of its own.

What is not checked: names written as ordinary words, units, and whether the passage really says
what the fact says about its numbers.
"""

from __future__ import annotations

import itertools
import re
import unicodedata
from collections.abc import Iterable, Sequence
from dataclasses import dataclass, field
from decimal import Decimal
from typing import Any

from .. import lang
from ..kb import contracts, db

FALLBACK = {
    "en": "Your files do not confirm this. Check it and come back with an answer.",
    "pl": "Pliki projektu tego nie potwierdzają. Warto to sprawdzić i wrócić z odpowiedzią.",
}

_MONTHS = {
    1: "january styczeń stycznia styczniu",
    2: "february luty lutego lutym",
    3: "march marzec marca marcu",
    4: "april kwiecień kwietnia kwietniu",
    5: "may maj maja maju",
    6: "june czerwiec czerwca czerwcu",
    7: "july lipiec lipca lipcu",
    8: "august sierpień sierpnia sierpniu",
    9: "september wrzesień września wrześniu",
    10: "october październik października październiku",
    11: "november listopad listopada listopadzie",
    12: "december grudzień grudnia grudniu",
}
_MONTH_OF = {name: month for month, names in _MONTHS.items() for name in names.split()}
_MONTH = "|".join(sorted(_MONTH_OF, key=len, reverse=True))
# "may" alone is a verb far more often than a month.
_LONE_MONTH = "|".join(sorted(set(_MONTH_OF) - {"may"}, key=len, reverse=True))

_NUMBER_WORDS = {
    2: "two dwa dwie dwóch dwoje",
    3: "three trzy trzech",
    4: "four cztery czterech",
    5: "five pięć pięciu",
    6: "six sześć sześciu",
    7: "seven siedem siedmiu",
    8: "eight osiem ośmiu",
    9: "nine dziewięć dziewięciu",
    10: "ten dziesięć dziesięciu",
    11: "eleven jedenaście",
    12: "twelve dwanaście",
}
_WORD_VALUE = {word: value for value, words in _NUMBER_WORDS.items() for word in words.split()}
_NUMBER_WORD = re.compile(rf"\b({'|'.join(_WORD_VALUE)})\b", re.IGNORECASE)

_ISO_DATE = re.compile(r"(?<!\d)(\d{4})-(\d{1,2})-(\d{1,2})(?!\d)")
_DOTTED_DATE = re.compile(r"(?<![\d.])(\d{1,2})([./])(\d{1,2})\2(\d{4})(?!\d)")
_DAY_MONTH = re.compile(
    rf"(?<![\d.,])(\d{{1,2}})(?:st|nd|rd|th)?[ -](?:of )?({_MONTH})\b(?: (\d{{4}})(?!\d))?"
)
_MONTH_DAY = re.compile(
    rf"\b({_MONTH}) (\d{{1,2}})(?:st|nd|rd|th)?(?![\w]|[.,]\d)(?:,? (\d{{4}})(?!\d))?"
)
_MONTH_ALONE = re.compile(rf"\b({_LONE_MONTH})\b")

_CLOCK = re.compile(r"(?<![\w:.])\d{1,2}:\d{2}(?::\d{2})?(?![\w:])")
_TOKEN = re.compile(r"[^\W_]+(?:[-./_][^\W_]+)*")
# "46Nm", "3.5mm", "12th": the number is checked, the unit is not.
_WITH_UNIT = re.compile(r"\d+(?:\.\d+)?[^\W\d_]{1,4}")
# "24-hour", "12-miesięczny": a number in a compound word.
_WITH_WORD = re.compile(r"\d+-[^\W\d_]{3,}")
_CODE = re.compile(r"(?<![^\W_])[A-ZĄĆĘŁŃÓŚŹŻ]{2,}(?=s?(?![^\W_]))")
_NOT_CODES = frozenset({"OK"})
_NUMBER = re.compile(
    r"(?:(?<![\w.,])-)?"
    r"(?:(?<![\d.,])\d{1,3}(?:[ \u00a0\u202f]\d{3})+(?![\d])(?:[.,]\d+)?|\d+(?:[.,]\d+)*)"
)
_PERCENT = re.compile(r" ?(?:%|percent\b|procent\w*|proc\.)")
_MULTIPLIER = re.compile(
    r"(?:k\b| ?(?:(tys\b|tysi[ąa]c\w*|thousand\b)|(mln\b|milion\w*|millions?\b)|(mld\b|billion\b)))"
)
_DIGITS_OR_LETTERS = re.compile(r"\d+|[^\W\d_]+")

Date = tuple[int | None, int, int]


@dataclass
class Tokens:
    """What can be checked in one piece of text."""

    # Each number as written: its possible readings and whether it is a percentage.
    numbers: list[tuple[frozenset[str], bool]] = field(default_factory=list)
    dates: list[Date] = field(default_factory=list)
    months: list[int] = field(default_factory=list)
    symbols: list[str] = field(default_factory=list)
    codes: list[str] = field(default_factory=list)


def _normalize(text: str) -> str:
    text = unicodedata.normalize("NFKC", text)
    return re.sub(r"[‐-―−]", "-", text)


def _canonical(value: Decimal) -> str:
    plain = format(value, "f")
    return plain.rstrip("0").rstrip(".") if "." in plain else plain


def _readings(raw: str) -> list[list[Decimal]]:
    """The numbers of one match, each with every way it can be read ("1,500": 1500 or 1.5)."""
    raw = re.sub(r"\s", "", raw)
    sign = -1 if raw.startswith("-") else 1
    raw = raw.lstrip("-")
    if "." in raw and "," in raw:
        decimal = "." if raw.rfind(".") > raw.rfind(",") else ","
        thousands = "," if decimal == "." else "."
        whole, _, part = raw.replace(thousands, "").rpartition(decimal)
        parts = [[f"{whole.replace(decimal, '')}.{part}"]]
    else:
        groups = re.split(r"[.,]", raw)
        grouped = len(groups) > 1 and groups[0] != "0" and all(len(g) == 3 for g in groups[1:])
        if len(groups) == 1:
            parts = [[raw]]
        elif len(groups) == 2:
            both = [".".join(groups), *(["".join(groups)] if grouped else [])]
            parts = [both]
        elif grouped:
            parts = [["".join(groups)]]
        else:  # a list without spaces
            parts = [[g] for g in groups]
    return [[sign * Decimal(value) for value in part] for part in parts]


def _is_date(month: int, day: int) -> bool:
    return 1 <= month <= 12 and 1 <= day <= 31


def _take_dates(text: str, found: Tokens) -> str:
    """Collect the dates of `text` and return it without them."""

    def take(year: str | None, month: int, day: str, match: re.Match[str]) -> str:
        if not _is_date(month, int(day)):
            return match.group()
        found.dates.append((int(year) if year else None, month, int(day)))
        return " ; "

    text = _ISO_DATE.sub(lambda m: take(m[1], int(m[2]), m[3], m), text)
    text = _DOTTED_DATE.sub(lambda m: take(m[4], int(m[3]), m[1], m), text)
    # Month names are matched in lower case; codes are read before this, from the original.
    text = text.lower()
    text = _DAY_MONTH.sub(lambda m: take(m[3], _MONTH_OF[m[2]], m[1], m), text)
    text = _MONTH_DAY.sub(lambda m: take(m[3], _MONTH_OF[m[1]], m[2], m), text)

    def month_alone(match: re.Match[str]) -> str:
        found.months.append(_MONTH_OF[match[1]])
        return " ; "

    return _MONTH_ALONE.sub(month_alone, text)


def tokens(text: str) -> Tokens:
    found = Tokens()
    text = _normalize(text)
    found.codes = [c for c in _CODE.findall(text) if c not in _NOT_CODES]
    english = lang.dominant([text]) == "en"

    def number_word(match: re.Match[str]) -> str:
        word = match[1].lower()
        # "ten" means "this" in Polish.
        return match[1] if word == "ten" and not english else str(_WORD_VALUE[word])

    text = _NUMBER_WORD.sub(number_word, text)
    text = _take_dates(text, found)

    def clock(match: re.Match[str]) -> str:
        found.symbols.append(match.group())
        return " ; "

    text = _CLOCK.sub(clock, text)

    def symbol(match: re.Match[str]) -> str:
        word = match.group()
        digits = any(c.isdigit() for c in word)
        letters = any(c.isalpha() for c in word)
        version = re.fullmatch(r"\d+(?:\.\d+){2,}", word) and not re.fullmatch(
            r"[1-9]\d{0,2}(?:\.\d{3})+", word
        )
        if not (digits and (letters or version)):
            return word
        if _WITH_UNIT.fullmatch(word) or _WITH_WORD.fullmatch(word):
            return word
        found.symbols.append(word)
        return " ; "

    text = _TOKEN.sub(symbol, text)
    for match in _NUMBER.finditer(text):
        rest = text[match.end() :]
        multiplier = _MULTIPLIER.match(rest)
        factor = 1
        if multiplier:
            factor = 10**6 if multiplier[2] else 10**9 if multiplier[3] else 1000
            rest = rest[multiplier.end() :]
        percent = bool(_PERCENT.match(rest))
        for values in _readings(match.group()):
            found.numbers.append((frozenset(_canonical(v * factor) for v in values), percent))
    return found


def _symbol_pattern(symbol: str) -> re.Pattern[str] | None:
    """The symbol as a source may write it: "KS 204" for "KS-204", never "KS-2041"."""
    parts = _DIGITS_OR_LETTERS.findall(db.fold(symbol))
    if not parts:
        return None
    pattern = re.escape(parts[0])
    for before, part in itertools.pairwise(parts):
        optional = "" if before.isdigit() and part.isdigit() else "?"
        pattern += rf"[-_./: ]{optional}{re.escape(part)}"
    return re.compile(rf"(?<![^\W_])(?<!\d[-./]){pattern}(?![^\W_])(?![-./]\d)")


class Evidence:
    """The tokens that a set of passages supports.

    The date of a meeting or task is when it was said, so it counts; the date of a document is
    only that of its file, and counts where the answer compares sources (`document_dates`).
    """

    def __init__(
        self, passages: Iterable[contracts.Passage], *, document_dates: bool = False
    ) -> None:
        self.numbers: set[str] = set()
        self.percentages: set[str] = set()
        self.dates: set[Date] = set()
        self.months: set[int] = set()
        texts: list[str] = []
        for passage in passages:
            found = tokens(passage["text"])
            for readings, percent in found.numbers:
                self.numbers |= readings
                if percent:
                    self.percentages |= readings
            dated = passage["kind"] != "document" or document_dates
            when = tokens(passage["date"] or "").dates if dated else []
            self.dates.update(found.dates, when)
            self.months.update(found.months, (month for _, month, _ in [*found.dates, *when]))
            self.numbers.update(str(y) for y, _, _ in [*found.dates, *when] if y)
            texts += [passage["text"], passage["file"], passage["location"]]
        self._raw = _normalize("\n".join(texts))
        self._folded = db.fold(self._raw)

    def has_symbol(self, symbol: str) -> bool:
        pattern = _symbol_pattern(symbol)
        return pattern is not None and bool(pattern.search(self._folded))

    def _has_code(self, code: str) -> bool:
        return bool(re.search(rf"(?<![^\W_]){code}(?=s?(?![^\W_]))", self._raw))

    def _has_date(self, date: Date) -> bool:
        year, month, day = date
        for known_year, known_month, known_day in self.dates:
            if (month, day) != (known_month, known_day):
                continue
            if year is None or year == known_year:
                return True
            if known_year is None and str(year) in self.numbers:
                return True
        return False

    def _has_number(self, readings: frozenset[str], percent: bool) -> bool:
        if readings & (self.percentages if percent else self.numbers):
            return True
        # "12.12" for a date the source writes in full.
        for reading in readings:
            short = re.fullmatch(r"(\d{1,2})\.(\d{2})", reading)
            if short and any((int(short[2]), int(short[1])) == d[1:] for d in self.dates):
                return True
        return False

    def supports(self, text: str, *, also: Evidence | None = None, question: str = "") -> bool:
        """Whether every token of `text` is here.

        `question` alone also allows its own tokens: repeating them invents nothing. With `also`
        it allows only the symbols of the question that a passage of `also` holds, such as the
        name of the project, so that "yes, 6000" is not confirmed by asking for 6000.
        """
        found = tokens(text)
        asked = tokens(question)
        known = {s.lower() for s in (*asked.symbols, *asked.codes)}
        if also is not None:
            asked = Tokens()
        asked_numbers = set().union(*(r for r, _ in asked.numbers))

        def allowed(symbol: str) -> bool:
            return symbol.lower() in known and (also is None or also.has_symbol(symbol))

        return (
            all(self._has_number(r, p) or r & asked_numbers for r, p in found.numbers)
            and all(self._has_date(d) or d in asked.dates for d in found.dates)
            and all(m in self.months or m in asked.months for m in found.months)
            and all(self.has_symbol(s) or allowed(s) for s in found.symbols)
            and all(self._has_code(c) or allowed(c) for c in found.codes)
        )


def _clean(text: str) -> str:
    return db.storable(text).strip()


def decide(
    reply: dict[str, Any],
    passages: Sequence[contracts.Passage],
    question: str,
    language: str,
) -> contracts.Answer:
    """The answer to show for the reply of the model to `passages` (numbered from 1 there).

    Facts that their passage does not support are dropped, so no source is shown that does not
    hold what is said. A sentence with a number that is in no passage is replaced.
    """
    text = _clean(reply["answer"])
    note = _clean(reply["note"] or "") or None
    basis = reply["basis"]

    if basis == "general":
        facts: list[contracts.Fact] = [
            {"text": t, "passage": None} for f in reply["facts"] if (t := _clean(f["text"]))
        ]
        if text:
            return {"mark": "general", "text": text, "facts": facts, "note": note}

    everywhere = Evidence(passages)
    facts = []
    cited: set[int] = set()
    all_sourced = True
    for fact in reply["facts"]:
        said = _clean(fact["text"])
        if not said:
            continue
        source = fact["source"]
        index = source - 1 if source is not None and 1 <= source <= len(passages) else None
        if index is not None and Evidence([passages[index]]).supports(said):
            facts.append({"text": said, "passage": index})
            cited.add(index)
            continue
        all_sourced = False
        if index is None and everywhere.supports(said, question=question):
            facts.append({"text": said, "passage": None})

    if note and not Evidence(passages, document_dates=True).supports(note, question=question):
        note = None

    if (
        basis == "files"
        and text
        and facts
        and all_sourced
        and Evidence(passages[i] for i in sorted(cited)).supports(
            text, also=everywhere, question=question
        )
    ):
        return {"mark": "project", "text": text, "facts": facts, "note": note}

    if not text or not everywhere.supports(text, question=question):
        text = FALLBACK.get(language, FALLBACK["en"])
    return {"mark": "not_in_files", "text": text, "facts": facts, "note": note}
