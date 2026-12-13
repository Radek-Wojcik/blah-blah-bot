"""Task assignment resolution for extracted meeting items.

Applies deterministic assignment rules on top of model extraction output:
1. First-person commitments ("ja zrobię", "I will...") go to the recognized speaker of
   that utterance. The marked owner (`owner_participant_id`) only decides utterances
   whose speaker was not recognized (e.g. "You", "Speaker 1", "Unknown").
2. Joint meeting/sync commitments ("spotkam się z X", "umówię się z X", "ustalę z X",
   "meet with X") assign both the speaker and X (matched by name, Polish inflection,
   and diminutive).
3. Third-person assignments ("X zleci / zrobi / przygotuje", "X will...") assign X.
4. Multi-person ("X i Y ...") and "everyone" ("wszyscy", "każdy", "everyone") use
   `assignees` and `assign_everyone`.
5. Undecidable or ambiguous cases stay unassigned (`certainty.assignee = "unknown"`)
   with a confirmation hint warning — never guessed.
"""

from __future__ import annotations

import re
import unicodedata
from collections.abc import Sequence
from dataclasses import dataclass
from typing import Any

_POLISH_FOLD = str.maketrans(
    {
        "ą": "a",
        "ć": "c",
        "ę": "e",
        "ł": "l",
        "ń": "n",
        "ó": "o",
        "ś": "s",
        "ź": "z",
        "ż": "z",
    }
)

# Polish given-name groups (all folded, lowercase): the first entry is the canonical name, the
# rest are diminutives. A diminutive shared by two canonical names (e.g. "bartek") appears in
# both groups, so it matches either name but the two canonical names never match each other.
_DIMINUTIVE_GROUPS: tuple[tuple[str, ...], ...] = (
    ("radoslaw", "radek", "radzio"),
    ("bartlomiej", "bartek"),
    ("bartosz", "bartek"),
    ("patryk", "patryczek"),
    ("marek", "mareczek"),
    ("tomasz", "tomek", "tomcio"),
    ("katarzyna", "kasia", "kaska"),
    ("anna", "ania", "anka"),
    ("hanna", "hania"),
    ("krzysztof", "krzysiek", "krzys"),
    ("maciej", "maciek"),
    ("piotr", "piotrek", "piotrus"),
    ("pawel", "pawelek"),
    ("michal", "michalek"),
    ("jan", "janek", "jas"),
    ("grzegorz", "grzesiek", "grzes"),
    ("wojciech", "wojtek"),
    ("jakub", "kuba"),
    ("mateusz", "mati"),
    ("aleksandra", "ola", "olka"),
    ("aleksander", "olek", "alek"),
    # "Aleks" is gender-neutral: it only matches the full names (see _given_match).
    ("aleks",),
    ("magdalena", "magda"),
    ("malgorzata", "gosia", "goska"),
    ("barbara", "basia"),
    ("zofia", "zosia"),
    ("joanna", "asia"),
    ("agnieszka", "aga"),
    ("stanislaw", "staszek", "stas"),
    ("zbigniew", "zbyszek"),
    ("przemyslaw", "przemek"),
    ("sebastian", "seba"),
    ("dawid", "dawidek"),
    ("szymon", "szymek"),
    ("lukasz", "lukaszek"),
    ("marcin", "marcinek"),
    ("damian", "damianek"),
    ("daniel", "danielek"),
    ("karol", "karolek"),
    ("karolina", "karolcia"),
    ("natalia", "natka"),
    ("marta", "marcia"),
    ("monika", "monia"),
    ("dorota", "dorka"),
    ("ewa", "ewka"),
    ("mikolaj", "miki"),
    ("dominik", "domi"),
    ("adam", "adas"),
    ("filip", "fifi"),
    ("robert", "robek"),
)

# name -> canonical names it can denote.
_IDENTITIES: dict[str, set[str]] = {}
for _group in _DIMINUTIVE_GROUPS:
    for _name in _group:
        _IDENTITIES.setdefault(_name, set()).add(_group[0])

# Polish case suffixes ordered longest-first (includes noun and -ski/-cki surname endings).
_POLISH_SUFFIXES = (
    "iego",
    "iemu",
    "iem",
    "owi",
    "ami",
    "ach",
    "ego",
    "emu",
    "ich",
    "ych",
    "em",
    "im",
    "ym",
    "om",
    "ie",
    "iu",
    "a",
    "e",
    "i",
    "o",
    "u",
    "y",
)

_GENERIC_SPEAKER_RE = re.compile(
    r"^(?:[A-Za-z0-9_-]+:\s*)?(?:speaker|mówca|mowca|participant|uczestnik)(?:[\s_-]*\d+)?$",
    re.IGNORECASE,
)
_NUMBERED_SPEAKER_RE = re.compile(
    r"^(?:(?P<track>[A-Za-z0-9_-]+):\s*)?"
    r"(?:speaker|mówca|mowca|participant|uczestnik)"
    r"(?P<sep>[\s_-]*)(?P<num>\d+)$",
    re.IGNORECASE,
)
_GENERIC_SPEAKER_LABELS = frozenset({"you", "unknown", "ty", "ja", "me", "none", "null", "n/a", ""})
_RECORDER_SPEAKER_LABELS = frozenset({"you", "ja", "me"})


def speaker_placeholder(speaker: str | None) -> str | None:
    """Return a normalized placeholder for an unnamed numbered speaker, or None.

    - Diarization IDs (`SPEAKER_00`, `Speaker_1`, `mic:SPEAKER_00`) are normalized to
      zero-padded 0-based `Speaker_NN` (preserving track prefix when present so
      `mic:SPEAKER_00` and `sys:SPEAKER_00` never collapse).
    - Localized 1-based space labels (`Speaker 2`, `Mówca 3`) stay space-separated
      (`Speaker 2`, `Speaker 3`) so they never collide with 0-based diarization IDs.
    """
    if not speaker:
        return None
    cleaned = speaker.strip()
    m = _NUMBERED_SPEAKER_RE.fullmatch(cleaned)
    if not m:
        return None
    track = m.group("track")
    sep = m.group("sep")
    num = m.group("num")
    is_localized_space = (
        track is None and sep.strip() == "" and sep != "" and not num.startswith("0")
    )
    if is_localized_space:
        return f"Speaker {int(num)}"
    padded = f"{int(num):02d}"
    if track:
        return f"{track}:Speaker_{padded}"
    return f"Speaker_{padded}"


_NAME_TOKEN = r"[A-ZĄĆĘŁŃÓŚŹŻ][a-ząćęłńóśźż]{1,24}"

