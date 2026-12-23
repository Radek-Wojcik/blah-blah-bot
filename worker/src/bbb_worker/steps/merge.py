"""One transcript from the ASR and diarization outputs of all tracks."""

from __future__ import annotations

import contextlib
import sys
import traceback
from typing import Any

from .. import protocol, schema, terms, transcript
from ..manifest import Manifest
from . import read_json, speaker_match, write_json

AUDIT_FILE = "term_corrections.json"
GLOSSARY_FILE = "glossary.json"


def _resolve_glossary(manifest: Manifest) -> list[str]:
    """Project glossary from the manifest, or saved by the ASR step when the manifest omits it."""
    direct = terms.normalize_glossary(manifest.options.get("glossary"))
    if direct:
        return direct
    saved_path = manifest.work_dir / GLOSSARY_FILE
    if not saved_path.is_file():
        return []
    try:
        saved = read_json(saved_path)
    except (OSError, ValueError):
        return []
    return terms.normalize_glossary(saved) if isinstance(saved, list) else []


def _edited_segment_ids(manifest: Manifest) -> set[int]:
    """Segment ids that already hold a user text edit in `work/edits.json` (read-only)."""
    edits_path = manifest.work_dir / "edits.json"
    if not edits_path.is_file():
        return set()
    try:
        doc = read_json(edits_path)
    except (OSError, ValueError):
        return set()
    segments = doc.get("segments") if isinstance(doc, dict) else None
    if not isinstance(segments, dict):
        return set()
    edited: set[int] = set()
    for key, value in segments.items():
        if isinstance(value, dict) and value.get("text") is not None:
            try:
                edited.add(int(key))
            except (TypeError, ValueError):
                continue
    return edited


def _correct_terms(manifest: Manifest, doc: dict[str, Any]) -> dict[str, Any]:
    """Glossary term correction with its audit file. Optional: a failure keeps `doc` as it is."""
    audit_path = manifest.work_dir / AUDIT_FILE
    try:
        glossary = _resolve_glossary(manifest)
        if glossary and terms.is_enabled():
            corrected, replacements = terms.correct_transcript(
                doc,
                glossary,
                skip_segment_ids=_edited_segment_ids(manifest),
            )
            schema.validate("transcript", corrected)
            write_json(
                audit_path,
                {
                    "version": 1,
                    "meeting_id": manifest.meeting_id,
                    "glossary": glossary,
                    "replacements": replacements,
                },
            )
            return corrected
    except Exception:  # noqa: BLE001 - the uncorrected transcript is still a good result
        print("merge: term correction failed, transcript left uncorrected", file=sys.stderr)
        traceback.print_exc(file=sys.stderr)
    with contextlib.suppress(OSError):
        audit_path.unlink()
    return doc


def run(manifest: Manifest) -> None:
    asr = {}
    diarization = {}
    diarize_docs = {}
    for track in manifest.tracks:
        asr_path = manifest.work_dir / "asr" / f"{track.name}.json"
        if asr_path.exists():
            asr[track.name] = read_json(asr_path)
        diar_path = manifest.work_dir / "diarize" / f"{track.name}.json"
        if diar_path.exists() and not track.is_microphone:
            doc = read_json(diar_path)
            diarize_docs[track.name] = doc
            diarization[track.name] = [
                (t["start_ms"], t["end_ms"], t["speaker"]) for t in doc["turns"]
            ]

    aliases = speaker_match.reconcile_and_save(manifest, diarize_docs)

    doc = transcript.merge(
        manifest.meeting_id,
        [{"name": t.name, "source": t.source} for t in manifest.tracks],
        asr,
        diarization,
        continuations=manifest.continuations,
        speaker_aliases=aliases or None,
    )

    doc = _correct_terms(manifest, doc)
    schema.validate("transcript", doc)
    write_json(manifest.work_dir / "transcript.json", doc)
    protocol.progress("merge", 1.0, f"{len(doc['segments'])} segments")
