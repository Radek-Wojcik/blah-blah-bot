"""Search by words and by meaning."""

from __future__ import annotations

import itertools
import re
import sqlite3
from collections.abc import Collection, Sequence
from concurrent.futures import ThreadPoolExecutor

import numpy as np

from . import contracts, db, rank, walk
from .embed import TextEmbedder

TOP_K = 6
# How many results of each search are merged.
CANDIDATES = 50
WORDS_WEIGHT = 1.0
# The names alone are ranked once more. In the full query of a question in another language than
# the document, its common words outweigh the one name they share.
NAMES_WEIGHT = 1.0
MEANING_WEIGHT = 1.0
# The terms that few passages hold (a name, a part number) are ranked once more on their own.
RARE_WEIGHT = 2.0
RARE_PASSAGES = 8
# A question in another language than the passage shares almost no word with it, so the closest
# passage by meaning is ranked once more when its language differs.
OTHER_LANGUAGE_WEIGHT = 0.5
# How far apart the two words of a pair may be, in trigrams: enough for the cut endings.
NEAR_GAP = 5
# These two cap the time of a long question; an ordinary one has about 14 terms and fewer than
# 200 characters.
MAX_TERMS = 18
# The model reads this much of the start and of the end of a longer question: the time of its
# vector grows with the length, and a long question usually asks at one of its ends.
MEANING_CHARS = 200

# Words with inner punctuation (part numbers, file names, versions), then plain words.
_COMPOUND = re.compile(r"\w+(?:[-./]\w+)+")
_WORD = re.compile(r"\w+")

# Question words and other words that are in almost any passage, folded. They only add noise to
# the ranking and time to the query.
_STOPWORDS = frozenset(
    {
        "about", "after", "all", "and", "any", "are", "can", "did", "does", "for", "from", "had",
        "has", "have", "how", "its", "not", "one", "our", "out", "should", "than", "that", "the",
        "their", "them", "then", "there", "these", "they", "this", "was", "were", "what", "when",
        "where", "which", "who", "why", "will", "with", "would", "you", "your", "albo", "aby",
        "bez", "byc", "byl", "byla", "bylo", "czy", "dla", "gdy", "gdzie", "ich", "jak", "jaka",
        "jaki", "jakie", "jakiej", "jakim", "jest", "jesli", "juz", "kiedy", "kto", "ktora",
        "ktore", "ktory", "ktorej", "ktorym", "lub", "maja", "nad", "nie", "niz", "oraz", "pod",
        "przez", "przy", "sie", "sa", "tak", "tego", "tej", "ten", "tym", "tylko", "zostal",
        "zostala", "zostaly", "ile",
    }
)  # fmt: skip


# Frequent words of one language only, folded, to tell the two apart.
_ENGLISH = frozenset("the and of is are to in for what how which who does with on".split())  # noqa: SIM905
_POLISH = frozenset(
    "w z na nie sie jest czy jak jaki jaka jakie ktory ktora ktore gdzie kiedy ile co po dla "  # noqa: SIM905
    "przez przy oraz".split()
)
_POLISH_LETTERS = re.compile("[ąćęłńóśźż]")

# A question about the project as a whole, folded and without its end mark. Such a question
# shares few words with the file that answers it, so the README gets a place of its own.
_PROJECT = r"(?:(?:this|the|our) (?:project|repo|repository))"
_PROJEKT = r"(?:(?:ten|nasz) )?projekt"
_GENERAL = re.compile(
    rf"what(?:'s| is) (?:this|it|{_PROJECT})(?: all)?(?: about| for)?"
    rf"|what (?:does|will) {_PROJECT} do"
    rf"|what is the (?:goal|purpose|aim|point|idea) of {_PROJECT}"
    rf"|what(?:'s| is) {_PROJECT}'s (?:goal|purpose|aim)"
    r"|(?:(?:can|could) you )?(?:please )?(?:describe|summari[sz]e|explain|introduce|tell me about"
    rf"|give (?:me )?(?:an )?(?:overview|summary) of) {_PROJECT}"
    rf"|(?:o )?czym jest {_PROJEKT}"
    rf"|co to (?:jest )?(?:za )?{_PROJEKT}"
    rf"|co to za projekt"
    rf"|(?:do czego sluzy|po co jest|na czym polega) {_PROJEKT}"
    r"|o co chodzi w (?:(?:tym|naszym) )?projekcie"
    rf"|(?:opisz|strescic|stresc|przedstaw|wyjasnij) (?:mi )?{_PROJEKT}"
    r"|(?:jaki jest )?cel (?:(?:tego|naszego) )?projektu"
)
# Passages of README-like files added for such a question.
OVERVIEW_PLACES = 2


