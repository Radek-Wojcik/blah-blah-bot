"""Whether two words can be one name in two cases; Polish mostly, English plurals.

Words are folded (lowercase, no diacritics). Each word is taken back to the base forms it
could come from, and two words are one name when they share one. Only known endings and sound
changes are undone, so that "maximum" is never "Max".
"""

# ruff: noqa: SIM905  (ending lists are written as one string and split)
from __future__ import annotations

import re

# Ending: what stood there in the base form.
_RULES: tuple[tuple[str, tuple[str, ...]], ...] = (
    # Case endings of names that end with a consonant: "Jana", "Janowi", "Poznaniu".
    *((e, ("",)) for e in "u owi em iem iu ia iowi ow om ami ach s es".split()),
    # And of names that end with "a": "Anny", "Ani", "Marii", "Warszawie".
    ("a", ("", "a")),
    ("e", ("", "a")),
    ("y", ("", "a")),
    ("i", ("", "a", "ia")),
    ("ie", ("", "a")),
    ("o", ("a",)),
    # Sound changes: "Magdzie", "Robercie", "Piotrze", "Polsce", "Monice", "Kindze".
    ("dzie", ("da", "d")),
    ("cie", ("ta", "t")),
    ("rze", ("ra", "r")),
    ("sce", ("ska",)),
    ("ce", ("ka",)),
    ("dze", ("ga",)),
    ("le", ("la", "el")),
    # A vowel that drops out: "Bartka", "Pawla", "Kupca".
    *((e, ("ek",)) for e in "ka kowi kiem ku ki".split()),
    *((e, ("el",)) for e in "la lowi lem".split()),
    *((e, ("iec", "ec")) for e in "ca cowi cem".split()),
    # Countries and towns in the plural: "Niemczech", "Wloszech", "Katowicach".
    ("czech", ("cy",)),
    ("szech", ("chy",)),
    ("iec", ("cy",)),
    ("ach", ("y", "e")),
    ("om", ("y", "e")),
)

# Surnames that decline as adjectives; a man and a woman stay apart.
_ADJECTIVE = re.compile(r"(.+(?:sk|ck|dzk))(iego|iemu|imi|ich|iej|im|ie|i|a)")
_ADJECTIVE_BASES = {
    "i": "i",
    "iego": "i",
    "iemu": "i",
    "im": "i",
    "ich": "ia",
    "imi": "ia",
    "ie": "ia",
    "a": "a",
    "iej": "a",
}
# "Kowalscy", "Nowaccy".
_PLURAL = {"scy": "ski", "ccy": "cki", "dzcy": "dzki"}


def bases(word: str) -> set[str]:
    """`word` and the base forms it could be a case of."""
    found = {word}
    if adjective := _ADJECTIVE.fullmatch(word):
        found.update(adjective[1] + end for end in _ADJECTIVE_BASES[adjective[2]])
    for plural, base in _PLURAL.items():
        if word.endswith(plural):
            found.add(word.removesuffix(plural) + base)
    for ending, replacements in _RULES:
        stem = word.removesuffix(ending)
        if stem == word or len(stem) < 2:
            continue
        # Else "Kowalski" and "Kowalska" would be one.
        if ending in ("i", "ie") and stem.endswith(("sk", "ck", "dzk")):
            continue
        # Nor by a vowel that "Nowacka" never had; "Jacka" is short enough to be "Jacek".
        if replacements == ("ek",) and adjective and len(word) >= 6:
            continue
        found.update(stem + replacement for replacement in replacements)
    return found