# Pattern A: Everyone. Only a real assignment construction counts ("wszyscy sprawdzą ...",
# "każdy z nas musi ...", "everyone should ..."); a passing "żeby wszyscy widzieli" does not.
# Matched against the diacritic-folded quote, so the patterns below are ASCII.
_EVERYONE_RE = re.compile(
    r"\b(?:wszyscy|kazdy|caly\s+zespol|everyone|everybody|all\s+of\s+us|whole\s+team|"
    r"each\s+of\s+us)\s+(?:z\s+nas\s+)?(?:"
    r"(?:zrobia|przygotuja|sprawdza|wysla|przesla|napisza|przeczytaja|uzupelnia|zajma\s+sie|"
    r"poprawia|dopisza|zaktualizuja|dostarcza|zamowia|ogarna|zrobi|przygotuje|sprawdzi|"
    r"wysle|przesle|napisze|przeczyta|uzupelni|zajmie\s+sie|poprawi|dopisze|zaktualizuje|"
    r"dostarczy|zamowi|ogarnie|musi|musza|powinien|powinna|powinni)|"
    r"(?:ma|maja)\s+(?:\w+\s+)?\w+c|"
    r"(?:must|should|needs?\s+to|has\s+to|have\s+to|"
    r"will\s+(?:do|prepare|check|send|write|review|update|fix|read|submit|provide|handle|take)|"
    r"(?:is|are)\s+going\s+to\s+(?:do|prepare|check|send|write|review|update|fix|read|"
    r"submit|provide|handle|take))"
    r")\b",
)

# Pattern B: Joint meeting / sync with X (1st person + X)
_FULL_NAME = rf"{_NAME_TOKEN}(?:\s+{_NAME_TOKEN})?"
_MEET_WITH_PL_RE = re.compile(
    r"\b(?i:(?:ja\s+)?(?:spotkam|spotkamy|umówię|umowie|ustalę|ustale|"
    r"porozmawiam|pogadam|skontaktuję|skontaktuje|przedyskutuję|przedyskutuje|"
    r"omówię|omowie|zdzwonię|zdzwonie)\s+(?:się\s+|sie\s+)?z(?:e)?)\s+"
    rf"(?P<targets>{_FULL_NAME}(?:\s+(?:i|oraz|,)\s+{_FULL_NAME})*)",
)
_MEET_WITH_EN_RE = re.compile(
    r"\b(?i:i(?:'ll|\s+will|\s+am\s+going\s+to|\s+can)?\s+"
    r"(?:meet|sync|talk|speak|catch\s+up|check\s+in|follow\s+up)\s+(?:with|to))\s+"
    rf"(?P<targets>{_FULL_NAME}(?:\s+(?:and|,)\s+{_FULL_NAME})*)",
)

# Pattern C: Multiple named people acting ("Patryk i Marek przygotują ...")
_MULTI_SUBJECT_PL_RE = re.compile(
    rf"\b(?P<targets>{_FULL_NAME}(?:\s+(?:i|oraz)\s+{_FULL_NAME})+)\s+"
    r"(?:zrobią|zrobia|przygotują|przygotuja|sprawdzą|sprawdza|zlecą|zleca|"
    r"wyślą|wysla|zamówią|zamowia|napiszą|napisza|ogarną|ogarna|zajmą|zajma|"
    r"dopiszą|dopisza|poprawią|poprawia|zaktualizują|zaktualizuja|załatwią|zalatwia|"
    r"mają|maja|muszą|musza|wezmą|wezma)\b",
)
_MULTI_SUBJECT_EN_RE = re.compile(
    rf"\b(?P<targets>{_FULL_NAME}(?:\s+and\s+{_FULL_NAME})+)\s+"
    r"(?:will|should|to|can|are\s+going\s+to)\b",
)

# Pattern D: Third-person named assignment ("Patryk zleci CNC", "Marek przygotuje ...")
_THIRD_PERSON_PL_RE = re.compile(
    rf"\b(?P<target>{_FULL_NAME})\s+(?:to\s+)?"
    r"(?:zleci|zrobi|przygotuje|sprawdzi|wyśle|wysle|zamówi|zamowi|napisze|"
    r"ogarnie|zajmie\s+(?:się|sie)|dopisze|poprawi|zaktualizuje|prześle|przesle|"
    r"podeśle|podesle|załatwi|zalatwi|zadzwoni|weźmie|wezmie|bierze|ma\s+(?:zrobić|zrobic|"
    r"przygotować|przygotowac|sprawdzić|sprawdzic|zamówić|zamowic|wysłać|wyslac|"
    r"napisać|napisac|zlecić|zlecic|do\s+zrobienia)|musi\s+\w+)\b",
)
_THIRD_PERSON_EN_RE = re.compile(
    rf"\b(?P<target>{_FULL_NAME})\s+"
    r"(?:will|is\s+going\s+to|has\s+to|needs\s+to)\s+"
    r"(?:do|prepare|check|order|send|write|handle|assign|fix|update|review|call|book|create)\b",
)

# Pattern D2: Direct address / vocative assignment ("Aleks, you do X", "Aleks, zrób X",
# "Aleks i Paulina, przygotujcie X")
_DIRECT_ADDRESS_PL_RE = re.compile(
    rf"\b(?P<targets>{_FULL_NAME}(?:\s+(?:i|oraz)\s+{_FULL_NAME})*),\s+"
    r"(?:(?:proszę|prosze)\s+)?"
    r"(?:(?:ty|wy)\s+(?:to\s+)?(?:zrobisz|zrobicie|przygotujesz|przygotujecie|sprawdzisz|"
    r"sprawdzicie|wyślesz|wyslesz|wyślecie|wyslecie|zamówisz|zamowisz|napiszesz|ogarniesz|"
    r"ogarniecie|zajmiesz|zajmiecie|załatwisz|zalatwisz|weźmiesz|wezmiesz|masz|macie)|"
    r"(?:zrób|zrob|zróbcie|zrobcie|przygotuj|przygotujcie|sprawdź|sprawdz|sprawdźcie|"
    r"sprawdzcie|wyślij|wyslij|wyślijcie|wyslijcie|zamów|zamow|napisz|napiszcie|ogarnij|"
    r"ogarnijcie|zajmij\s+(?:się|sie)|zajmijcie\s+(?:się|sie)|załatw|zalatw|podeślij|"
    r"podeslij|prześlij|przeslij|zaktualizuj|popraw|dopisuj|dopisz|weź|wez|zadzwoń|zadzwon))\b",
)
_DIRECT_ADDRESS_EN_RE = re.compile(
    rf"\b(?P<targets>{_FULL_NAME}(?:\s+and\s+{_FULL_NAME})*),\s+"
    r"(?:(?:please\s+)?(?:you(?:'ll|\s+will|\s+can|\s+should)?\s+)?"
    r"(?:do|prepare|check|order|send|write|handle|take\s+care\s+of|take|fix|update|"
    r"review|call|book|create|finish|submit)|"
    r"can\s+you\s+(?:do|prepare|check|order|send|write|handle|take|fix|update|review|call|book|create))\b",
)

