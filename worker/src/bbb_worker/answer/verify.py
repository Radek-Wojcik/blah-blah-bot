"""Deciding the mark of an answer: every number must be in its source.

The model proposes; this code decides. A checkable token is a number (in digits or words) with
its unit or currency, a date, a month name, a part number or other word with digits, a version,
a time, an all-capitals code or a capitalised name inside a sentence. An answer is marked
`project` only when each of its facts names a passage that holds all of the fact's tokens and
the sentence above them adds none of its own.

What is not checked: a name that only starts a sentence, ordinary words, and whether the passage
really says what the fact says about its numbers.
"""

# ruff: noqa: SIM905  (word lists are written as one string and split)
from __future__ import annotations

import itertools
import re
import unicodedata
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from decimal import MAX_PREC, Context, Decimal
from typing import Any

from .. import lang
from ..kb import contracts, db
from . import names, words

FALLBACK = {
    "en": "Your files do not confirm this. Check it and come back with an answer.",
    "pl": "Pliki projektu tego nie potwierdzają. Warto to sprawdzić i wrócić z odpowiedzią.",
}

_MONTHS = {
    1: "january styczeń stycznia styczniu styczniem",
    2: "february luty lutego lutym",
    3: "march marzec marca marcu marcem",
    4: "april kwiecień kwietnia kwietniu kwietniem",
    5: "may maj maja maju majem",
    6: "june czerwiec czerwca czerwcu czerwcem",
    7: "july lipiec lipca lipcu lipcem",
    8: "august sierpień sierpnia sierpniu sierpniem",
    9: "september wrzesień września wrześniu wrześniem",
    10: "october październik października październiku październikiem",
    11: "november listopad listopada listopadzie listopadem",
    12: "december grudzień grudnia grudniu grudniem",
}
# Read only next to a day.
_SHORT_MONTHS = "jan feb mar apr may jun jul aug sep oct nov dec".split()
_MONTH_OF = {name: month for month, names in _MONTHS.items() for name in names.split()}
_MONTH_OF |= {name: month for month, name in enumerate(_SHORT_MONTHS, 1)} | {"sept": 9}
_MONTH = "|".join(sorted(_MONTH_OF, key=len, reverse=True))
# "may" alone is a verb far more often than a month, and short forms are other words.
_LONE_MONTH = "|".join(
    sorted((n for n in _MONTH_OF if len(n) > 3 and n != "sept"), key=len, reverse=True)
)
_MAY = re.compile(
    r"\b(?:in|by|until|since|during|next|last|early|late|mid|of)[ -](may)\b", re.IGNORECASE
)
# Capitalised words that are translated rather than copied. The short month forms are not
# among them: "Jan" and "Mar" are names too.
_NOT_NAMES = frozenset(n for names in _MONTHS.values() for n in names.split()) | frozenset(
    "monday tuesday wednesday thursday friday saturday sunday poniedziałek wtorek środa czwartek "
    "piątek sobota niedziela english polish".split()
)

# The default context rounds after 28 digits, which would take two long numbers for one.
_EXACT = Context(prec=MAX_PREC)

