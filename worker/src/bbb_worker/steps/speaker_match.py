"""Reconcile diarized speaker identities across continued recordings of one meeting.

Pure numpy math on speaker embeddings, so it runs without loading any ML models.
"""

from __future__ import annotations

import json
from collections.abc import Sequence
from pathlib import Path
from typing import Any

import numpy as np

from ..manifest import Manifest
from . import read_json, write_json

# Default cosine similarity threshold for matching a voice from a continued recording part
# against canonical speaker centroids from earlier parts of the same meeting.
CONTINUATION_MATCH_THRESHOLD = 0.70

# The best candidate must beat the runner-up by at least this much, otherwise the voice is
# ambiguous and stays a separate speaker. Same value as the speaker-id margin in crates/speakers.
CONTINUATION_MATCH_MARGIN = 0.10

CENTROIDS_FILENAME = "speaker_centroids.json"


def part_index(offset_ms: float, continuations: Sequence[float]) -> int:
    """Return the recording part index (0 for initial recording, 1+ for continuations)."""
    if not continuations:
        return 0
    ordered = sorted(float(c) for c in continuations)
    idx = 0
    for c in ordered:
        if offset_ms + 1.0 >= c:
            idx += 1
    return idx


def _valid_vector(values: Any) -> np.ndarray | None:
    if not isinstance(values, (list, tuple)) or not values:
        return None
    if any(v is None for v in values):
        return None
    try:
        arr = np.asarray(values, dtype=np.float64)
    except (TypeError, ValueError):
        return None
    if arr.ndim != 1 or arr.size == 0 or not np.isfinite(arr).all():
        return None
    norm = float(np.linalg.norm(arr))
    if norm == 0.0:
        return None
    return arr / norm


def cosine_similarity(a: np.ndarray, b: np.ndarray) -> float:
    """Cosine similarity of two non-zero 1D vectors; 0.0 when dimensions differ."""
    if a.shape != b.shape or a.size == 0:
        return 0.0
    na = float(np.linalg.norm(a))
    nb = float(np.linalg.norm(b))
    if na == 0.0 or nb == 0.0:
        return 0.0
    return float(np.dot(a, b) / (na * nb))


def _weighted_centroid(samples: list[tuple[np.ndarray, int]]) -> np.ndarray:
    """Speech-time weighted unit centroid (weight capped at 60 s, matching crates/speakers)."""
    acc = np.zeros_like(samples[0][0], dtype=np.float64)
    for unit_vec, speech_ms in samples:
        weight = min(max(speech_ms, 1), 60_000) / 1000.0
        acc += unit_vec * weight
    norm = float(np.linalg.norm(acc))
    if norm == 0.0:
        return samples[0][0]
    return acc / norm


def _speech_by_speaker(doc: dict[str, Any]) -> dict[str, int]:
    totals: dict[str, int] = {}
    for turn in doc.get("turns", ()):
        who = turn.get("speaker")
        if not who:
            continue
        dur = max(0, round(float(turn.get("end_ms", 0)) - float(turn.get("start_ms", 0))))
        totals[who] = totals.get(who, 0) + dur
    return totals


def load_centroids(diarize_dir: Path) -> dict[str, Any] | None:
    """Load persisted per-meeting speaker centroids if present and valid."""
    path = diarize_dir / CENTROIDS_FILENAME
    if not path.is_file():
        return None
    try:
        doc = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return doc if isinstance(doc, dict) else None