# Pattern E: First-person singular commitment ("ja zrobię", "zrobię to", "I will...")
_FIRST_PERSON_PL_RE = re.compile(
    r"\b(?:ja\s+(?:to\s+)?(?:zrobię|zrobie|przygotuję|przygotuje|wyślę|wysle|"
    r"sprawdzę|sprawdze|zamówię|zamowie|napiszę|napisze|ogarnę|ogarne|"
    r"zadzwonię|zadzwonie|dopiszę|dopisze|poprawię|poprawie|zaktualizuję|zaktualizuje|"
    r"podeślę|podesle|prześlę|przesle|załatwię|zalatwie|zajmę|zajme|"
    r"wezmę|wezme|biorę|biore|zlecę|zlece|sprawdzam|robię|robie|mam\s+zrobić|mam\s+zrobic)|"
    # Without "ja" only forms that are not also a third-person spelling: "przygotuje",
    # "napisze", "wysle" without diacritics may be "he/she will ...".
    r"(?:zrobię|zrobie|przygotuję|wyślę|sprawdzę|sprawdze|"
    r"zamówię|zamowie|napiszę|ogarnę|ogarne|zadzwonię|zadzwonie|"
    r"dopiszę|poprawię|poprawie|zaktualizuję|"
    r"podeślę|prześlę|załatwię|zalatwie|zajmę\s+(?:się|sie)|"
    r"zajme\s+(?:się|sie)|wezmę\s+to|wezme\s+to|biorę\s+to|biore\s+to|zlecę|zlece))\b",
    re.IGNORECASE,
)
_FIRST_PERSON_EN_RE = re.compile(
    r"\b(?:i(?:'ll|\s+will|\s+am\s+going\s+to|'m\s+going\s+to|\s+can\s+take|"
    r"\s+can\s+do|\s+can\s+handle|\s+can\s+check|\s+can\s+send|\s+can\s+prepare))\b",
    re.IGNORECASE,
)

# Undecidable / impersonal cues (no guessing!)
_IMPERSONAL_RE = re.compile(
    r"\b(?:trzeba|należy|nalezy|ktoś|ktos|kto|ktokolwiek|kogoś|kogos|może\s+ktoś|moze\s+ktos|"
    r"powinno\s+(?:się|sie)|warto\s+by|someone\s+(?:needs|should|has|must)|"
    r"somebody\s+(?:needs|should|has|must)|needs\s+to\s+be\s+done)\b",
    re.IGNORECASE,
)

# Someone else is the subject: "On przygotuje raport", "a ona napisze". English "on" (the
# preposition) is excluded by the lookahead.
_OTHER_SUBJECT_RE = re.compile(
    r"(?:^|[.!?;,]\s*|\b(?:a|bo|ale|że|ze|czyli|więc|wiec)\s+)(?:on|ona|ono|oni|one)\s+"
    r"(?!(?:the|a|an|my|our|this|that|next|monday|tuesday|wednesday|thursday|friday|"
    r"saturday|sunday|\d)\b)\w+",
    re.IGNORECASE,
)

# Words that may be capitalized at sentence start but are not person names.
_NON_NAME_WORDS = frozenset(
    {
        "a",
        "ale",
        "czyli",
        "dlatego",
        "natomiast",
        "zatem",
        "jednak",
        "bo",
        "dobra",
        "dobrze",
        "dzieki",
        "hej",
        "ok",
        "okej",
        "oczywiscie",
        "pojutrze",
        "pozniej",
        "rano",
        "sluchajcie",
        "super",
        "tez",
        "takze",
        "wczoraj",
        "wieczorem",
        "wlasnie",
        "wtedy",
        "czy",
        "dla",
        "do",
        "dzis",
        "dzisiaj",
        "i",
        "ja",
        "jeszcze",
        "jutro",
        "kazdy",
        "kiedy",
        "kto",
        "ktos",
        "moze",
        "my",
        "na",
        "nalezy",
        "nie",
        "no",
        "o",
        "od",
        "on",
        "ona",
        "oni",
        "po",
        "potem",
        "przed",
        "przez",
        "razem",
        "sobie",
        "tak",
        "tam",
        "ten",
        "teraz",
        "to",
        "trzeba",
        "tu",
        "tutaj",
        "ty",
        "w",
        "we",
        "wiec",
        "wszyscy",
        "wy",
        "z",
        "za",
        "ze",
        "zeby",
        "everyone",
        "everybody",
        "someone",
        "somebody",
        "they",
        "it",
        "this",
        "that",
        "then",
        "next",
        "maybe",
        "today",
        "tomorrow",
        "please",
        "let",
        "team",
        "sluchaj",
        "sluchajmy",
        "slyszysz",
        "wiesz",
        "wiecie",
        "prosze",
        "okay",
        "guys",
        "folks",
        "sure",
        "listen",
        "look",
        "hi",
        "hello",
        "yes",
        "zespol",
        "ludzie",
        "chlopaki",
        "chlopcy",
        "dziewczyny",
        "panowie",
        "panie",
        "ekipa",
        "grupa",
        "reszta",
        "pozostali",
        "pozostale",
        "inni",
        "inne",
        "boys",
        "girls",
        "ladies",
        "people",
        "others",
        "crew",
        "gang",
        "rest",
    }
)

# Collective / group words that denote the whole meeting group -> map to `assign_everyone = True`.
# Stored folded (lowercase, diacritics stripped, whitespace collapsed).
_COLLECTIVE_EVERYONE_TERMS = frozenset(
    {
        # English
        "everyone",
        "everybody",
        "all",
        "all of us",
        "all of you",
        "all of them",
        "all hands",
        "we all",
        "each of us",
        "everyone here",
        "everyone on the call",
        "team",
        "the team",
        "whole team",
        "the whole team",
        "entire team",
        "the entire team",
        "group",
        "the group",
        "whole group",
        "the whole group",
        "crew",
        "the crew",
        "gang",
        "the gang",
        # Polish (nominative + common inflections)
        "wszyscy",
        "wszystkie",
        "wszystkich",
        "wszystkim",
        "kazdy",
        "kazda",
        "kazdego",
        "kazdy z nas",
        "my wszyscy",
        "wy wszyscy",
        "zespol",
        "zespolu",
        "zespolowi",
        "caly zespol",
        "calego zespolu",
        "calemu zespolowi",
        "grupa",
        "grupy",
        "grupie",
        "cala grupa",
        "calej grupy",
        "calej grupie",
        "ekipa",
        "ekipy",
        "ekipie",
        "cala ekipa",
        "calej ekipy",
        "calej ekipie",
        "caly team",
        "calego teamu",
        "teamu",
        "teamowi",
        "zespolem",
        "calym zespolem",
        "wszystkimi",
        "kazdym",
        "kazdej",
        "kazdemu",
    }
)

