"""Numbers written as words, and units with their spellings, in English and Polish."""

from __future__ import annotations

import re
from collections.abc import Callable

from .. import lang

_FORMS: dict[int, str] = {
    0: "zero",
    1: "one jeden jedna jedno jednego jednej jednym jedną",
    2: "two dwa dwie dwaj dwóch dwu dwom dwóm dwoma dwiema dwoje dwojga",
    3: "three trzy trzej trzech trzem trzema troje trojga",
    4: "four cztery czterej czterech czterem czterema czworo",
    5: "five pięć pięciu pięcioma pięcioro",
    6: "six sześć sześciu sześcioma sześcioro",
    7: "seven siedem siedmiu siedmioma siedmioro",
    8: "eight osiem ośmiu ośmioma ośmioro",
    9: "nine dziewięć dziewięciu dziewięcioma",
    10: "ten dziesięć dziesięciu dziesięcioma",
    11: "eleven jedenaście jedenastu",
    12: "twelve dozen dwanaście dwunastu",
    13: "thirteen trzynaście trzynastu",
    14: "fourteen czternaście czternastu",
    15: "fifteen piętnaście piętnastu",
    16: "sixteen szesnaście szesnastu",
    17: "seventeen siedemnaście siedemnastu",
    18: "eighteen osiemnaście osiemnastu",
    19: "nineteen dziewiętnaście dziewiętnastu",
    20: "twenty dwadzieścia dwudziestu",
    30: "thirty trzydzieści trzydziestu",
    40: "forty czterdzieści czterdziestu",
    50: "fifty pięćdziesiąt pięćdziesięciu",
    60: "sixty sześćdziesiąt sześćdziesięciu",
    70: "seventy siedemdziesiąt siedemdziesięciu",
    80: "eighty osiemdziesiąt osiemdziesięciu",
    90: "ninety dziewięćdziesiąt dziewięćdziesięciu",
    100: "hundred sto stu",
    200: "dwieście dwustu",
    300: "trzysta trzystu",
    400: "czterysta czterystu",
    500: "pięćset pięciuset",
    600: "sześćset sześciuset",
    700: "siedemset siedmiuset",
    800: "osiemset ośmiuset",
    900: "dziewięćset dziewięciuset",
    1000: "thousand tysiąc tysiące tysięcy tysiącach tysiącami",
    10**6: "million milion miliony milionów milionach",
    10**9: "billion miliard miliardy miliardów",
    10**12: "trillion bilion biliony bilionów",
}
_VALUE = {word: value for value, words in _FORMS.items() for word in words.split()}
_WORD = "|".join(sorted(_VALUE, key=len, reverse=True))
_RUN = re.compile(rf"\b(?:{_WORD})\b(?:(?:[ -]| and )(?:{_WORD})\b)*", re.IGNORECASE)
# Amounts in words that are not worked out: a source has to use the same word.
UNREADABLE = re.compile(
    r"\b(?:half|quarter|couple|twice|thrice|doubled?|tripled?|\w+fold|dozens|hundreds|thousands"
    r"|millions of|billions|trillions|pół\w*|półtor\w+|ćwierć\w*|połow\w+|\w+krotn\w+"
    r"|(?:dwu|trzy|cztero|pięcio|sześcio|dziesięcio|dwudziesto)-?"
    r"(?:letni|miesięczn|dniow|godzinn|osobow|tygodniow|procentow)\w*)\b",
    re.IGNORECASE,
)


def _value(words: list[str]) -> int:
    total = current = 0
    for word in words:
        value = _VALUE[word]
        if word == "hundred":
            current = max(current, 1) * 100
        elif value >= 1000:
            total += max(current, 1) * value
            current = 0
        else:
            current += value
    return total + current


def _is_plain_word(match: re.Match[str], word: str, english: Callable[[], bool]) -> bool:
    """Whether a lone "one" or "ten" is not a number here."""
    before = match.string[: match.start()].lower()
    after = match.string[match.end() :]
    if _VALUE[word] == 1:
        return bool(
            re.match(r" (?:of|z|ze|spośród)\b", after)
            or re.search(r"\b(?:the|this|that|which|no|each|every) $", before)
        )
    # "ten" means "this" in Polish.
    return word == "ten" and not (re.match(r" (?:\w+s\b|percent|[A-Z%])", after) or english())