def _language(text: str) -> str | None:
    """`pl` or `en`, or `None` when the text does not tell."""
    words = _WORD.findall(db.fold(text))
    english = sum(w in _ENGLISH for w in words)
    polish = sum(w in _POLISH for w in words) + 2 * len(_POLISH_LETTERS.findall(text.lower()))
    if polish == english:
        return None
    return "pl" if polish > english else "en"


def _stem(word: str) -> str:
    """Drop the ending of a long word: trigrams match inside words, so inflected forms match."""
    if not word.isalpha() or len(word) < 5:
        return word
    return word[:-1] if len(word) == 5 else word[:-2]


def _bare(word: str) -> str:
    """Drop only a case ending: other forms of a name match, without matching other names."""
    for ending in ("owi", "em", "a", "e", "i", "o", "u", "y"):
        if word.endswith(ending) and word.isalpha() and len(word) - len(ending) >= 4:
            return word[: -len(ending)]
    return word


def _terms(question: str) -> tuple[list[str], list[str]]:
    """The names (compounds and pairs of neighbouring words) and the useful words.

    Both are ready FTS5 expressions.
    """
    text = db.fold(db.storable(question))
    sequence = _WORD.findall(text)
    words = [part for word in sequence for part in (word, *word.split("_"))]
    words = [w for w in words if len(w) >= 3]
    useful = [w for w in words if w not in _STOPWORDS] or words
    pairs = [
        f'NEAR("{_bare(a)}" "{_bare(b)}", {NEAR_GAP})'
        for a, b in itertools.pairwise(sequence)
        if all(len(w) >= 3 and w not in _STOPWORDS for w in (a, b))
    ]
    compounds = [c for c in _COMPOUND.findall(text) if len(c) >= 3]
    quoted = [f'"{c}"' for c in compounds]
    return [*quoted, *pairs], [f'"{_stem(w)}"' for w in useful if len(_stem(w)) >= 3]


def _proper_terms(question: str) -> list[str]:
    """Terms of what looks like a name in the question: capitalized words and words with digits.

    A question typed without any capital letter gives all its terms, since nothing tells them apart.
    """
    if question == question.lower():
        names, words = _terms(question)
        return [*words, *names]
    terms: list[str] = []
    run: list[str] = []
    for i, word in enumerate(_WORD.findall(db.storable(question))):
        folded = db.fold(word)
        named = any(c.isdigit() for c in word) or (word[0].isupper() and i > 0)
        # The first word is capitalized anyway: it counts only as the start of a longer name.
        if i == 0 and word[0].isupper():
            run = [folded] if folded not in _STOPWORDS else []
            continue
        if not named or folded in _STOPWORDS or len(folded) < 3:
            run = []
            continue
        if run:
            terms.append(f'NEAR("{_bare(run[-1])}" "{_bare(folded)}", {NEAR_GAP})')
            if len(run) == 1 and i == 1:
                terms.append(f'"{_bare(run[0])}"')
        run.append(folded)
        terms.append(f'"{_bare(folded)}"')
    compounds = _COMPOUND.findall(db.fold(db.storable(question)))
    return [*terms, *(f'"{c}"' for c in compounds if len(c) >= 3)]


def _distinct(terms: list[str]) -> list[str]:
    return list(dict.fromkeys(terms))[:MAX_TERMS]


def _any_of(terms: list[str]) -> str | None:
    return " OR ".join(_distinct(terms)) or None


def fts_query(question: str) -> str | None:
    """A safe FTS5 OR query of a question, or `None` when nothing can be searched.

    Only letters, digits and joining punctuation reach the query, always inside quotes, so no
    character of the question is read as FTS syntax. Trigrams need three characters.
    """
    names, words = _terms(question)
    # Words first: in a very long question the cap then drops pairs, which `names_query` has.
    return _any_of([*words, *names])


def names_query(question: str) -> str | None:
    """Like `fts_query`, of the compound names and word pairs only."""
    return _any_of(_terms(question)[0])