# Collective / subgroup / vague group words that must NEVER become a concrete `@assignee`
# and do not unambiguously mean the whole group -> drop the assignee (unassigned).
_COLLECTIVE_DROP_TERMS = frozenset(
    {
        # English
        "guys",
        "the guys",
        "boys",
        "the boys",
        "girls",
        "the girls",
        "ladies",
        "gentlemen",
        "men",
        "women",
        "folks",
        "people",
        "everyone else",
        "everybody else",
        "anyone",
        "anybody",
        "someone",
        "somebody",
        "nobody",
        "no one",
        "rest",
        "the rest",
        "rest of us",
        "the rest of us",
        "rest of the team",
        "the rest of the team",
        "others",
        "the others",
        "devs",
        "developers",
        "the devs",
        "the developers",
        "engineers",
        "designers",
        "frontend",
        "backend",
        "qa",
        "marketing",
        "sales",
        "management",
        "clients",
        "client",
        "customers",
        "customer",
        # Polish (nominative + common inflections)
        "chlopaki",
        "chlopakow",
        "chlopakom",
        "chlopakami",
        "chlopcy",
        "chlopcow",
        "chlopcom",
        "dziewczyny",
        "dziewczyn",
        "dziewczynom",
        "dziewczynami",
        "panowie",
        "panow",
        "panom",
        "panie",
        "paniom",
        "ludzie",
        "ludzi",
        "ludziom",
        "reszta",
        "reszty",
        "reszcie",
        "reszta zespolu",
        "pozostali",
        "pozostale",
        "pozostalych",
        "pozostalym",
        "inni",
        "inne",
        "innych",
        "innym",
        "ktos",
        "ktokolwiek",
        "nikt",
        "programisci",
        "programistow",
        "deweloperzy",
        "graficy",
        "zarzad",
        "zarzadu",
        "klienci",
        "klientow",
        "faceci",
        "facetow",
        "kobiety",
        "kobiet",
        "mezczyzni",
        "mezczyzn",
        "deweloperow",
        "programistom",
    }
)

# Last words that make "<role or department> <word>" a subgroup ("dev team", "design group").
_COLLECTIVE_SUFFIXES = frozenset(
    {
        "team",
        "teams",
        "devs",
        "developers",
        "group",
        "members",
        "crew",
        "zespol",
        "zespolu",
        "zespolem",
        "grupa",
        "grupy",
        "ekipa",
        "ekipy",
    }
)


def fold_polish(text: str) -> str:
    """Lowercase and fold Polish and general Latin diacritics to ASCII."""
    folded = text.strip().casefold().translate(_POLISH_FOLD)
    decomposed = unicodedata.normalize("NFKD", folded)
    return "".join(ch for ch in decomposed if not unicodedata.combining(ch))


def classify_collective_assignee(name: str | None) -> str | None:
    """Classify a raw assignee token as a collective term:

    - `"everyone"`: whole-group term (maps to `assign_everyone = True`).
    - `"drop"`: subgroup or vague collective term (dropped / unassigned).
    - `None`: not a collective term.
    """
    if not name or not isinstance(name, str):
        return None
    cleaned = name.strip().lstrip("@").strip(" .,;:!?\"'()[]")
    normalized = " ".join(fold_polish(cleaned).split())
    if not normalized:
        return None
    if normalized in _COLLECTIVE_EVERYONE_TERMS:
        return "everyone"
    if normalized in _COLLECTIVE_DROP_TERMS:
        return "drop"
    words = normalized.split()
    is_compound = re.search(r"[,;/+&]", normalized) or {"i", "and", "oraz"} & set(words)
    if len(words) > 1 and words[-1] in _COLLECTIVE_SUFFIXES and not is_compound:
        return "drop"
    return None


def _is_participant_token(token: str, participants: Sequence[dict[str, str]]) -> bool:
    """True when `token` is the id, full name, given name or surname of a participant, so a
    person who happens to be called like a collective word ("Team", "Pan") is never dropped."""
    wanted = fold_polish(token.strip().lstrip("@").strip(" .,;:!?\"'()[]"))
    if not wanted:
        return False
    for p in participants:
        name = fold_polish(str(p.get("name") or ""))
        words = name.split()
        known = {fold_polish(str(p.get("id") or "")), name}
        if words:
            known.update((words[0], words[-1]))
        if wanted in known:
            return True
    return False


def collective_kind_for(token: str, participants: Sequence[dict[str, str]]) -> str | None:
    """`classify_collective_assignee`, except that a concrete participant is never collective."""
    if _is_participant_token(token, participants):
        return None
    return classify_collective_assignee(token)


def _strip_fleeting_e(stem: str) -> str | None:
    """Map Polish fleeting-e forms like 'marek' -> 'mark', 'krzysiek' -> 'krzysk', 'pawel' -> 'pawl'."""
    if len(stem) >= 5 and stem.endswith("iek"):
        return stem[:-3] + "k"
    if len(stem) >= 4 and stem[-2] == "e" and stem[-1] in ("k", "l", "c"):
        return stem[:-2] + stem[-1]
    return None


def name_stems(token: str, min_len: int = 3) -> set[str]:
    """Normalized stems of a single name token, accounting for Polish inflection and fleeting -e-."""
    base = fold_polish(token)
    if not base:
        return set()
    stems = {base}
    fe = _strip_fleeting_e(base)
    if fe and len(fe) >= min_len:
        stems.add(fe)
    for suf in _POLISH_SUFFIXES:
        if base.endswith(suf):
            cut = base[: -len(suf)]
            if len(cut) >= min_len:
                stems.add(cut)
                fe_cut = _strip_fleeting_e(cut)
                if fe_cut and len(fe_cut) >= min_len:
                    stems.add(fe_cut)
    return stems


# stem of a known given name -> canonical names (short stems allowed: "Ewy" -> "ew").
_STEM_INDEX: dict[str, set[str]] = {}
for _name, _canon in _IDENTITIES.items():
    for _stem in name_stems(_name, min_len=2):
        _STEM_INDEX.setdefault(_stem, set()).update(_canon)


def given_name_identities(token: str) -> set[str]:
    """Canonical given names a token can denote (inflected or diminutive); empty if unknown."""
    for stem in sorted(name_stems(token, min_len=2), key=lambda s: (-len(s), s)):
        if stem in _STEM_INDEX:
            return set(_STEM_INDEX[stem])
    return set()


_ALEKS_FULL_NAMES = frozenset({"aleksander", "aleksandra"})


