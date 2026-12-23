"""One transcript from the ASR and diarization outputs of all tracks."""

from __future__ import annotations

import contextlib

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

    glossary = _resolve_glossary(manifest)
    audit_path = manifest.work_dir / AUDIT_FILE
    if glossary and terms.is_enabled():
        doc, replacements = terms.correct_transcript(
            doc,
            glossary,
            skip_segment_ids=_edited_segment_ids(manifest),
        )
        write_json(
            audit_path,
            {
                "version": 1,
                "meeting_id": manifest.meeting_id,
                "glossary": glossary,
                "replacements": replacements,
            },
        )
    else:
        with contextlib.suppress(OSError):
            audit_path.unlink()

    schema.validate("transcript", doc)
    write_json(manifest.work_dir / "transcript.json", doc)
    protocol.progress("merge", 1.0, f"{len(doc['segments'])} segments")