_ISO_DATE = re.compile(r"(?<!\d)(\d{4})-(\d{1,2})-(\d{1,2})(?!\d)")
_DOTTED_DATE = re.compile(r"(?<![\d.])(\d{1,2})([./])(\d{1,2})\2(\d{4})(?!\d)")
_DAY_MONTH = re.compile(
    rf"(?<![\d.,])(\d{{1,2}})(?:st|nd|rd|th)?[ -](?:of )?({_MONTH})\b\.?(?: (\d{{4}})(?!\d))?",
    re.IGNORECASE,
)
_MONTH_DAY = re.compile(
    rf"\b({_MONTH})\.? (\d{{1,2}})(?:st|nd|rd|th)?(?![\w]|[.,]\d)(?:,? (\d{{4}})(?!\d))?",
    re.IGNORECASE,
)
_SHORT_YEAR = re.compile(rf"\b(?:{'|'.join(_SHORT_MONTHS)}|sept)\b\.? \d{{4}}(?!\d)", re.IGNORECASE)
_MONTH_ALONE = re.compile(rf"\b({_LONE_MONTH})\b", re.IGNORECASE)
# "3.12" is a date only after a word that takes one.
_SHORT_DATE = re.compile(
    r"(?<![^\W_])((?i:on|by|until|since|from|before|after|date|dated|deadline|termin\w*|dnia|dniu"
    r"|od|do|przed|po|spotkani\w+|meeting(?: of)?)(?: is| to| na)?:? )(\d{1,2})\.(\d{2})"
    + words.NOT_A_DATE
)
_NAME = re.compile(r"[^\W\d_]+")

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
# Letters after a number that change how much it is, and are no unit: "5M", "2x". Attached, or
# for the first few also after a space. Other unknown letters are not looked at.
_MAGNITUDE = re.compile(
    r"(?:(MM|M|B|G|T|tn|mn|mio|mil|bln|Bn|BN|MLN|Mln|TYS|x|X)| (MM|M|B))(?![^\W_])"
)
# A multiplier of an amount of money only: "$5M", "5 T EUR". Elsewhere "m" is metres.
_MONEY_MULTIPLIER = re.compile(r" ?(MM|bn|tn|[KkMmBT])(?![^\W_])")
_MONEY_FACTORS = {"K": 1000, "k": 1000, "M": 10**6, "m": 10**6, "MM": 10**6}
_MONEY_FACTORS |= {"B": 10**9, "b": 10**9, "bn": 10**9, "T": 10**12, "tn": 10**12}
_MULTIPLIER = re.compile(
    r"(?:[kK]\b| ?(?:(tys\b\.?|tysi[ąaę]c\w*|thousand\b)|(mln\b|milion\w*|millions?\b)"
    r"|(mld\b|miliard\w*|billions?\b|bn\b)|(hundred\b)|(bilion\w*|trillions?\b)))"
)
_DIGITS_OR_LETTERS = re.compile(r"\d+|[^\W\d_]+")

# A unit that the name of a constant states: TIMEOUT_MS, timeoutMs. "min" is left out, as it
# mostly means "minimum".
_NAME_UNITS = {
    "ms": "ms",
    "msec": "ms",
    "millis": "ms",
    "sec": "s",
    "seconds": "s",
    "minutes": "min",
    "hours": "h",
    "hz": "Hz",
    "khz": "kHz",
    "mhz": "MHz",
    "mm": "mm",
    "cm": "cm",
    "kg": "kg",
    "mv": "mV",
    "mah": "mAh",
    "kb": "kB",
    "mb": "MB",
    "bytes": "B",
    "percent": "%",
    "pct": "%",
}
# A whole literal only: in "5 * 1000" neither number is the value of the constant.
_LITERAL = r"(?P<value>\d+(?:\.\d+)?)[uUlLfF]{0,3}(?![\w.]|[,'’]\d|[ \u00a0\u202f]\d{3}(?!\d))(?![ \t]*[-+*/%<])"
_COMPARE = r"(?:<=|>=|==|<|>)"
_UNIT_NAME = "|".join(sorted(_NAME_UNITS, key=len, reverse=True))
_CAMEL_UNIT = "|".join(sorted((u.capitalize() for u in _NAME_UNITS), key=len, reverse=True))
_CONSTANT = re.compile(
    rf"(?<!\w)\w*?(?:(?<=[^\W_])_(?i:(?P<snake>{_UNIT_NAME}))|(?<=[a-z0-9])(?P<camel>{_CAMEL_UNIT}))"
    rf"(?![^\W])[\"']?(?:[ \t]*:[ \t]*[A-Za-z]\w*)?"
    rf"(?:[ \t]*(?:{_COMPARE}|=|:)[ \t]*|[ \t]+){_LITERAL}"
)
# The clock of a microcontroller counts milliseconds: "millis() - start < 3000".
_MILLIS = re.compile(
    rf"(?<!\w)millis\(\)(?:[ \t]*-[ \t]*\w+(?:\.\w+)*)?[ \t]*{_COMPARE}[ \t]*{_LITERAL}"
)
_PATH_WORD = re.compile(r"[A-Z]?[^\W\d_A-Z]+|[A-Z]+(?![a-z])")