def _given_match(query: str, candidate: str) -> bool:
    ids_q, ids_c = given_name_identities(query), given_name_identities(candidate)
    if ids_q and ids_c:
        if ids_q & ids_c:
            return True
        # "Aleks" matches only the full names, never the diminutives (Ola / Olek).
        fq, fc = fold_polish(query), fold_polish(candidate)
        return (fq == "aleks" and fc in _ALEKS_FULL_NAMES) or (
            fc == "aleks" and fq in _ALEKS_FULL_NAMES
        )
    if ids_q or ids_c:
        return False
    return bool(name_stems(query) & name_stems(candidate))


def _surname_match(query: str, candidate: str) -> bool:
    return bool(name_stems(query) & name_stems(candidate))


@dataclass(frozen=True)
class MatchResult:
    participant_id: str | None
    ambiguous: bool = False
    candidates: tuple[str, ...] = ()


def _name_tokens(name: str) -> list[str]:
    return [t for t in re.split(r"[\s\-]+", name.strip()) if t]


def match_participant(name: str | None, participants: Sequence[dict[str, str]]) -> MatchResult:
    """Match a name/id/inflection/diminutive to a unique participant.

    A one-word query matches a participant's given name or surname; a two-word query must
    match both given name and surname, so a participant known only by a given name never
    matches "Given Surname". Returns `ambiguous=True` with `participant_id=None` if multiple
    participants match so callers never guess.
    """
    if not name or not participants:
        return MatchResult(None)
    raw = " ".join(name.split()).strip()
    if not raw:
        return MatchResult(None)
    raw_cf = raw.casefold()
    raw_folded = fold_polish(raw)
    if raw_folded in _GENERIC_SPEAKER_LABELS or _GENERIC_SPEAKER_RE.fullmatch(raw):
        return MatchResult(None)

    # 1. Exact id or exact full name match.
    exact = [
        p["id"]
        for p in participants
        if raw_cf in (p["id"].casefold(), p["name"].strip().casefold())
        or raw_folded == fold_polish(p["name"])
    ]
    single_word = len(raw.split()) == 1
    exact_id = [p["id"] for p in participants if raw_cf == p["id"].casefold()]
    if len(exact_id) == 1:
        return MatchResult(exact_id[0])
    if len(exact) == 1 and not single_word:
        return MatchResult(exact[0])
    if len(exact) > 1:
        return MatchResult(None, ambiguous=True, candidates=tuple(exact))

    # 2. Given name / diminutive / surname with Polish inflection.
    query_tokens = _name_tokens(raw)
    if not query_tokens:
        return MatchResult(None)

    matches: list[str] = []
    for p in participants:
        p_tokens = _name_tokens(p["name"])
        if not p_tokens:
            continue
        p_surnames = p_tokens[1:]
        if len(query_tokens) == 1:
            ok = _given_match(query_tokens[0], p_tokens[0]) or any(
                _surname_match(query_tokens[0], s) for s in p_surnames
            )
        else:
            ok = (
                bool(p_surnames)
                and _given_match(query_tokens[0], p_tokens[0])
                and any(_surname_match(query_tokens[-1], s) for s in p_surnames)
            )
        if ok and p["id"] not in matches:
            matches.append(p["id"])

    if len(matches) == 1:
        return MatchResult(matches[0])
    if len(matches) > 1:
        return MatchResult(None, ambiguous=True, candidates=tuple(matches))
    return MatchResult(None)


def is_recognized_speaker(speaker: str | None) -> bool:
    if not speaker:
        return False
    cleaned = speaker.strip()
    if not cleaned:
        return False
    if fold_polish(cleaned) in _GENERIC_SPEAKER_LABELS:
        return False
    return _GENERIC_SPEAKER_RE.fullmatch(cleaned) is None


def resolve_speaker(
    speaker: str | None,
    track: str | None,
    participants: Sequence[dict[str, str]],
    owner_participant_id: str | None,
    speaker_kind: str = "",
) -> tuple[str | None, str]:
    """Resolve the speaker of a first-person utterance.

    A recognized speaker maps to the matching participant and never to the owner; a
    recognized name that matches nobody (or several people) stays unresolved. The marked
    owner (`owner_participant_id`) only decides utterances of the recorder's own voice
    ("You", the microphone) whose speaker was not recognized. Remote or unknown speakers
    (sources, "Unknown", generic voices on other tracks) are never mapped to the owner.
    """
    if is_recognized_speaker(speaker):
        m = match_participant(speaker, participants)
        if m.participant_id is not None:
            return m.participant_id, "stated"
        return None, "unknown"

    speaker_folded = fold_polish(speaker or "")
    remote = speaker_kind in ("source", "unknown") or speaker_folded == "unknown"
    local = (
        speaker_kind == "user"
        or speaker_folded in _RECORDER_SPEAKER_LABELS
        or (track or "").casefold() == "mic"
    )
    if (
        not remote
        and local
        and owner_participant_id
        and any(p["id"] == owner_participant_id for p in participants)
    ):
        return owner_participant_id, "stated"
    return None, "unknown"


def _clean_target(raw: str) -> str:
    """Drop sentence-start words ("Jutro Patryk" -> "Patryk") captured with a name."""
    tokens = raw.split()
    while len(tokens) > 1 and fold_polish(tokens[0]) in _NON_NAME_WORDS:
        tokens.pop(0)
    return " ".join(tokens)


def _split_target_names(raw_targets: str) -> list[str]:
    parts = re.split(r"\s+(?:i|oraz|and|&)\s+|,\s*|;\s*", raw_targets.strip(), flags=re.IGNORECASE)
    out: list[str] = []
    seen: set[str] = set()
    for part in parts:
        tok = _clean_target(part.strip(" .,;:!?\"'()[]"))
        folded = fold_polish(tok)
        if (
            tok
            and folded not in _NON_NAME_WORDS
            and folded not in _GENERIC_SPEAKER_LABELS
            and _GENERIC_SPEAKER_RE.fullmatch(tok) is None
            and folded not in seen
        ):
            seen.add(folded)
            out.append(tok)
    return out


def split_compound_names(raw: str) -> list[str]:
    """Split a compound person string like 'Aleks i Paulina' or 'Aleks, Paulina' into
    individual cleaned names, dropping generic speaker labels and duplicates."""
    return _split_target_names(raw)


def _hint_warning(item: dict[str, Any], message: str) -> dict[str, Any]:
    src = item.get("source") or {}
    return {
        "code": "assignee_unknown",
        "message": message,
        "t_start_ms": src.get("t_start_ms"),
        "t_end_ms": src.get("t_end_ms"),
    }


def _ambiguous_warning(item: dict[str, Any], name: str) -> dict[str, Any]:
    return _hint_warning(
        item,
        f"Assignee '{name}' matches multiple project participants - "
        f"confirm who owns: {item['text'][:80]}",
    )