def reconcile_meeting_speakers(
    manifest: Manifest,
    diarize_docs: dict[str, dict[str, Any]],
    threshold: float = CONTINUATION_MATCH_THRESHOLD,
    prior_centroids: dict[str, dict[str, Any]] | None = None,
    margin: float = CONTINUATION_MATCH_MARGIN,
) -> tuple[dict[str, str], dict[str, dict[str, Any]]]:
    """Match continuation track speakers against earlier parts' centroids.

    Returns `(aliases, centroids)`:
    - `aliases`: maps `"{track}:{label}"` -> canonical `"{earlier_track}:{label}"` for matched
      voices in continuation parts (`part_index >= 1`).
    - `centroids`: maps every canonical voice id (that has a finite embedding) to
      `{"embedding": [...], "speech_ms": int}`.
    """
    diarized_tracks = [
        (part_index(t.offset_ms, manifest.continuations), idx, t)
        for idx, t in enumerate(manifest.tracks)
        if not t.is_microphone and t.name in diarize_docs
    ]
    diarized_tracks.sort(key=lambda item: (item[0], item[1]))

    # Canonical entries: list of dicts {voice_id, first_part, samples, centroid, speech_ms}.
    canonical: list[dict[str, Any]] = []
    aliases: dict[str, str] = {}

    prior = prior_centroids or {}

    def extract_voices(
        track_name: str, doc: dict[str, Any]
    ) -> list[tuple[str, np.ndarray | None, int]]:
        speakers = doc.get("speakers", ())
        embeddings = doc.get("embeddings", ())
        speech = _speech_by_speaker(doc)
        voices: list[tuple[str, np.ndarray | None, int]] = []
        for i, label in enumerate(speakers):
            voice_id = f"{track_name}:{label}"
            raw_emb = embeddings[i] if i < len(embeddings) else None
            vec = _valid_vector(raw_emb)
            prior_entry = prior.get(voice_id)
            if vec is None and isinstance(prior_entry, dict):
                vec = _valid_vector(prior_entry.get("embedding"))
            voices.append((voice_id, vec, speech.get(label, 0)))
        return voices

    for p_idx, _order, track in diarized_tracks:
        voices = extract_voices(track.name, diarize_docs[track.name])
        if p_idx == 0 or not manifest.continuations:
            for voice_id, vec, speech_ms in voices:
                if vec is None:
                    continue
                canonical.append(
                    {
                        "voice_id": voice_id,
                        "first_part": p_idx,
                        "samples": [(vec, speech_ms)],
                        "centroid": vec,
                        "speech_ms": speech_ms,
                    }
                )
            continue

        # Best candidate per incoming voice among canonical voices from strictly earlier
        # parts. A best score within `margin` of the runner-up is ambiguous: no merge.
        pairs: list[tuple[float, int, int]] = []
        for in_idx, (_vid, vec, _ms) in enumerate(voices):
            if vec is None:
                continue
            scored = sorted(
                (
                    (cosine_similarity(vec, entry["centroid"]), c_idx)
                    for c_idx, entry in enumerate(canonical)
                    if entry["first_part"] < p_idx
                ),
                key=lambda item: (-item[0], item[1]),
            )
            if not scored or scored[0][0] < threshold:
                continue
            if len(scored) > 1 and scored[0][0] - scored[1][0] < margin:
                continue
            pairs.append((scored[0][0], in_idx, scored[0][1]))
        pairs.sort(key=lambda item: (-item[0], item[1], item[2]))

        matched_in: set[int] = set()
        matched_canon: set[int] = set()
        updates: list[tuple[int, np.ndarray, int]] = []

        for _score, in_idx, c_idx in pairs:
            if in_idx in matched_in or c_idx in matched_canon:
                continue
            matched_in.add(in_idx)
            matched_canon.add(c_idx)
            voice_id, vec, speech_ms = voices[in_idx]
            assert vec is not None
            aliases[voice_id] = canonical[c_idx]["voice_id"]
            updates.append((c_idx, vec, speech_ms))

        for c_idx, vec, speech_ms in updates:
            entry = canonical[c_idx]
            entry["samples"].append((vec, speech_ms))
            entry["speech_ms"] += speech_ms
            entry["centroid"] = _weighted_centroid(entry["samples"])

        for in_idx, (voice_id, vec, speech_ms) in enumerate(voices):
            if in_idx in matched_in or vec is None:
                continue
            canonical.append(
                {
                    "voice_id": voice_id,
                    "first_part": p_idx,
                    "samples": [(vec, speech_ms)],
                    "centroid": vec,
                    "speech_ms": speech_ms,
                }
            )

    centroids_out: dict[str, dict[str, Any]] = {
        entry["voice_id"]: {
            "embedding": [float(x) for x in entry["centroid"].astype(np.float32).tolist()],
            "speech_ms": int(entry["speech_ms"]),
        }
        for entry in canonical
    }
    return aliases, centroids_out


def reconcile_and_save(
    manifest: Manifest,
    diarize_docs: dict[str, dict[str, Any]] | None = None,
    threshold: float = CONTINUATION_MATCH_THRESHOLD,
    diarization_regenerated: bool = False,
) -> dict[str, str]:
    """Reconcile speakers across continuation parts and persist `speaker_centroids.json`.

    The file is always rewritten (or removed when there is no diarization) so a stale file
    with old aliases cannot survive a re-run. Centroids of the previous file are used as a
    fallback for a voice without an embedding only when diarization was not regenerated in
    this run: new `SPEAKER_xx` labels may belong to different people.
    """
    diarize_dir = manifest.work_dir / "diarize"
    if diarize_docs is None:
        diarize_docs = {}
        for track in manifest.tracks:
            if track.is_microphone:
                continue
            path = diarize_dir / f"{track.name}.json"
            if path.is_file():
                diarize_docs[track.name] = read_json(path)
    if not diarize_docs:
        (diarize_dir / CENTROIDS_FILENAME).unlink(missing_ok=True)
        return {}

    prior_doc = None if diarization_regenerated else load_centroids(diarize_dir)
    prior_centroids = prior_doc.get("centroids") if isinstance(prior_doc, dict) else None
    aliases, centroids = reconcile_meeting_speakers(
        manifest,
        diarize_docs,
        threshold=threshold,
        prior_centroids=prior_centroids if isinstance(prior_centroids, dict) else None,
    )
    write_json(
        diarize_dir / CENTROIDS_FILENAME,
        {
            "version": 1,
            "threshold": threshold,
            "margin": CONTINUATION_MATCH_MARGIN,
            "aliases": aliases,
            "centroids": centroids,
        },
    )
    return aliases