_VERDICT = re.compile(
    r"\s*(?:yes|no|tak|nie|correct|indeed|exactly|owszem|zgadza się)\b\s*(?:[,.!:;—–-]|$)",
    re.IGNORECASE,
)

Date = tuple[int | None, int, int]


@dataclass
class Tokens:
    """What can be checked in one piece of text."""

    # Each number as written: its possible readings and its unit or currency.
    numbers: list[tuple[frozenset[str], str | None]] = field(default_factory=list)
    dates: list[Date] = field(default_factory=list)
    months: list[int] = field(default_factory=list)
    symbols: list[str] = field(default_factory=list)
    codes: list[str] = field(default_factory=list)
    names: list[str] = field(default_factory=list)
    # Amounts in words that are not worked out.
    unreadable: list[str] = field(default_factory=list)


def _normalize(text: str) -> str:
    text = unicodedata.normalize("NFKC", text)
    return re.sub(r"[‐-―−]", "-", text)


def _canonical(value: Decimal) -> str:
    plain = format(value, "f")
    return plain.rstrip("0").rstrip(".") if "." in plain else plain


def _readings(raw: str, unit: str | None, language: str) -> tuple[list[list[Decimal]], bool]:
    """The numbers of one match, and whether its one comma could mean either thing.

    "1,500" is 1500 in English and 1.5 in Polish; where the language is not clear ("") it has
    no value and only matches the same figure. A dot is a decimal point, as technical files in
    both languages write it. Money never has three decimals.
    """
    raw = re.sub(r"\s", "", raw)
    negative = raw.startswith("-")
    raw = raw.lstrip("-")
    ambiguous = False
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
            value = [".".join(groups)]
            if grouped and unit in words.CURRENCIES:
                value = ["".join(groups)]
            elif grouped and "," in raw:
                ambiguous = True
                if language != "pl":
                    value = ["".join(groups)] if language == "en" else []
            parts = [value]
        elif grouped:
            parts = [["".join(groups)]]
        else:  # a list without spaces
            parts = [[g] for g in groups]
    values = [
        [Decimal(value).copy_negate() if negative else Decimal(value) for value in part]
        for part in parts
    ]
    return values, ambiguous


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

    def short(match: re.Match[str]) -> str:
        if not _is_date(int(match[3]), int(match[2])):
            return match.group()
        found.dates.append((None, int(match[3]), int(match[2])))
        return f"{match[1]}; "

    text = _SHORT_DATE.sub(short, text)
    text = _DAY_MONTH.sub(lambda m: take(m[3], _MONTH_OF[m[2].lower()], m[1], m), text)
    text = _MONTH_DAY.sub(lambda m: take(m[3], _MONTH_OF[m[1].lower()], m[2], m), text)

    def month_alone(match: re.Match[str]) -> str:
        found.months.append(_MONTH_OF[match[1].lower()])
        return " ; "

    text = _MONTH_ALONE.sub(month_alone, text)
    found.months += [5] * len(_MAY.findall(text))
    return text


def _names(text: str) -> list[str]:
    """Capitalised words that do not start a sentence: most likely names."""
    found = []
    # "5 Jan", "Mar 3, 2026" and "Jan 2026" are dates, not people.
    dated = [m.span() for p in (_DAY_MONTH, _MONTH_DAY, _SHORT_YEAR) for m in p.finditer(text)]
    for match in _NAME.finditer(text):
        word = match.group()
        before = text[: match.start()].rstrip(" \t\"'„”(")
        if (
            len(word) >= 3
            and word[0].isupper()
            and word[1:].islower()
            and word.lower() not in _NOT_NAMES
            and word not in words.SYMBOLS
            and not (
                word.lower() in (*_SHORT_MONTHS, "sept")
                and any(start <= match.start() < end for start, end in dated)
            )
            and before
            and before[-1] not in ".!?:;•-\n|["
            and not re.match(r"[-./_]?\d", text[match.end() :])
        ):
            found.append(word)
    return found