def _outsider_warning(item: dict[str, Any], name: str) -> dict[str, Any]:
    return _hint_warning(
        item,
        f"'{name}' is not a project participant - confirm assignees for: {item['text'][:80]}",
    )


def _set_unassigned(item: dict[str, Any]) -> None:
    item["assignee"] = None
    item["assignees"] = []
    item["assign_everyone"] = False
    item["assignee_name"] = None
    item["certainty"]["assignee"] = "unknown"


def _set_single(item: dict[str, Any], pid: str, certainty: str) -> None:
    item["assignee"] = pid
    item["assignees"] = []
    item["assign_everyone"] = False
    item["assignee_name"] = None
    item["certainty"]["assignee"] = certainty


def _set_multiple(item: dict[str, Any], pids: list[str], certainty: str) -> None:
    deduped: list[str] = []
    for pid in pids:
        if pid not in deduped:
            deduped.append(pid)
    if not deduped:
        _set_unassigned(item)
    elif len(deduped) == 1:
        _set_single(item, deduped[0], certainty)
    else:
        item["assignee"] = deduped[0]
        item["assignees"] = deduped
        item["assign_everyone"] = False
        item["assignee_name"] = None
        item["certainty"]["assignee"] = certainty


def _set_everyone(item: dict[str, Any], certainty: str = "stated") -> None:
    item["assignee"] = None
    item["assignees"] = []
    item["assign_everyone"] = True
    item["assignee_name"] = None
    item["certainty"]["assignee"] = certainty


def _resolve_targets(
    names: list[str], participants: Sequence[dict[str, str]]
) -> tuple[list[str], list[str], str | None]:
    """Match names to participants: (matched ids, unmatched names, first ambiguous name)."""
    matched: list[str] = []
    unmatched: list[str] = []
    for name in names:
        m = match_participant(name, participants)
        if m.ambiguous:
            return [], [], name
        if m.participant_id is None:
            unmatched.append(name)
        elif m.participant_id not in matched:
            matched.append(m.participant_id)
    return matched, unmatched, None


def _third_person_subject(
    quote: str, participants: Sequence[dict[str, str]], item: dict[str, Any]
) -> tuple[str, str] | None:
    """The named subject of a third-person commitment: ("participant", id),
    ("ambiguous", name), ("outsider", name) or None when there is none we can trust.

    A sentence-initial discourse word glued to the name ("Czyli Patryk") is dropped when the
    last word alone is a given name that matches. A capitalized word is only a person outside
    the project when it is a known given name or the model named the same person.
    """
    third_match = _THIRD_PERSON_PL_RE.search(quote) or _THIRD_PERSON_EN_RE.search(quote)
    if not third_match:
        return None
    tname = _clean_target(third_match.group("target").strip())
    tokens = tname.split()
    # A dative form ("Patrykowi wyślę") is the object of the sentence, not its subject.
    if fold_polish(tokens[-1]).endswith("owi") or fold_polish(tname) in _NON_NAME_WORDS:
        return None
    m = match_participant(tname, participants)
    if m.ambiguous:
        return "ambiguous", tname
    if m.participant_id is not None:
        return "participant", m.participant_id
    if len(tokens) > 1 and given_name_identities(tokens[-1]):
        m = match_participant(tokens[-1], participants)
        if m.ambiguous:
            return "ambiguous", tokens[-1]
        if m.participant_id is not None:
            return "participant", m.participant_id
        if not given_name_identities(tokens[0]):
            return None
    model_names = {
        fold_polish(v)
        for v in (item.get("assignee"), item.get("assignee_name"))
        if isinstance(v, str) and v.strip()
    }
    if given_name_identities(tokens[0]) or fold_polish(tname) in model_names:
        return "outsider", tname
    return None


