"""Search by words and by meaning."""

from __future__ import annotations

import itertools
import re
import sqlite3
from collections.abc import Collection

import numpy as np

from . import contracts, db, rank
from .embed import TextEmbedder

TOP_K = 6
# How many results of each search are merged.
CANDIDATES = 50
WORDS_WEIGHT = 1.0
# The names alone are ranked once more. In the full query of a question in another language than
# the document, its common words outweigh the one name they share.
NAMES_WEIGHT = 1.0
MEANING_WEIGHT = 1.0
# Caps the time of a long question; an ordinary one has about 14 terms.
MAX_TERMS = 32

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


def _stem(word: str) -> str:
    """Drop the ending of a long word: trigrams match inside words, so inflected forms match."""
    if not word.isalpha() or len(word) < 5:
        return word
    return word[:-1] if len(word) == 5 else word[:-2]


def _terms(question: str) -> tuple[list[str], list[str]]:
    """The names (compounds and pairs of neighbouring words) and the useful words."""
    text = db.fold(db.storable(question))
    sequence = _WORD.findall(text)
    words = [part for word in sequence for part in (word, *word.split("_"))]
    words = [w for w in words if len(w) >= 3]
    useful = [w for w in words if w not in _STOPWORDS] or words
    pairs = [
        f"{a} {b}"
        for a, b in itertools.pairwise(sequence)
        if all(len(w) >= 3 and w not in _STOPWORDS for w in (a, b))
    ]
    compounds = [c for c in _COMPOUND.findall(text) if len(c) >= 3]
    return [*compounds, *pairs], [_stem(w) for w in useful]


def _any_of(terms: list[str]) -> str | None:
    terms = list(dict.fromkeys(t for t in terms if len(t) >= 3))[:MAX_TERMS]
    return " OR ".join(f'"{t}"' for t in terms) if terms else None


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
    `allowed_meetings`; this is checked again on every passage that leaves. Without an embedder,
    or while no vectors of its model commit exist, the search is by words only.
    """

    def __init__(
        self,
        conn: sqlite3.Connection,
        embedder: TextEmbedder | None = None,
        *,
        allowed_meetings: Collection[str] = (),
    ) -> None:
        self._conn = conn
        self._allowed = frozenset(allowed_meetings)
        with db.reading():
            self._blocked = self._find_blocked()
            self._boosts = dict(conn.execute("SELECT id, weight FROM chunks WHERE weight != 1.0"))
            same_model = embedder and db.meta(conn, "model_revision") == embedder.revision
            self._embedder = embedder if same_model else None
            self._ids, self._matrix = self._load_vectors() if self._embedder else (None, None)

    def _allows(self, kind: str, meeting_id: str | None) -> bool:
        return kind == "document" or meeting_id in self._allowed

    def _find_blocked(self) -> set[int]:
        """Passages that may not be found, so that they take no place among the candidates."""
        rows = self._conn.execute(
            "SELECT c.id, f.kind, f.meeting_id FROM files f JOIN chunks c ON c.file_id = f.id"
            " WHERE f.kind != 'document'"
        )
        return {chunk_id for chunk_id, *file in rows if not self._allows(*file)}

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
        scores = self._matrix @ self._embedder.embed([db.storable(question)])[0]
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
        words = self.by_words(question)
        names = self.by_names(question)
        meaning = self.by_meaning(question)
        boosts = dict(self._boosts)
        if meaning:
            # While vectors are still being computed, a passage without one must not lose to
            # every passage that has one: its words make up for the missing share.
            by_text = WORDS_WEIGHT + NAMES_WEIGHT
            share = (by_text + MEANING_WEIGHT) / by_text
            for chunk_id in {*words, *names}.difference(self._ids.tolist()):
                boosts[chunk_id] = boosts.get(chunk_id, 1.0) * share
        fused = rank.fuse(
            [(WORDS_WEIGHT, words), (NAMES_WEIGHT, names), (MEANING_WEIGHT, meaning)],
            boosts=boosts,
        )
        return self.passages([chunk_id for chunk_id, _ in fused], top_k)

    def passages(self, chunk_ids: list[int], limit: int = TOP_K) -> list[contracts.Passage]:
        """The first `limit` of these passages that exist and may be shown."""
        found: list[contracts.Passage] = []
        for chunk_id in chunk_ids:
            if len(found) >= limit:
                break
            row = self._conn.execute(
                "SELECT f.kind, f.meeting_id, f.path, c.location, f.date, c.text FROM chunks c"
                " JOIN files f ON f.id = c.file_id WHERE c.id = ?",
                (chunk_id,),
            ).fetchone()
            if not row:  # removed by a scan since the search
                continue
            kind, meeting_id, path, location, date, text = row
            if self._allows(kind, meeting_id):
                found.append(
                    {"kind": kind, "file": path, "location": location, "date": date, "text": text}
                )
        return found