def tokens(text: str, language: str | None = None) -> Tokens:
    """`language` is that of the whole that `text` is part of; by default it is read off it."""
    found = Tokens()
    text = _normalize(text)
    if language is None:
        language = lang.clear([text])
    found.codes = [c for c in _CODE.findall(text) if c not in _NOT_CODES]
    found.names = _names(text)
    found.unreadable = [w.lower() for w in words.UNREADABLE.findall(text)]
    text = words.to_digits(text)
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
        before, rest = text[: match.start()], text[match.end() :]
        factor, odd = 1, None
        money = _MONEY_MULTIPLIER.match(rest)
        if money and words.unit_of(before, rest[money.end() :]) in words.CURRENCIES:
            factor = _MONEY_FACTORS[money[1]]
            rest = rest[money.end() :]
        elif multiplier := _MULTIPLIER.match(rest):
            factor = (1000, 10**6, 10**9, 100, 10**12)[(multiplier.lastindex or 1) - 1]
            rest = rest[multiplier.end() :]
        elif magnitude := _MAGNITUDE.match(rest):
            # It stands as a unit of its own, marked "~".
            odd = f"~{magnitude[1] or magnitude[2]}"
        unit = odd or words.unit_of(before, rest)
        parts, ambiguous = _readings(match.group(), unit, language)
        written = re.sub(r"\s", "", match.group())
        for values in parts:
            readings = {_canonical(_EXACT.multiply(v, Decimal(factor))) for v in values}
            if ambiguous:
                # The same figure copied as written is the same, whatever it means.
                readings.add(f"={written}x{factor}")
            # "2026 roku" is a date, not an amount of years.
            is_year = unit == "year" and values and all(1900 <= v <= 2100 for v in values)
            found.numbers.append((frozenset(readings), None if is_year else unit))
    return found


def _implied_units(text: str) -> Iterable[tuple[str, str]]:
    """The `(number, unit)` pairs that code states by the name next to the number."""
    for match in _CONSTANT.finditer(text):
        name = match["snake"] or match["camel"]
        yield _canonical(Decimal(match["value"])), _NAME_UNITS[name.lower()]
    for match in _MILLIS.finditer(text):
        yield _canonical(Decimal(match["value"])), "ms"


def _symbol_pattern(symbol: str) -> re.Pattern[str] | None:
    """The symbol as a source may write it: "KS 204" for "KS-204", never "KS-2041"."""
    parts = _DIGITS_OR_LETTERS.findall(db.fold(symbol))
    if not parts:
        return None
    pattern = re.escape(parts[0])
    for before, part in itertools.pairwise(parts):
        optional = "" if before.isdigit() and part.isdigit() else "?"
        # "A4" is not the words "a 4".
        lone = any(len(p) == 1 and p.isalpha() for p in (before, part))
        separators = "[-_./]" if lone else "[-_./: ]"
        pattern += rf"{separators}{optional}{re.escape(part)}"
    return re.compile(rf"(?<![^\W_])(?<!\d[-./]){pattern}(?![^\W_])(?![-./]\d)")


def _words(text: str) -> list[str]:
    """The words of `text`; "KowalskiLab" is two."""
    found = []
    for word in _NAME.findall(text):
        cuts = [i for i in range(1, len(word)) if word[i - 1].islower() and word[i].isupper()]
        found += [word[a:b] for a, b in itertools.pairwise([0, *cuts, len(word)])]
        if cuts:
            found.append(word)
    return found