def resolve_item_assignment(
    item: dict[str, Any],
    context: dict[str, Any],
    *,
    speaker_label: str | None = None,
    speaker_kind: str = "",
) -> list[dict[str, Any]]:
    """Apply assignment rules in place to one extracted item; return any confirmation hints."""
    participants: list[dict[str, str]] = context.get("participants", [])
    owner_id: str | None = context.get("owner_participant_id")
    warnings: list[dict[str, Any]] = []

    # Ensure multi-assignee keys exist cleanly on the item.
    item.setdefault("assignees", [])
    item.setdefault("assign_everyone", False)

    if item.get("type") != "task":
        # Only tasks have an owner to confirm: normalize, but raise no hint.
        normalize_item_assignees(item, participants)
        return warnings

    source = item.get("source") or {}
    quote = str(source.get("quote") or "").strip()
    speaker = str(
        speaker_label if speaker_label is not None else (source.get("speaker") or "")
    ).strip()
    track = str(source.get("track") or "").strip()

    # Rule A: "everyone" / "wszyscy" / "każdy" in a real assignment construction.
    if quote and _EVERYONE_RE.search(fold_polish(quote)):
        _set_everyone(item, "stated")
        return warnings

    # Rule B: "I will meet X" / "spotkam się z X" -> assigns speaker AND X
    meet_match = _MEET_WITH_PL_RE.search(quote) or _MEET_WITH_EN_RE.search(quote)
    if meet_match:
        target_names = _split_target_names(meet_match.group("targets"))
        matched_targets, unmatched, ambiguous = _resolve_targets(target_names, participants)
        if ambiguous is not None:
            _set_unassigned(item)
            warnings.append(_ambiguous_warning(item, ambiguous))
            return warnings

        speaker_id, speaker_cert = resolve_speaker(
            speaker, track, participants, owner_id, speaker_kind=speaker_kind
        )
        if speaker_id is None:
            placeholder = speaker_placeholder(speaker)
            if placeholder is not None and matched_targets:
                _set_multiple(item, matched_targets, "unknown")
                item["assignee_name"] = ", ".join([placeholder, *unmatched])
            elif placeholder is not None:
                _set_unassigned(item)
                item["assignee_name"] = ", ".join([placeholder, *unmatched])
            else:
                # Half of the owners is unknown: assigning only X would be a guess.
                _set_unassigned(item)
            warnings.append(
                _hint_warning(
                    item,
                    f"Speaker was not recognized for joint task - confirm assignees for: "
                    f"{item['text'][:80]}",
                )
            )
            return warnings

        combined = [speaker_id] + [t for t in matched_targets if t != speaker_id]
        sure = not unmatched and speaker_cert == "stated"
        _set_multiple(item, combined, "stated" if sure else "inferred")
        if unmatched:
            warnings.append(_outsider_warning(item, unmatched[0]))
        return warnings

    # Rule C: Multiple named subjects ("Patryk i Marek przygotują ...", "Aleks i Paulina ...")
    multi_match = _MULTI_SUBJECT_PL_RE.search(quote) or _MULTI_SUBJECT_EN_RE.search(quote)
    if multi_match:
        target_names = _split_target_names(multi_match.group("targets"))
        matched_ids, unmatched, ambiguous = _resolve_targets(target_names, participants)
        if ambiguous is not None:
            _set_unassigned(item)
            warnings.append(_ambiguous_warning(item, ambiguous))
            return warnings
        if len(matched_ids) >= 2:
            _set_multiple(item, matched_ids, "inferred" if unmatched else "stated")
            if unmatched:
                item["assignee_name"] = ", ".join(unmatched)
                warnings.append(_outsider_warning(item, unmatched[0]))
            return warnings
        if matched_ids and unmatched:
            _set_single(item, matched_ids[0], "inferred")
            item["assignee_name"] = ", ".join(unmatched)
            warnings.append(_outsider_warning(item, unmatched[0]))
            return warnings
        if len(unmatched) >= 2 and all(
            given_name_identities(n.split()[0])
            or fold_polish(n)
            in fold_polish(
                " ".join(
                    str(v)
                    for v in (
                        item.get("assignee"),
                        item.get("assignee_name"),
                        *(item.get("assignees") or []),
                    )
                    if isinstance(v, str)
                )
            )
            for n in unmatched
        ):
            item["assignee"] = None
            item["assignees"] = []
            item["assign_everyone"] = False
            item["assignee_name"] = ", ".join(unmatched)
            item["certainty"]["assignee"] = "stated"
            warnings.append(_outsider_warning(item, unmatched[0]))
            return warnings

    # Rule C2: Direct address / vocative assignment ("Aleks, you do X", "Aleks, zrób X",
    # "Aleks i Paulina, przygotujcie X")
    direct_match = _DIRECT_ADDRESS_PL_RE.search(quote) or _DIRECT_ADDRESS_EN_RE.search(quote)
    if direct_match:
        target_names = _split_target_names(direct_match.group("targets"))
        if target_names:
            matched_ids, unmatched, ambiguous = _resolve_targets(target_names, participants)
            if ambiguous is not None:
                _set_unassigned(item)
                warnings.append(_ambiguous_warning(item, ambiguous))
                return warnings
            if matched_ids:
                _set_multiple(item, matched_ids, "inferred" if unmatched else "stated")
                if unmatched:
                    item["assignee_name"] = ", ".join(unmatched)
                    warnings.append(_outsider_warning(item, unmatched[0]))
                return warnings
            if unmatched:
                item["assignee"] = None
                item["assignees"] = []
                item["assign_everyone"] = False
                item["assignee_name"] = ", ".join(unmatched)
                item["certainty"]["assignee"] = "stated"
                warnings.append(_outsider_warning(item, unmatched[0]))
                return warnings

    # Rules D-F decide from three cues that must not contradict each other: a named
    # third-person subject, a first-person commitment, and someone else / nobody in particular.
    third = _third_person_subject(quote, participants, item)
    first_person = bool(
        quote and (_FIRST_PERSON_PL_RE.search(quote) or _FIRST_PERSON_EN_RE.search(quote))
    )
    other = bool(quote and (_IMPERSONAL_RE.search(quote) or _OTHER_SUBJECT_RE.search(quote)))

    if third is not None and third[0] == "ambiguous":
        _set_unassigned(item)
        warnings.append(_ambiguous_warning(item, third[1]))
        return warnings

    # Conflicting cues ("Ja zrobię model, a Patryk sprawdzi"), or an impersonal / "he said"
    # sentence ("On przygotuje raport", "Ktoś musi ..."): never guess.
    if (first_person and (third is not None or other)) or (other and third is None):
        _set_unassigned(item)
        message = (
            "Conflicting assignment cues"
            if first_person
            else "Assignee could not be determined automatically"
        )
        warnings.append(_hint_warning(item, f"{message} - confirm who owns: {item['text'][:80]}"))
        return warnings

    # Rule D: Third-person named assignment ("Patryk zleci CNC", "Marek przygotuje ...")
    if third is not None:
        kind, value = third
        if kind == "participant":
            _set_single(item, value, "stated")
            return warnings
        # Named person outside the project: keep the spoken name and drop any
        # participant the model may have guessed instead.
        item["assignee"] = None
        item["assignees"] = []
        item["assign_everyone"] = False
        item["assignee_name"] = value
        item["certainty"]["assignee"] = "stated"
        warnings.append(_outsider_warning(item, value))
        return warnings

    # Rule E: First-person singular commitment ("ja zrobię", "zrobię", "I will ...")
    if first_person:
        speaker_id, speaker_cert = resolve_speaker(
            speaker, track, participants, owner_id, speaker_kind=speaker_kind
        )
        if speaker_id is not None:
            _set_single(item, speaker_id, speaker_cert)
            return warnings
        # Speaker not recognized and not the recorder's voice: keep a numbered placeholder
        # (`Speaker_NN`) in `assignee_name` so the task is not lost and gets rewritten on naming.
        _set_unassigned(item)
        placeholder = speaker_placeholder(speaker)
        if placeholder is not None:
            item["assignee_name"] = placeholder
        warnings.append(
            _hint_warning(
                item,
                f"First-person task with unrecognized speaker - confirm who owns: "
                f"{item['text'][:80]}",
            )
        )
        return warnings

    # Fallback: normalize whatever the model returned (including inflected/diminutive names).
    return normalize_item_assignees(item, participants)


def _kept_certainty(item: dict[str, Any]) -> str:
    cert = item.get("certainty", {}).get("assignee")
    return cert if cert in ("stated", "inferred") else "inferred"