def to_digits(text: str) -> str:
    """`text` with the numbers that are written as words written as digits."""

    def english() -> bool:
        return lang.dominant([text]) == "en"

    def replace(match: re.Match[str]) -> str:
        words = [w for w in re.split(r"[ -]", match.group().lower()) if w != "and"]
        # "6 thousand": a multiplier of the digits, read with them.
        if _VALUE[words[0]] >= 100 and re.search(r"\d ?$", match.string[: match.start()]):
            return match.group()
        if len(words) == 1 and _is_plain_word(match, words[0], english):
            return match.group()
        return str(_value(words))

    return _RUN.sub(replace, text)


# Canonical unit: spellings that keep their case, then spellings in any case.
_UNITS: dict[str, tuple[str, str]] = {
    "PLN": ("zł zl PLN", r"złot\w+|zlot\w+"),
    "EUR": ("EUR €", r"euro|euros"),
    "USD": (r"USD \$", r"dolar\w*|dollars?"),
    "GBP": ("GBP £", r"funt\w*|pounds?"),
    "%": ("%", r"percent|procent\w*|proc\."),
    "Nm": ("Nm", ""),
    "N": ("N", r"newtons?|niuton\w*"),
    "kg": ("kg", r"kilogram\w*|kilograms?"),
    "g": ("g", r"gram|grams|gramy|gramów"),
    "mg": ("mg", ""),
    "t": ("t", r"tonnes?|tons?|ton[ay]?"),
    "mm": ("mm", r"millimet(?:er|re)s?|milimetr\w*"),
    "cm": ("cm", r"centimet(?:er|re)s?|centymetr\w*"),
    "m": ("m", r"met(?:er|re)s?|metr(?:y|ów|a)?"),
    "km": ("km", r"kilomet(?:er|re)s?|kilometr\w*"),
    "V": ("V", r"volts?|wolt\w*"),
    "mV": ("mV", ""),
    "kV": ("kV", ""),
    "A": ("A", r"amps?|amperes?|amper\w*"),
    "mA": ("mA", ""),
    "Ah": ("Ah", ""),
    "mAh": ("mAh", ""),
    "W": ("W", r"watts?|wat(?:y|ów)?"),
    "kW": ("kW", ""),
    "MW": ("MW", ""),
    "mW": ("mW", ""),
    "Wh": ("Wh", ""),
    "kWh": ("kWh", ""),
    "Hz": ("Hz", r"hertz|herc\w*"),
    "kHz": ("kHz", ""),
    "MHz": ("MHz", ""),
    "GHz": ("GHz", ""),
    "B": ("B", r"bytes?|bajt\w*"),
    "kB": ("kB KB", ""),
    "MB": ("MB", ""),
    "GB": ("GB", ""),
    "TB": ("TB", ""),
    "ms": ("ms", r"milliseconds?|milisekund\w*"),
    "s": ("s", r"sec|seconds?|sekund\w*"),
    "min": ("min", r"minutes?|minut\w*"),
    "h": ("h", r"hours?|godzin\w*|godz\."),
    "day": ("", r"days?|dni|dzień"),
    "week": ("", r"weeks?|tydzień|tygodni\w*"),
    "month": ("", r"months?|miesi[ąę]c\w*"),
    "year": ("", r"years?|rok|roku|lat|lata"),
    "°C": ("°C", ""),
    "°F": ("°F", ""),
    "bar": ("bar", r"bars|barów|bary"),
    "Pa": ("Pa", ""),
    "kPa": ("kPa", ""),
    "MPa": ("MPa", ""),
    "rpm": ("rpm RPM", r"obr/min"),
    "inch": ("", r"inch|inches|cal[ei]?"),
    "ml": ("ml", ""),
    "l": ("l L", r"lit(?:er|re)s?|litr\w*"),
    "Ω": ("Ω Ohm Ohms ohm ohms", ""),
    "mΩ": ("mΩ mOhm mohm", ""),
    "kΩ": ("kΩ kOhm kOhms kohm kohms KOhm", ""),
    "MΩ": ("MΩ MOhm MOhms Mohm", ""),
    "F": ("F", r"farads?"),
    "mF": ("mF", ""),
    # The micro sign is a Greek mu once the text is normalised.
    "μF": ("μF uF", ""),
    "nF": ("nF", ""),
    "pF": ("pF", ""),
    "H": ("H", ""),
    "mH": ("mH", ""),
    "μH": ("μH uH", ""),
    "J": ("J", r"joules?"),
    "kJ": ("kJ", ""),
    "kN": ("kN", ""),
    "nm": ("nm", ""),
    "μm": ("μm um", ""),
    "μs": ("μs", ""),
    "ns": ("ns", ""),
    "dB": ("dB", ""),
    "dBm": ("dBm", ""),
    "bps": ("bps", ""),
    "kbps": ("kbps Kbps", ""),
    "Mbps": ("Mbps", ""),
    "Gbps": ("Gbps", ""),
    "kbit": ("kbit Kbit", ""),
    "Mbit": ("Mbit", ""),
    "Gbit": ("Gbit", ""),
    "KiB": ("KiB", ""),
    "MiB": ("MiB", ""),
    "GiB": ("GiB", ""),
}
# All-capitals spellings of units: "PLN" is also supported by "zł".
CODE_UNITS = {
    word: unit for unit, (exact, _) in _UNITS.items() for word in exact.split() if word.isupper()
}
# The symbols of units: "Mbps" is no name.
SYMBOLS = frozenset(word for exact, _ in _UNITS.values() for word in exact.split())
CURRENCIES = frozenset({"PLN", "EUR", "USD", "GBP"})
_PATTERNS = {
    unit: "|".join(
        [*(w if w.startswith("\\") else re.escape(w) for w in exact.split())]
        + ([f"(?i:{words})"] if words else [])
    )
    for unit, (exact, words) in _UNITS.items()
}
_ANY = "|".join(f"(?P<u{i}>{p})" for i, p in enumerate(_PATTERNS.values()))
_NAMES = list(_PATTERNS)
_AFTER = re.compile(rf"[ -]?(?:{_ANY})(?![^\W_])")
# A column header or a lone unit: "[A]", "(kg)", "in zł". One letter only in brackets.
_MENTION = re.compile(rf"(?<![^\W\d_])(?:{_ANY})(?![^\W_])")
_CURRENCY_BEFORE = re.compile(r"([$€£]) ?$")
_SIGNS = {"$": "USD", "€": "EUR", "£": "GBP"}


def _unit(match: re.Match[str]) -> str:
    return _NAMES[int(str(match.lastgroup)[1:])]


def unit_of(before: str, rest: str) -> str | None:
    """The unit of a number, from the text around it: "$5", "46 Nm", "90 km/h"."""
    sign = _CURRENCY_BEFORE.search(before)
    if sign:
        return _SIGNS[sign[1]]
    found = _AFTER.match(rest)
    if not found:
        return None
    unit = _unit(found)
    per = re.match(r"/([^\W\d_]+)", rest[found.end() :])
    if not per:
        return unit
    if per[1] == "s" and unit in ("kbit", "Mbit", "Gbit"):
        return f"{unit[0]}bps"
    return f"{unit}/{per[1]}"


def mentioned_units(text: str) -> set[str]:
    found = set()
    for match in _MENTION.finditer(text):
        bracketed = text[: match.start()].endswith(("[", "("))
        if len(match.group()) > 1 or bracketed or match.group() in "$€£%":
            found.add(_unit(match))
    return found


# For a date written as "3.12": a unit after it makes it a value.
NOT_A_DATE = rf"(?![\d]|[.,]\d| ?(?:{_ANY.replace('?P<u', '?P<d')})(?![^\W_]))"