class Searcher:
    """Searches one index; the vectors are read once, so make a new one after writing.

    Passages of meetings and tasks are returned only when their meeting is in
    `allowed_meetings`; this is checked again on every passage that leaves. With `sources`,
    a document of a removed source or of an excluded file is left out at once, before a scan
    takes it out of the index. Without an embedder,
    or while no vectors of its model commit exist, the search is by words only.
    """

    def __init__(
        self,
        conn: sqlite3.Connection,
        embedder: TextEmbedder | None = None,
        *,
        allowed_meetings: Collection[str] = (),
        sources: Sequence[contracts.Source] | None = None,
    ) -> None:
        self._conn = conn
        self._allowed = frozenset(allowed_meetings)
        self._excluded = (
            None if sources is None else {s["id"]: walk._excluded_names(s) for s in sources}
        )
        with db.reading():
            self._blocked = self._find_blocked()
            self._boosts = dict(conn.execute("SELECT id, weight FROM chunks WHERE weight != 1.0"))
            same_model = embedder and db.meta(conn, "model_revision") == embedder.revision
            self._embedder = embedder if same_model else None
            self._ids, self._matrix = self._load_vectors() if self._embedder else (None, None)

    def _allows(self, kind: str, meeting_id: str | None, source_id: str, path: str) -> bool:
        if kind != "document":
            return meeting_id in self._allowed
        if self._excluded is None:
            return True
        names = self._excluded.get(source_id)
        return names is not None and not walk.is_excluded(path, names)

    def _find_blocked(self) -> set[int]:
        """Passages that may not be found, so that they take no place among the candidates."""
        files = self._conn.execute(
            "SELECT id, kind, meeting_id, source_id, path FROM files"
        ).fetchall()
        blocked: set[int] = set()
        for file_id, *file in files:
            if not self._allows(*file):
                rows = self._conn.execute("SELECT id FROM chunks WHERE file_id = ?", (file_id,))
                blocked.update(chunk_id for (chunk_id,) in rows)
        return blocked

    def _load_vectors(self) -> tuple[np.ndarray | None, np.ndarray | None]:
        total = self._conn.execute("SELECT count(*) FROM vectors").fetchone()[0]
        ids = np.empty(total, dtype=np.int64)
        matrix = None
        count = 0
        for chunk_id, blob in self._conn.execute("SELECT chunk_id, v FROM vectors"):
            if count == total:  # a scan running at the same time added more
                break
            if chunk_id in self._blocked:
                continue
            row = np.frombuffer(blob, dtype=np.int8)
            if matrix is None:
                matrix = np.empty((total, len(row)), dtype=np.float32)
            ids[count] = chunk_id
            matrix[count] = row
            count += 1
        if matrix is None:
            return None, None
        matrix = matrix[:count]
        matrix /= 127.0
        return ids[:count], matrix

    def by_words(self, question: str, limit: int = CANDIDATES) -> list[int]:
        return self._match(fts_query(question), limit)

    def by_names(self, question: str, limit: int = CANDIDATES) -> list[int]:
        return self._match(names_query(question), limit)

    def by_rare(self, question: str, limit: int = CANDIDATES) -> list[int]:
        rare = [t for t in _distinct(_proper_terms(question)) if self._is_rare(t)]
        return self._match(_any_of(rare), limit)

    def _is_rare(self, term: str) -> bool:
        count = self._conn.execute(
            "SELECT count(*) FROM (SELECT 1 FROM passages_fts WHERE passages_fts MATCH ? LIMIT ?)",
            (term, RARE_PASSAGES + 1),
        ).fetchone()[0]
        return 0 < count <= RARE_PASSAGES

    def _match(self, query: str | None, limit: int) -> list[int]:
        if query is None:
            return []
        rows = self._conn.execute(
            "SELECT rowid FROM passages_fts WHERE passages_fts MATCH ?"
            " ORDER BY bm25(passages_fts), rowid",
            (query,),
        )
        found: list[int] = []
        for (chunk_id,) in rows:
            if chunk_id not in self._blocked:
                found.append(chunk_id)
                if len(found) == limit:
                    break
        rows.close()
        return found

    def by_meaning(self, question: str, limit: int = CANDIDATES) -> list[int]:
        if self._embedder is None or self._matrix is None or not question.strip():
            return []
        text = db.storable(question)
        if len(text) > 2 * MEANING_CHARS:
            text = f"{text[:MEANING_CHARS]} {text[-MEANING_CHARS:]}"
        scores = self._matrix @ self._embedder.embed([text])[0]
        limit = min(limit, len(scores))
        best = np.argpartition(-scores, limit - 1)[:limit]
        best = best[np.lexsort((self._ids[best], -scores[best]))]
        return [int(i) for i in self._ids[best]]

    def search(self, question: str, top_k: int = TOP_K) -> list[contracts.Passage]:
        with db.reading():
            return self._search(question, top_k)

    def _search(self, question: str, top_k: int) -> list[contracts.Passage]:
        # A scan may have added meetings since this searcher was made.
        self._blocked = self._find_blocked()
        # The vector of the question is computed meanwhile: it does not use the database, and
        # both the model and SQLite run outside the interpreter lock.
        with ThreadPoolExecutor(max_workers=1) as pool:
            by_meaning = pool.submit(self.by_meaning, question)
            words = self.by_words(question)
            names = self.by_names(question)
            rare = self.by_rare(question)
            meaning = by_meaning.result()
        boosts = dict(self._boosts)
        if meaning:
            # While vectors are still being computed, a passage without one must not lose to
            # every passage that has one: its words make up for the missing share.
            by_text = WORDS_WEIGHT + NAMES_WEIGHT
            share = (by_text + MEANING_WEIGHT) / by_text
            for chunk_id in {*words, *names, *rare}.difference(self._ids.tolist()):
                boosts[chunk_id] = boosts.get(chunk_id, 1.0) * share
        fused = rank.fuse(
            [
                (WORDS_WEIGHT, words),
                (NAMES_WEIGHT, names),
                (RARE_WEIGHT, rare),
                (MEANING_WEIGHT, meaning),
                (OTHER_LANGUAGE_WEIGHT, self._other_language(question, meaning[:1])),
            ],
            boosts=boosts,
        )
        ranked = [chunk_id for chunk_id, _ in fused]
        overview = self._overview(question)
        return self.passages(list(dict.fromkeys([*overview, *ranked])), top_k)

    def _overview(self, question: str) -> list[int]:
        """The first passages of README-like files, for a question about the whole project."""
        asked = " ".join(db.fold(db.storable(question)).replace("\u2019", "'").split())
        if not _GENERAL.fullmatch(asked.rstrip(" ?.!")):
            return []
        rows = self._conn.execute(
            "SELECT id, path, source_id FROM files WHERE kind = 'document'"
        ).fetchall()
        found = sorted(
            (path.count("/"), path.casefold(), file_id)
            for file_id, path, source_id in rows
            if walk.is_overview(path)
            and path.count("/") <= walk.OVERVIEW_DEPTH
            and self._allows("document", None, source_id, path)
        )
        files = [
            [
                chunk_id
                for (chunk_id,) in self._conn.execute(
                    "SELECT id FROM chunks WHERE file_id = ? ORDER BY seq LIMIT ?",
                    (file_id, OVERVIEW_PLACES),
                )
            ]
            for *_, file_id in found[:OVERVIEW_PLACES]
        ]
        # The start of each file before the second passage of any.
        turns = itertools.zip_longest(*files)
        return [c for turn in turns for c in turn if c is not None][:OVERVIEW_PLACES]

    def _other_language(self, question: str, chunk_ids: list[int]) -> list[int]:
        """Those of these passages that are in another language than the question."""
        asked = _language(question)
        if asked is None:
            return []
        other: list[int] = []
        for chunk_id in chunk_ids:
            row = self._conn.execute("SELECT text FROM chunks WHERE id = ?", (chunk_id,)).fetchone()
            if row and _language(row[0]) not in (asked, None):
                other.append(chunk_id)
        return other

    def passages(self, chunk_ids: list[int], limit: int = TOP_K) -> list[contracts.Passage]:
        """The first `limit` of these passages that exist and may be shown."""
        found: list[contracts.Passage] = []
        for chunk_id in chunk_ids:
            if len(found) >= limit:
                break
            row = self._conn.execute(
                "SELECT f.kind, f.meeting_id, f.source_id, f.path, c.location, f.date, c.text"
                " FROM chunks c"
                " JOIN files f ON f.id = c.file_id WHERE c.id = ?",
                (chunk_id,),
            ).fetchone()
            if not row:  # removed by a scan since the search
                continue
            kind, meeting_id, source_id, path, location, date, text = row
            if self._allows(kind, meeting_id, source_id, path):
                found.append(
                    {"kind": kind, "file": path, "location": location, "date": date, "text": text}
                )
        return found