def _collect_raw_names(
    item: dict[str, Any], participants: Sequence[dict[str, str]] = ()
) -> tuple[list[str], bool, str | None]:
    """Collect candidate assignee names/ids from `assignee`, `assignees`, and `assignee_name`,
    splitting compound strings like 'Aleks i Paulina'.

    Returns `(cleaned_names, had_generic_only, collective_kind)` where `collective_kind` is
    `"everyone"`, `"drop"`, or `None` when any collective token was seen.
    """
    raw_entries: list[str] = []
    asked_id = item.get("assignee")
    if isinstance(asked_id, str) and asked_id.strip():
        raw_entries.append(asked_id.strip())
    if isinstance(item.get("assignees"), list):
        for entry in item["assignees"]:
            if isinstance(entry, str) and entry.strip():
                raw_entries.append(entry.strip())
    asked_name = item.get("assignee_name")
    if isinstance(asked_name, str) and asked_name.strip():
        raw_entries.append(asked_name.strip())

    names: list[str] = []
    seen: set[str] = set()
    saw_everyone = False
    saw_drop = False

    def note(kind: str | None) -> bool:
        nonlocal saw_everyone, saw_drop
        if kind == "everyone":
            saw_everyone = True
        elif kind == "drop":
            saw_drop = True
        return kind is not None

    for entry in raw_entries:
        # Check the whole entry first (e.g. "everyone else", "all of us", "cały zespół").
        if note(collective_kind_for(entry, participants)):
            continue
        raw_parts = re.split(
            r"\s+(?:i|oraz|and|&)\s+|\s*[,;/+]\s*", entry.strip(), flags=re.IGNORECASE
        )
        for raw_part in raw_parts:
            if note(collective_kind_for(raw_part, participants)):
                continue
            cleaned_part = raw_part.strip().lstrip("@")
            if _is_participant_token(cleaned_part, participants):
                # A concrete participant wins even when the name is a collective word.
                key = fold_polish(cleaned_part)
                if key not in seen:
                    seen.add(key)
                    names.append(cleaned_part)
                continue
            for part in split_compound_names(cleaned_part):
                if note(collective_kind_for(part, participants)):
                    continue
                key = fold_polish(part)
                if key not in seen:
                    seen.add(key)
                    names.append(part)
    collective_kind = "everyone" if saw_everyone else ("drop" if saw_drop else None)
    had_generic_only = bool(raw_entries) and not names and collective_kind is None
    return names, had_generic_only, collective_kind


def _collect_placeholders(item: dict[str, Any]) -> list[str]:
    """Collect all deduplicated numbered speaker placeholders from an item's assignee fields."""
    raw_fields: list[str] = []
    for raw in (
        item.get("assignee_name"),
        item.get("assignee"),
        *(item.get("assignees") or []),
    ):
        if isinstance(raw, str) and raw.strip():
            raw_fields.append(raw.strip())
    placeholders: list[str] = []
    seen: set[str] = set()
    for field in raw_fields:
        for token in re.split(r"(?:[,;&]+|\s+(?:and|oraz|i)\s+)", field, flags=re.IGNORECASE):
            p = speaker_placeholder(token)
            if p is not None and p.casefold() not in seen:
                seen.add(p.casefold())
                placeholders.append(p)
    return placeholders


def normalize_item_assignees(
    item: dict[str, Any], participants: Sequence[dict[str, str]]
) -> list[dict[str, Any]]:
    """Normalize `assignee`, `assignees`, `assign_everyone`, and `assignee_name` against participants.

    Compound names like 'Aleks i Paulina' are split into separate people; participant matches
    go into `assignee`/`assignees` and remaining named outsiders into `assignee_name`
    (comma-separated). Numbered speaker placeholders are preserved in `assignee_name` while
    non-numbered generic labels ('Speaker', 'unknown') are dropped.
    """
    warnings: list[dict[str, Any]] = []
    if item.get("assign_everyone"):
        cert = item.get("certainty", {}).get("assignee")
        _set_everyone(item, cert if cert in ("stated", "inferred") else "stated")
        return warnings

    names, had_generic_only, collective_kind = _collect_raw_names(item, participants)
    placeholders = _collect_placeholders(item)
    if not names and collective_kind is not None:
        if placeholders:
            _set_unassigned(item)
            item["assignee_name"] = ", ".join(placeholders)
            return warnings
        if collective_kind == "everyone":
            _set_everyone(item, _kept_certainty(item))
        else:
            _set_unassigned(item)
        return warnings
    if had_generic_only:
        if placeholders:
            _set_unassigned(item)
            item["assignee_name"] = ", ".join(placeholders)
            return warnings
        # Leave non-numbered generic speaker label in `assignee` only if caller (e.g.
        # reduce.validate_items) handles it; clear `assignees` and `assignee_name`.
        item["assignees"] = []
        item["assignee_name"] = None
        return warnings

    if len(names) > 1 or (len(names) >= 1 and placeholders):
        resolved, unmatched, ambiguous = _resolve_targets(names, participants)
        if ambiguous is not None:
            _set_unassigned(item)
            warnings.append(_ambiguous_warning(item, ambiguous))
            return warnings
        if unmatched:
            warnings.append(_outsider_warning(item, unmatched[0]))
        combined_unmatched = [*placeholders, *unmatched]
        if resolved:
            cert = (
                "unknown" if placeholders else ("inferred" if unmatched else _kept_certainty(item))
            )
            _set_multiple(item, resolved, cert)
            item["assignee_name"] = ", ".join(combined_unmatched) if combined_unmatched else None
        else:
            _set_unassigned(item)
            item["assignee_name"] = ", ".join(combined_unmatched) if combined_unmatched else None
        return warnings

    # Single assignee path (inflection/diminutive matching); a one-element list counts.
    asked = names[0] if names else None
    if asked is not None:
        m = match_participant(asked, participants)
        if m.ambiguous:
            _set_unassigned(item)
            warnings.append(_ambiguous_warning(item, asked))
            return warnings
        if m.participant_id is not None:
            _set_single(item, m.participant_id, _kept_certainty(item))
            return warnings
        # Spoken person name not in participants: preserve as `assignee_name` (and clear
        # invalid participant id) when it came from `assignee_name` or `assignees`, or when
        # it is a real spoken name (starts with uppercase or is a known given name).
        if (
            item.get("assignee") is None
            or item.get("assignee_name") is not None
            or given_name_identities(asked.split()[0])
            or asked[0].isupper()
        ):
            item["assignee"] = None
            item["assignees"] = []
            item["assignee_name"] = asked
            item["certainty"]["assignee"] = _kept_certainty(item)

    return warnings


# Prompt rule snippet imported by prompts.py to keep prompts.py edits minimal.
EXTRACT_ASSIGNMENT_PROMPT_RULES = (
    '- Task assignment rules: (1) First-person commitments ("I will...", "ja zrobię") '
    "go to the recognized speaker of that line (use the App owner only when the "
    'speaker is unnamed or is the recorder). (2) Joint meetings/syncs ("spotkam się z X", "meet with X") '
    'and shared tasks for multiple people ("Aleks i Paulina przygotują...") must be ONE task '
    "with all people in `assignees` — never emit two duplicate tasks for the same commitment. "
    '(3) Third-person and direct-address commitments ("X zleci / zrobi", "Aleks, you do X") '
    "assign X (match Polish inflections and diminutives to Participants; if not in Participants, "
    "put the spoken name in `assignee_name`, or comma-separated names if multiple outsiders). "
    '(4) Never assign tasks to group/collective words ("guys", "team", "everyone else", '
    '"chłopaki", "wszyscy", "zespół", etc.): if context makes the concrete participants clear, '
    "expand to their ids in `assignees`; when the whole group is meant, set `assign_everyone: true`; "
    "otherwise leave unassigned. "
    '(5) Never guess when the owner is unclear — leave unassigned with `certainty.assignee = "unknown"`.'
)
