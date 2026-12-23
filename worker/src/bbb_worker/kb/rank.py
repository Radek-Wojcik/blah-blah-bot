"""Merging and ordering the search results."""

from __future__ import annotations

from collections.abc import Mapping, Sequence

# Far below the usual 60: with it, a passage found by one search only almost never reached the
# first six, and the exact names that only the words find were lost.
RRF_K = 3


def fuse(
    rankings: Sequence[tuple[float, Sequence[int]]],
    *,
    boosts: Mapping[int, float] | None = None,
    k: int = RRF_K,
) -> list[tuple[int, float]]:
    """Reciprocal rank fusion of `(weight, ids in order)` lists, best first.

    An id scores `weight / (k + rank)` in each list that holds it; `boosts` multiplies the sum.
    Ties go to the better single rank, then to the smaller id.
    """
    scores: dict[int, float] = {}
    best: dict[int, int] = {}
    for weight, ids in rankings:
        for rank, item in enumerate(ids, start=1):
            scores[item] = scores.get(item, 0.0) + weight / (k + rank)
            best[item] = min(rank, best.get(item, rank))
    if boosts:
        for item in scores:
            scores[item] *= boosts.get(item, 1.0)
    return sorted(scores.items(), key=lambda kv: (-kv[1], best[kv[0]], kv[0]))
