"""Tests for preserving speaker identities across continued recordings (B-7)."""

from __future__ import annotations

import json
from pathlib import Path

from bbb_worker import manifest as manifest_mod
from bbb_worker import schema
from bbb_worker.steps import merge as merge_step
from bbb_worker.steps import speaker_match


def _write_json(path: Path, doc: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(doc), encoding="utf-8")


def _word(text: str, start_ms: int, end_ms: int) -> dict:
    return {"start_ms": start_ms, "end_ms": end_ms, "text": text}


def _make_manifest(
    meeting_dir: Path,
    tracks: list[dict],
    continuations: list[float],
) -> manifest_mod.Manifest:
    doc = {
        "version": 1,
        "meeting_id": "m-cont",
        "tracks": tracks,
        "screenshots": [],
        "options": {"language": "en"},
    }
    if continuations:
        doc["continuations"] = continuations
    path = meeting_dir / "work" / "manifest.json"
    _write_json(path, doc)
    return manifest_mod.load(path, meeting_dir)


def test_continuation_merge_reuses_speaker_ids_and_labels_for_matching_voices(tmp_path):
    """Same voices in part 2 (even with swapped diarization labels) reuse part 1 speakers;
    a new voice gets Speaker 3; centroids are persisted."""
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"

    # Synthetic orthogonal-ish unit embeddings for 3 distinct people.
    alice_1 = [1.0, 0.0, 0.0, 0.0]
    bob_1 = [0.0, 1.0, 0.0, 0.0]
    # Part 2: Bob is SPEAKER_00, Alice is SPEAKER_01 (swapped!), Charlie is SPEAKER_02 (new).
    bob_2 = [0.05, 0.99, 0.0, 0.0]
    alice_2 = [0.98, 0.05, 0.0, 0.0]
    charlie_2 = [0.0, 0.0, 1.0, 0.0]

    _write_json(
        work / "asr" / "pid-10.json",
        {
            "language": "en",
            "segments": [
                {"words": [_word(" Hello", 500, 1000), _word(" world", 1100, 1600)]},
                {"words": [_word(" Hi", 3000, 3500)]},
            ],
        },
    )
    _write_json(
        work / "diarize" / "pid-10.json",
        {
            "track": "pid-10",
            "speakers": ["SPEAKER_00", "SPEAKER_01"],
            "turns": [
                {"start_ms": 0, "end_ms": 2000, "speaker": "SPEAKER_00"},
                {"start_ms": 2500, "end_ms": 4000, "speaker": "SPEAKER_01"},
            ],
            "embeddings": [alice_1, bob_1],
        },
    )

    _write_json(
        work / "asr" / "pid-10-2.json",
        {
            "language": "en",
            "segments": [
                {"words": [_word(" Back", 10_500, 11_000)]},
                {"words": [_word(" Indeed", 13_000, 13_500)]},
                {"words": [_word(" Joining", 16_000, 16_500)]},
            ],
        },
    )
    _write_json(
        work / "diarize" / "pid-10-2.json",
        {
            "track": "pid-10-2",
            "speakers": ["SPEAKER_00", "SPEAKER_01", "SPEAKER_02"],
            "turns": [
                {"start_ms": 10_000, "end_ms": 12_000, "speaker": "SPEAKER_00"},
                {"start_ms": 12_500, "end_ms": 14_500, "speaker": "SPEAKER_01"},
                {"start_ms": 15_500, "end_ms": 17_500, "speaker": "SPEAKER_02"},
            ],
            "embeddings": [bob_2, alice_2, charlie_2],
        },
    )

    manifest = _make_manifest(
        meeting_dir,
        tracks=[
            {"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []},
            {
                "name": "pid-10-2",
                "source": "process-loopback",
                "offset_ms": 10_000,
                "segments": [],
            },
        ],
        continuations=[10_000.0],
    )

    merge_step.run(manifest)

    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    schema.validate("transcript", doc)

    # Exactly 3 speakers (Alice, Bob, Charlie) instead of 5.
    assert [(s["id"], s["label"]) for s in doc["speakers"]] == [
        ("pid-10:SPEAKER_00", "Speaker 1"),
        ("pid-10:SPEAKER_01", "Speaker 2"),
        ("pid-10-2:SPEAKER_02", "Speaker 3"),
    ]
    # Segment speaker ids reuse part 1 canonical ids even though labels swapped in part 2.
    assert [s["speaker"] for s in doc["segments"]] == [
        "pid-10:SPEAKER_00",
        "pid-10:SPEAKER_01",
        "pid-10:SPEAKER_01",
        "pid-10:SPEAKER_00",
        "pid-10-2:SPEAKER_02",
    ]

    # Per-meeting centroids and aliases are persisted in work/diarize/speaker_centroids.json.
    centroids_path = work / "diarize" / "speaker_centroids.json"
    assert centroids_path.is_file()
    saved = json.loads(centroids_path.read_text(encoding="utf-8"))
    assert saved["aliases"] == {
        "pid-10-2:SPEAKER_00": "pid-10:SPEAKER_01",
        "pid-10-2:SPEAKER_01": "pid-10:SPEAKER_00",
    }
    assert set(saved["centroids"].keys()) == {
        "pid-10:SPEAKER_00",
        "pid-10:SPEAKER_01",
        "pid-10-2:SPEAKER_02",
    }


def test_continuation_merge_three_parts_matches_against_updated_centroids(tmp_path):
    """A speaker introduced in part 2 is also reused in part 3."""
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"

    alice = [1.0, 0.0, 0.0]
    charlie = [0.0, 1.0, 0.0]

    for name, offset, speakers, turns, embs, words in [
        (
            "pid-10",
            0,
            ["SPEAKER_00"],
            [{"start_ms": 0, "end_ms": 2000, "speaker": "SPEAKER_00"}],
            [alice],
            [_word(" One", 500, 1000)],
        ),
        (
            "pid-10-2",
            10_000,
            ["SPEAKER_00"],
            [{"start_ms": 10_000, "end_ms": 12_000, "speaker": "SPEAKER_00"}],
            [charlie],
            [_word(" Two", 10_500, 11_000)],
        ),
        (
            "pid-10-3",
            20_000,
            ["SPEAKER_00", "SPEAKER_01"],
            [
                {"start_ms": 20_000, "end_ms": 22_000, "speaker": "SPEAKER_00"},
                {"start_ms": 22_500, "end_ms": 24_500, "speaker": "SPEAKER_01"},
            ],
            [charlie, alice],
            [_word(" Three", 20_500, 21_000), _word(" Four", 23_000, 23_500)],
        ),
    ]:
        _write_json(
            work / "asr" / f"{name}.json", {"language": "en", "segments": [{"words": words}]}
        )
        _write_json(
            work / "diarize" / f"{name}.json",
            {"track": name, "speakers": speakers, "turns": turns, "embeddings": embs},
        )

    manifest = _make_manifest(
        meeting_dir,
        tracks=[
            {"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []},
            {"name": "pid-10-2", "source": "process-loopback", "offset_ms": 10_000, "segments": []},
            {"name": "pid-10-3", "source": "process-loopback", "offset_ms": 20_000, "segments": []},
        ],
        continuations=[10_000.0, 20_000.0],
    )

    merge_step.run(manifest)

    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    schema.validate("transcript", doc)
    assert [(s["id"], s["label"]) for s in doc["speakers"]] == [
        ("pid-10:SPEAKER_00", "Speaker 1"),
        ("pid-10-2:SPEAKER_00", "Speaker 2"),
    ]
    assert [s["speaker"] for s in doc["segments"]] == [
        "pid-10:SPEAKER_00",
        "pid-10-2:SPEAKER_00",
        "pid-10-2:SPEAKER_00",
        "pid-10:SPEAKER_00",
    ]


def test_continuation_merge_prevents_two_speakers_in_same_track_collapsing_to_one(tmp_path):
    """One-to-one matching per track: two speakers in part 2 cannot both map to the same part 1 voice."""
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"

    # Both incoming embeddings are above 0.70 against alice_1, but SPEAKER_00 is closer.
    alice_1 = [1.0, 0.0, 0.0]
    closer = [0.99, 0.14, 0.0]  # cosine ~0.99
    farther = [0.80, 0.60, 0.0]  # cosine 0.80

    _write_json(
        work / "asr" / "pid-10.json",
        {"language": "en", "segments": [{"words": [_word(" A", 500, 900)]}]},
    )
    _write_json(
        work / "diarize" / "pid-10.json",
        {
            "track": "pid-10",
            "speakers": ["SPEAKER_00"],
            "turns": [{"start_ms": 0, "end_ms": 1500, "speaker": "SPEAKER_00"}],
            "embeddings": [alice_1],
        },
    )
    _write_json(
        work / "asr" / "pid-10-2.json",
        {
            "language": "en",
            "segments": [
                {"words": [_word(" B", 10_500, 10_900)]},
                {"words": [_word(" C", 12_500, 12_900)]},
            ],
        },
    )
    _write_json(
        work / "diarize" / "pid-10-2.json",
        {
            "track": "pid-10-2",
            "speakers": ["SPEAKER_00", "SPEAKER_01"],
            "turns": [
                {"start_ms": 10_000, "end_ms": 11_500, "speaker": "SPEAKER_00"},
                {"start_ms": 12_000, "end_ms": 13_500, "speaker": "SPEAKER_01"},
            ],
            "embeddings": [closer, farther],
        },
    )

    manifest = _make_manifest(
        meeting_dir,
        tracks=[
            {"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []},
            {"name": "pid-10-2", "source": "process-loopback", "offset_ms": 10_000, "segments": []},
        ],
        continuations=[10_000.0],
    )

    merge_step.run(manifest)
    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    assert [s["speaker"] for s in doc["segments"]] == [
        "pid-10:SPEAKER_00",
        "pid-10:SPEAKER_00",
        "pid-10-2:SPEAKER_01",
    ]
    assert [(s["id"], s["label"]) for s in doc["speakers"]] == [
        ("pid-10:SPEAKER_00", "Speaker 1"),
        ("pid-10-2:SPEAKER_01", "Speaker 2"),
    ]


def test_single_part_meeting_persists_centroids_with_no_aliases(tmp_path):
    """Non-continued meetings persist centroids for future continuations without aliasing."""
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"

    _write_json(
        work / "asr" / "pid-10.json",
        {"language": "en", "segments": [{"words": [_word(" Hi", 500, 900)]}]},
    )
    _write_json(
        work / "diarize" / "pid-10.json",
        {
            "track": "pid-10",
            "speakers": ["SPEAKER_00"],
            "turns": [{"start_ms": 0, "end_ms": 1500, "speaker": "SPEAKER_00"}],
            "embeddings": [[1.0, 0.0, 0.0]],
        },
    )
    manifest = _make_manifest(
        meeting_dir,
        tracks=[{"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []}],
        continuations=[],
    )
    merge_step.run(manifest)
    saved = json.loads((work / "diarize" / "speaker_centroids.json").read_text(encoding="utf-8"))
    assert saved["aliases"] == {}
    assert "pid-10:SPEAKER_00" in saved["centroids"]


def test_continuation_uses_prior_persisted_centroids_and_handles_missing_embeddings(tmp_path):
    """If part 1 diarize JSON lacks an embedding, prior speaker_centroids.json is used;
    a part 2 speaker with an empty embedding becomes a new speaker without crashing."""
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"

    _write_json(
        work / "diarize" / "speaker_centroids.json",
        {
            "version": 1,
            "threshold": 0.70,
            "aliases": {},
            "centroids": {"pid-10:SPEAKER_00": {"embedding": [1.0, 0.0, 0.0], "speech_ms": 2000}},
        },
    )
    _write_json(
        work / "asr" / "pid-10.json",
        {"language": "en", "segments": [{"words": [_word(" A", 500, 900)]}]},
    )
    _write_json(
        work / "diarize" / "pid-10.json",
        {
            "track": "pid-10",
            "speakers": ["SPEAKER_00"],
            "turns": [{"start_ms": 0, "end_ms": 2000, "speaker": "SPEAKER_00"}],
            "embeddings": [[]],
        },
    )
    _write_json(
        work / "asr" / "pid-10-2.json",
        {
            "language": "en",
            "segments": [
                {"words": [_word(" B", 10_500, 10_900)]},
                {"words": [_word(" C", 12_500, 12_900)]},
            ],
        },
    )
    _write_json(
        work / "diarize" / "pid-10-2.json",
        {
            "track": "pid-10-2",
            "speakers": ["SPEAKER_00", "SPEAKER_01"],
            "turns": [
                {"start_ms": 10_000, "end_ms": 11_500, "speaker": "SPEAKER_00"},
                {"start_ms": 12_000, "end_ms": 13_500, "speaker": "SPEAKER_01"},
            ],
            "embeddings": [[0.99, 0.05, 0.0], []],
        },
    )
    manifest = _make_manifest(
        meeting_dir,
        tracks=[
            {"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []},
            {"name": "pid-10-2", "source": "process-loopback", "offset_ms": 10_000, "segments": []},
        ],
        continuations=[10_000.0],
    )
    merge_step.run(manifest)
    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    assert [s["speaker"] for s in doc["segments"]] == [
        "pid-10:SPEAKER_00",
        "pid-10:SPEAKER_00",
        "pid-10-2:SPEAKER_01",
    ]
    assert [(s["id"], s["label"]) for s in doc["speakers"]] == [
        ("pid-10:SPEAKER_00", "Speaker 1"),
        ("pid-10-2:SPEAKER_01", "Speaker 2"),
    ]


PARITY_FIXTURE = (
    Path(__file__).resolve().parents[2]
    / "crates"
    / "speakers"
    / "tests"
    / "fixtures"
    / "continuation_parity.json"
)


def _doc(track: str, labels: list[str], embeddings: list, start_ms: int) -> dict:
    return {
        "track": track,
        "speakers": labels,
        "turns": [
            {
                "start_ms": start_ms + i * 3000,
                "end_ms": start_ms + i * 3000 + 2000,
                "speaker": label,
            }
            for i, label in enumerate(labels)
        ],
        "embeddings": embeddings,
    }


def _reconcile(tmp_path: Path, parts: list[list[tuple[str, list[str], list]]], **kwargs):
    """`parts[i]` lists `(track, labels, embeddings)` of recording part `i`."""
    meeting_dir = tmp_path / "meeting"
    tracks = []
    docs = {}
    for part, entries in enumerate(parts):
        for name, labels, embeddings in entries:
            tracks.append(
                {
                    "name": name,
                    "source": "process-loopback",
                    "offset_ms": part * 10_000,
                    "segments": [],
                }
            )
            docs[name] = _doc(name, labels, embeddings, part * 10_000)
    manifest = _make_manifest(
        meeting_dir, tracks, [float(p * 10_000) for p in range(1, len(parts))]
    )
    return manifest, docs, speaker_match.reconcile_meeting_speakers(manifest, docs, **kwargs)


def test_python_matches_shared_parity_fixture(tmp_path):
    fixture = json.loads(PARITY_FIXTURE.read_text(encoding="utf-8"))
    parts: list[list[tuple[str, list[str], list]]] = []
    for track in fixture["tracks"]:
        while len(parts) <= track["part"]:
            parts.append([])
        parts[track["part"]].append(
            (
                track["name"],
                [v["label"] for v in track["voices"]],
                [v["embedding"] for v in track["voices"]],
            )
        )
    _manifest, _docs, (aliases, _centroids) = _reconcile(
        tmp_path, parts, threshold=fixture["threshold"], margin=fixture["margin"]
    )
    assert aliases == fixture["expected_aliases"]


def test_similarity_below_threshold_does_not_merge(tmp_path):
    # cosine 0.69 against the only earlier voice.
    _m, _d, (aliases, centroids) = _reconcile(
        tmp_path,
        [
            [("t1", ["S0"], [[1.0, 0.0, 0.0]])],
            [("t2", ["S0"], [[0.69, 0.7238, 0.0]])],
        ],
    )
    assert aliases == {}
    assert set(centroids) == {"t1:S0", "t2:S0"}
    # 0.71 merges.
    _m, _d, (aliases, _c) = _reconcile(
        tmp_path / "b",
        [
            [("t1", ["S0"], [[1.0, 0.0, 0.0]])],
            [("t2", ["S0"], [[0.71, 0.7042, 0.0]])],
        ],
    )
    assert aliases == {"t2:S0": "t1:S0"}


def test_ambiguous_candidates_are_not_merged(tmp_path):
    _m, _d, (aliases, _c) = _reconcile(
        tmp_path,
        [
            [("t1", ["S0", "S1"], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]])],
            [("t2", ["S0"], [[0.70, 0.70, 0.0]])],
        ],
    )
    assert aliases == {}


def test_several_tracks_in_one_part_each_match_their_own_voice(tmp_path):
    _m, _d, (aliases, _c) = _reconcile(
        tmp_path,
        [
            [("t1", ["S0", "S1"], [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]])],
            [
                ("t2", ["S0"], [[0.0, 0.99, 0.1]]),
                ("t3", ["S0"], [[0.99, 0.0, 0.1]]),
            ],
        ],
    )
    assert aliases == {"t2:S0": "t1:S1", "t3:S0": "t1:S0"}


def test_valid_vector_rejects_non_list_embeddings():
    for bad in ("abc", 5, {"a": 1}, None, ["x", "y"], [[1.0], [2.0]]):
        assert speaker_match._valid_vector(bad) is None
    assert speaker_match._valid_vector([3.0, 4.0]).tolist() == [0.6, 0.8]


def test_reconcile_does_not_crash_on_non_list_embedding(tmp_path):
    _m, _d, (aliases, centroids) = _reconcile(
        tmp_path,
        [
            [("t1", ["S0"], ["not-a-list"])],
            [("t2", ["S0"], [[1.0, 0.0]])],
        ],
    )
    assert aliases == {}
    assert set(centroids) == {"t2:S0"}


def test_stale_centroids_file_is_replaced_or_removed(tmp_path):
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    stale = {
        "version": 1,
        "aliases": {"pid-10-2:SPEAKER_00": "pid-10:SPEAKER_01"},
        "centroids": {},
    }
    _write_json(work / "diarize" / "speaker_centroids.json", stale)
    manifest = _make_manifest(
        meeting_dir,
        [
            {"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []},
            {"name": "pid-10-2", "source": "process-loopback", "offset_ms": 10_000, "segments": []},
        ],
        [10_000.0],
    )
    # Diarization without usable embeddings: the stale aliases must not survive.
    docs = {
        "pid-10": _doc("pid-10", ["SPEAKER_00"], [[]], 0),
        "pid-10-2": _doc("pid-10-2", ["SPEAKER_00"], [[]], 10_000),
    }
    assert speaker_match.reconcile_and_save(manifest, docs, diarization_regenerated=True) == {}
    saved = json.loads((work / "diarize" / "speaker_centroids.json").read_text(encoding="utf-8"))
    assert saved["aliases"] == {}

    # No diarization at all: the file is removed.
    _write_json(work / "diarize" / "speaker_centroids.json", stale)
    assert speaker_match.reconcile_and_save(manifest) == {}
    assert not (work / "diarize" / "speaker_centroids.json").exists()


def test_prior_centroids_are_ignored_when_diarization_was_regenerated(tmp_path):
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    prior = {
        "version": 1,
        "aliases": {},
        "centroids": {"pid-10:SPEAKER_00": {"embedding": [1.0, 0.0, 0.0], "speech_ms": 2000}},
    }
    _write_json(work / "diarize" / "speaker_centroids.json", prior)
    manifest = _make_manifest(
        meeting_dir,
        [
            {"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []},
            {"name": "pid-10-2", "source": "process-loopback", "offset_ms": 10_000, "segments": []},
        ],
        [10_000.0],
    )
    docs = {
        "pid-10": _doc("pid-10", ["SPEAKER_00"], [[]], 0),
        "pid-10-2": _doc("pid-10-2", ["SPEAKER_00"], [[0.99, 0.05, 0.0]], 10_000),
    }
    assert speaker_match.reconcile_and_save(manifest, docs, diarization_regenerated=True) == {}

    # Same files, diarization unchanged: the earlier centroid is reused.
    _write_json(work / "diarize" / "speaker_centroids.json", prior)
    assert speaker_match.reconcile_and_save(manifest, docs) == {
        "pid-10-2:SPEAKER_00": "pid-10:SPEAKER_00"
    }


def test_labels_stay_per_track_for_multi_track_meeting_without_continuation(tmp_path):
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    for name in ("pid-10", "pid-11"):
        _write_json(
            work / "asr" / f"{name}.json",
            {"language": "en", "segments": [{"words": [_word(" Hi", 500, 900)]}]},
        )
        _write_json(
            work / "diarize" / f"{name}.json",
            _doc(name, ["SPEAKER_00"], [[1.0, 0.0, 0.0]], 0),
        )
    manifest = _make_manifest(
        meeting_dir,
        [
            {"name": "pid-10", "source": "process-loopback", "offset_ms": 0, "segments": []},
            {"name": "pid-11", "source": "process-loopback", "offset_ms": 0, "segments": []},
        ],
        [],
    )
    merge_step.run(manifest)
    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    assert [(s["id"], s["label"]) for s in doc["speakers"]] == [
        ("pid-10:SPEAKER_00", "Speaker 1"),
        ("pid-11:SPEAKER_00", "Speaker 1"),
    ]