class Evidence:
    """The tokens that a set of passages supports.

    The date of a meeting or task is when it was said, so it counts; the date of a document is
    only that of its file, and counts where the answer compares sources (`document_dates`).
    """

    def __init__(
        self,
        passages: Iterable[contracts.Passage],
        *,
        document_dates: bool = False,
        languages: Mapping[str, str] | None = None,
    ) -> None:
        """`languages` holds the language of each file as a whole, "" when unclear."""
        self.numbers: set[str] = set()
        # Numbers written without a unit, and with one.
        self.bare: set[str] = set()
        self.measured: set[tuple[str, str]] = set()
        self.units: set[str] = set()
        self.dates: set[Date] = set()
        self.months: set[int] = set()
        # Words of the names of the files, folded.
        self.file_words: set[str] = set()
        texts: list[str] = []
        for passage in passages:
            found = tokens(passage["text"], (languages or {}).get(passage["file"]))
            for readings, unit in found.numbers:
                if unit and unit.startswith("~"):
                    # "5M" does not say "5"; "2x" does say 2, and "5 B" may be bytes.
                    if unit in ("~x", "~X"):
                        self.numbers |= readings
                        self.bare |= readings
                    elif unit == "~B":
                        self.measured.update((r, "B") for r in readings)
                        self.units.add("B")
                    continue
                self.numbers |= readings
                if unit:
                    self.measured.update((r, unit) for r in readings)
                    self.units.add(unit)
                else:
                    self.bare |= readings
            self.units |= words.mentioned_units(_normalize(passage["text"]))
            self.measured.update(_implied_units(_normalize(passage["text"])))
            self.file_words.update(db.fold(w) for w in _PATH_WORD.findall(passage["file"]))
            dated = passage["kind"] != "document" or document_dates
            when = tokens(passage["date"] or "").dates if dated else []
            self.dates.update(found.dates, when)
            self.months.update(found.months, (month for _, month, _ in [*found.dates, *when]))
            years = {str(y) for y, _, _ in [*found.dates, *when] if y}
            # A year of a date is not a table cell: "2026 PLN" needs its own source.
            self.numbers |= years
            texts += [passage["text"], passage["file"], passage["location"]]
        self._raw = _normalize("\n".join(texts))
        self._folded = db.fold(self._raw)
        found_words = _words(self._raw)
        self._words = {db.fold(w) for w in found_words} | self.file_words
        # What may be a name in another case: "any" is no case of "Ana".
        self._capitalised = {db.fold(w) for w in found_words if w[0].isupper()} | self.file_words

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

    def _has_number(self, readings: frozenset[str], unit: str | None) -> bool:
        """A number with a unit needs the same pair, or a bare number (a table cell) in a
        passage that names the unit."""
        if unit is None:
            return bool(readings & self.numbers)
        if unit.startswith("~"):
            values = "|".join(
                re.escape(r[1:].rpartition("x")[0])
                if r.startswith("=")
                else re.escape(r).replace(r"\.", "[.,]")
                for r in readings
            )
            pattern = rf"(?<![\d.,])(?:{values})[ -]?{re.escape(unit[1:])}(?![^\W_])"
            if re.search(pattern, self._raw):
                return True
            if unit != "~B":
                return False
            unit = "B"
        if any((r, unit) in self.measured for r in readings):
            return True
        return unit in self.units and bool(readings & self.bare)

    def _has_name(self, name: str) -> bool:
        """The name or an inflected form of it; never only the start of a longer word."""
        name = db.fold(name)
        if name in self._words:
            return True
        ours = names.bases(name)
        return any(ours & names.bases(word) for word in self._capitalised)

    def shares_a_symbol(self, text: str) -> bool:
        """Whether `text` names a part number or code that is here; units do not count."""
        found = tokens(text)
        return any(self.has_symbol(s) for s in found.symbols) or any(
            self._has_code(c) for c in found.codes if c not in words.CODE_UNITS
        )

    def supports(
        self,
        text: str,
        *,
        also: Evidence | None = None,
        question: str = "",
        topic: str = "",
        language: str | None = None,
    ) -> bool:
        """Whether every token of `text` is here.

        `question` alone also allows its own tokens: repeating them invents nothing. With `also`
        it allows only the symbols of the question that a passage of `also` holds, such as the
        name of the project, so that "yes, 6000" is not confirmed by asking for 6000. `topic` is
        a question that allows nothing but an acronym of it that names a file here.
        """
        found = tokens(text, language)
        asked = tokens(question, language)
        known = {s.lower() for s in (*asked.symbols, *asked.codes, *asked.names)}
        if also is not None:
            asked = Tokens()
        asked_numbers = set().union(*(r for r, _ in asked.numbers))

        # An acronym of the question that names a file here is what that file is about.
        asked_codes = tokens(topic or question).codes
        named = {c for c in asked_codes if db.fold(c) in self.file_words}

        def allowed(symbol: str) -> bool:
            if symbol.lower() not in known:
                return False
            return also is None or also.has_symbol(symbol)

        return (
            all(self._has_number(r, u) or r & asked_numbers for r, u in found.numbers)
            and all(self._has_date(d) or d in asked.dates for d in found.dates)
            and all(m in self.months or m in asked.months for m in found.months)
            and all(self.has_symbol(s) or allowed(s) for s in found.symbols)
            and all(
                self._has_code(c)
                or c in named
                or words.CODE_UNITS.get(c) in self.units
                or allowed(c)
                for c in found.codes
            )
            and all(self._has_name(n) or allowed(n) for n in found.names)
            and all(w in self._folded or db.fold(w) in self._folded for w in found.unreadable)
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

    texts: dict[str, list[str]] = {}
    for passage in passages:
        texts.setdefault(passage["file"], []).append(passage["text"])
    languages = {file: lang.clear(found) for file, found in texts.items()}
    # What the model wrote is in the language of the question.
    said_in = language if language in lang.SUPPORTED else ""

    def evidence(of: Iterable[contracts.Passage], **more: bool) -> Evidence:
        return Evidence(of, languages=languages, **more)

    everywhere = evidence(passages)
    if basis == "general":
        facts: list[contracts.Fact] = [
            {"text": t, "passage": None} for f in reply["facts"] if (t := _clean(f["text"]))
        ]
        # A part number or code of the files means the question is about the project.
        said_all = " . ".join([question, text, *(f["text"] for f in facts)])
        if text and not everywhere.shares_a_symbol(said_all):
            # No note: a comparison of sources has no place in common knowledge.
            return {"mark": "general", "text": text, "facts": facts, "note": None}
        note = None

    facts = []
    cited: set[int] = set()
    all_sourced = True
    for fact in reply["facts"]:
        said = _clean(fact["text"])
        if not said:
            continue
        source = fact["source"]
        index = source - 1 if source is not None and 1 <= source <= len(passages) else None
        if index is not None and evidence([passages[index]]).supports(
            said, topic=question, language=said_in
        ):
            facts.append({"text": said, "passage": index})
            cited.add(index)
            continue
        all_sourced = False
        if index is None and everywhere.supports(said, question=question, language=said_in):
            facts.append({"text": said, "passage": None})

    # Like the sentence, the note is not confirmed by what the question asks about.
    if note and not evidence(passages, document_dates=True).supports(
        note, also=everywhere, question=question, language=said_in
    ):
        note = None

    if (
        basis == "files"
        and text
        and facts
        and all_sourced
        and evidence(passages[i] for i in sorted(cited)).supports(
            text, also=everywhere, question=question, language=said_in
        )
    ):
        return {"mark": "project", "text": text, "facts": facts, "note": note}

    # A "yes" or "no" would confirm what the files do not.
    if (
        not text
        or _VERDICT.match(text)
        or not everywhere.supports(text, question=question, language=said_in)
    ):
        text = FALLBACK.get(language, FALLBACK["en"])
    return {"mark": "not_in_files", "text": text, "facts": facts, "note": note}
