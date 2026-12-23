"""Offline glossary term correction in the worker."""

from __future__ import annotations

import ast
import json
import sys
import types
from pathlib import Path
from typing import Any

import numpy as np
import pytest

from bbb_worker import manifest as manifest_mod
from bbb_worker import models, protocol, schema, terms, transcript, windows
from bbb_worker.steps import asr as asr_step
from bbb_worker.steps import merge as merge_step


def _word(text: str, start_ms: int, end_ms: int) -> dict[str, Any]:
    return {"start_ms": start_ms, "end_ms": end_ms, "text": text}


def _write_json(path: Path, doc: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(doc, ensure_ascii=False), encoding="utf-8")


def _make_manifest(
    meeting_dir: Path,
    *,
    tracks: list[dict[str, Any]] | None = None,
    glossary: list[str] | None = None,
) -> manifest_mod.Manifest:
    options: dict[str, Any] = {"language": "pl"}
    if glossary is not None:
        options["glossary"] = glossary
    doc = {
        "version": 1,
        "meeting_id": "m-terms",
        "tracks": tracks
        or [{"name": "mic", "source": "microphone", "offset_ms": 0, "segments": []}],
        "screenshots": [],
        "options": options,
    }
    path = meeting_dir / "work" / "manifest.json"
    _write_json(path, doc)
    return manifest_mod.load(path, meeting_dir)


def _assert_valid_word_timestamps(doc: dict[str, Any]) -> None:
    schema.validate("transcript", doc)
    for seg in doc["segments"]:
        words = seg["words"]
        if not words:
            continue
        assert transcript.join_words([w["text"] for w in words]) == seg["text"]
        assert words[0]["start_ms"] == seg["start_ms"]
        assert words[-1]["end_ms"] == seg["end_ms"]
        prev_start = -1
        for w in words:
            assert isinstance(w["start_ms"], int)
            assert isinstance(w["end_ms"], int)
            assert 0 <= w["start_ms"] <= w["end_ms"]
            assert w["start_ms"] >= prev_start
            prev_start = w["start_ms"]


def test_terms_module_uses_standard_library_only():
    source = Path(terms.__file__).read_text(encoding="utf-8")
    tree = ast.parse(source)
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                top = alias.name.split(".")[0]
                assert top in sys.stdlib_module_names, f"non-stdlib import: {alias.name}"
                assert top != "bbb_bench"
        elif isinstance(node, ast.ImportFrom):
            assert node.level == 0, "unexpected relative import in terms.py"
            assert node.module is not None
            top = node.module.split(".")[0]
            assert top in sys.stdlib_module_names, f"non-stdlib import: {node.module}"
            assert top != "bbb_bench"


def test_corrector_fixes_phonetic_terms_and_polish_declensions():
    glossary = [
        "Docker",
        "Certbot",
        "firmware",
        "WireGuard",
        "Jetson",
        "Ethernet",
        "Kubernetes",
        "Lidar",
        "CAN bus",
        "GNSS",
    ]
    corrector = terms.Corrector(glossary)

    cases = [
        ("Sprawdź obraz w dokerze.", "Sprawdź obraz w Dockerze.", [("dokerze", "Dockerze")]),
        (
            "Zaktualizuj sertbota na serwerze.",
            "Zaktualizuj Certbota na serwerze.",
            [("sertbota", "Certbota")],
        ),
        (
            "Nowa wersja firmłeru już działa.",
            "Nowa wersja firmware'u już działa.",
            [("firmłeru", "firmware'u")],
        ),
        (
            "Tunel przez łajergarda jest stabilny.",
            "Tunel przez WireGuarda jest stabilny.",
            [("łajergarda", "WireGuarda")],
        ),
        ("Uruchomimy to na dżetsonie.", "Uruchomimy to na Jetsonie.", [("dżetsonie", "Jetsonie")]),
        (
            "Połączenie po eternecie nie zrywa.",
            "Połączenie po Ethernecie nie zrywa.",
            [("eternecie", "Ethernecie")],
        ),
        (
            "Klaster kubernetisa ma trzy węzły.",
            "Klaster Kubernetesa ma trzy węzły.",
            [("kubernetisa", "Kubernetesa")],
        ),
        (
            "Czujnik li dar wymaga kalibracji.",
            "Czujnik Lidar wymaga kalibracji.",
            [("li dar", "Lidar")],
        ),
        ("Ramki idą przez kan bas.", "Ramki idą przez CAN bus.", [("kan bas", "CAN bus")]),
        (
            "Odczyt z kanbas jest poprawny.",
            "Odczyt z CAN bus jest poprawny.",
            [("kanbas", "CAN bus")],
        ),
    ]
    for raw, expected_text, expected_pairs in cases:
        corrected, changes = corrector.correct(raw)
        assert corrected == expected_text
        assert [(c.original, c.replacement) for c in changes] == expected_pairs


def test_corrector_leaves_already_correct_inflected_terms_alone():
    corrector = terms.Corrector(["Docker", "firmware", "GNSS", "Ethernet"])
    sentence = "Używamy Dockera, firmware'u, GNSS-u oraz połączenia po Ethernecie."
    corrected, changes = corrector.correct(sentence)
    assert corrected == sentence
    assert changes == []


@pytest.mark.parametrize(
    "sentence",
    [
        "Spotkanie zespołu odbędzie się w poniedziałek rano o dziewiątej.",
        "Lider projektu Marek przygotował raport oraz kosztorys na piątek.",
        "Kasia i Piotr sprawdzą pakiety oraz makiety przed prezentacją dla klienta.",
        "Podczas weryfikacji certyfikatu nie wykryto żadnych błędów w protokole.",
        "W przyszłym tygodniu Tomasz i Agnieszka zaktualizują harmonogram i budżet.",
        "Proszę wysłać notatkę z komentarzem do dokumentacji przed końcem miesiąca.",
        "Czujnik ciśnienia i filtr powietrza przeszły testy na stanowisku w hali.",
        "Kabel zasilający oraz przekaźnik są już zamontowane w obudowie.",
        "W środę omówimy priorytety, otwarte pytania oraz terminy wdrożenia.",
        "Rozmowa z kontrahentem dotyczyła gwarancji, dostawy oraz warunków umowy.",
        "Zrobiliśmy kopię zapasową plików i sprawdziliśmy wszystkie uprawnienia.",
        "Na podstawie wyników pomiarów wybraliśmy najprostsze rozwiązanie.",
        "W dar wchodzi również dodatkowy zestaw akcesoriów do serwisu.",
        "Do kerownictwa firmy trafiła prośba o akceptację nowego etapu prac.",
    ],
)
def test_ordinary_polish_sentences_stay_unchanged(sentence):
    glossary = [
        "Docker",
        "Certbot",
        "Kubernetes",
        "WireGuard",
        "Lidar",
        "CAN bus",
        "GNSS",
        "firmware",
        "Ethernet",
        "Jetson",
        "Grafana",
        "Prometheus",
        "Terraform",
        "Ansible",
        "Redis",
        "Postgres",
        "Modbus",
        "PyTorch",
        "Tailscale",
        "Cloudflare",
    ]
    corrector = terms.Corrector(glossary)
    corrected, changes = corrector.correct(sentence)
    assert corrected == sentence
    assert changes == []


def test_nothing_changes_without_a_glossary(tmp_path, monkeypatch):
    monkeypatch.delenv(terms.TERM_CORRECT_VARIABLE, raising=False)
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    _write_json(
        work / "asr" / "mic.json",
        {
            "language": "pl",
            "segments": [
                {
                    "words": [
                        _word(" Sprawdź", 0, 400),
                        _word(" dokera", 450, 900),
                        _word(" i", 950, 1050),
                        _word(" sertbota.", 1100, 1600),
                    ]
                }
            ],
        },
    )
    manifest = _make_manifest(meeting_dir, glossary=[])

    merge_step.run(manifest)

    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    _assert_valid_word_timestamps(doc)
    assert doc["segments"][0]["text"] == "Sprawdź dokera i sertbota."
    assert not (work / merge_step.AUDIT_FILE).exists()


def test_merge_corrects_terms_preserves_timestamps_and_writes_audit_file(tmp_path, monkeypatch):
    monkeypatch.delenv(terms.TERM_CORRECT_VARIABLE, raising=False)
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    _write_json(
        work / "asr" / "mic.json",
        {
            "language": "pl",
            "segments": [
                {
                    "words": [
                        _word(" Sprawdź", 100, 400),
                        _word(" dokera,", 450, 900),
                        _word(" li", 1000, 1200),
                        _word(" dar,", 1250, 1600),
                        _word(" kan", 1700, 1950),
                        _word(" bas", 2000, 2300),
                        _word(" i", 2350, 2450),
                        _word(" kanbas.", 2500, 3100),
                    ]
                }
            ],
        },
    )
    manifest = _make_manifest(
        meeting_dir,
        glossary=["Docker", "Lidar", "CAN bus"],
    )

    merge_step.run(manifest)

    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    _assert_valid_word_timestamps(doc)
    seg = doc["segments"][0]
    assert seg["text"] == "Sprawdź Dockera, Lidar, CAN bus i CAN bus."
    assert seg["start_ms"] == 100
    assert seg["end_ms"] == 3100

    # Check exact timestamp preservation for 1-to-1, 2-to-1 collapse, 2-to-2, and 1-to-2 expansion.
    words = seg["words"]
    assert words[0] == {"start_ms": 100, "end_ms": 400, "text": " Sprawdź"}
    assert words[1] == {"start_ms": 450, "end_ms": 900, "text": " Dockera,"}
    assert words[2] == {"start_ms": 1000, "end_ms": 1600, "text": " Lidar,"}
    assert words[3] == {"start_ms": 1700, "end_ms": 1950, "text": " CAN"}
    assert words[4] == {"start_ms": 2000, "end_ms": 2300, "text": " bus"}
    assert words[5] == {"start_ms": 2350, "end_ms": 2450, "text": " i"}
    assert words[6]["text"] == " CAN"
    assert words[7]["text"] == " bus."
    assert words[6]["start_ms"] == 2500
    assert words[6]["end_ms"] == words[7]["start_ms"]
    assert words[7]["end_ms"] == 3100

    audit_path = work / merge_step.AUDIT_FILE
    assert audit_path.is_file()
    audit = json.loads(audit_path.read_text(encoding="utf-8"))
    assert audit["version"] == 1
    assert audit["meeting_id"] == "m-terms"
    assert audit["glossary"] == ["Docker", "Lidar", "CAN bus"]
    assert [
        (r["original"], r["corrected"], r["term"], r["start_ms"], r["end_ms"], r["segment_id"])
        for r in audit["replacements"]
    ] == [
        ("dokera", "Dockera", "Docker", 450, 900, 0),
        ("li dar", "Lidar", "Lidar", 1000, 1600, 0),
        ("kan bas", "CAN bus", "CAN bus", 1700, 2300, 0),
        ("kanbas", "CAN bus", "CAN bus", 2500, 3100, 0),
    ]
    assert all(r["track"] == "mic" and r["score"] >= terms.THRESHOLD for r in audit["replacements"])


@pytest.mark.parametrize("env_value", ["off", "OFF", " off "])
def test_env_var_disables_term_correction_and_clears_stale_audit(tmp_path, monkeypatch, env_value):
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    _write_json(
        work / "asr" / "mic.json",
        {
            "language": "pl",
            "segments": [{"words": [_word(" Sprawdź", 0, 400), _word(" dokera.", 450, 900)]}],
        },
    )
    manifest = _make_manifest(meeting_dir, glossary=["Docker"])

    # First run creates the audit file and applies the correction.
    monkeypatch.delenv(terms.TERM_CORRECT_VARIABLE, raising=False)
    merge_step.run(manifest)
    assert (work / merge_step.AUDIT_FILE).is_file()

    # Re-running with BBB_TERM_CORRECT=off restores uncorrected ASR text and drops stale audit.
    monkeypatch.setenv(terms.TERM_CORRECT_VARIABLE, env_value)
    merge_step.run(manifest)
    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    _assert_valid_word_timestamps(doc)
    assert doc["segments"][0]["text"] == "Sprawdź dokera."
    assert not (work / merge_step.AUDIT_FILE).exists()


def test_never_touches_user_edits(tmp_path, monkeypatch):
    monkeypatch.delenv(terms.TERM_CORRECT_VARIABLE, raising=False)
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    _write_json(
        work / "asr" / "mic.json",
        {
            "language": "pl",
            "segments": [
                {
                    "words": [
                        _word(" Sprawdź", 0, 400),
                        _word(" dokera.", 450, 900),
                        _word(" Nowy", 5000, 5400),
                        _word(" sertbot.", 5450, 5900),
                    ]
                }
            ],
        },
    )
    edits_doc = {
        "segments": {"0": {"text": "Ręczna edycja: dokera zostawiamy.", "excluded": False}}
    }
    edits_path = work / "edits.json"
    _write_json(edits_path, edits_doc)
    edits_before = edits_path.read_bytes()

    manifest = _make_manifest(meeting_dir, glossary=["Docker", "Certbot"])
    merge_step.run(manifest)

    # edits.json is byte-for-byte untouched.
    assert edits_path.read_bytes() == edits_before

    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    _assert_valid_word_timestamps(doc)
    # Segment 0 (edited by user) is untouched; segment 1 (unedited) is corrected.
    assert doc["segments"][0]["text"] == "Sprawdź dokera."
    assert doc["segments"][1]["text"] == "Nowy Certbot."

    # Applying edits overlay preserves the user's edited text verbatim.
    lines = windows.speech_lines(doc, json.loads(edits_path.read_text(encoding="utf-8")))
    assert [ln.text for ln in lines] == [
        "Ręczna edycja: dokera zostawiamy.",
        "Nowy Certbot.",
    ]

    audit = json.loads((work / merge_step.AUDIT_FILE).read_text(encoding="utf-8"))
    assert [(r["segment_id"], r["original"], r["corrected"]) for r in audit["replacements"]] == [
        (1, "sertbot", "Certbot")
    ]


def test_asr_persists_full_glossary_for_merge_beyond_hotwords_cap(tmp_path, monkeypatch):
    """The real queue passes the project glossary to `asr` only; `merge` receives an empty
    glossary in its manifest and reads the full glossary saved by `asr`."""
    monkeypatch.delenv(terms.TERM_CORRECT_VARIABLE, raising=False)
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"

    class FakeModel:
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            pass

        def transcribe(self, audio: Any, **kwargs: Any):
            seg = types.SimpleNamespace(
                start=0.0,
                end=1.0,
                text=" Sprawdź sertbota.",
                words=[
                    types.SimpleNamespace(start=0.0, end=0.4, word=" Sprawdź"),
                    types.SimpleNamespace(start=0.45, end=1.0, word=" sertbota."),
                ],
            )
            return [seg], types.SimpleNamespace(language="pl")

    fake = types.ModuleType("faster_whisper")
    fake.WhisperModel = FakeModel  # type: ignore[attr-defined]
    fake.BatchedInferencePipeline = FakeModel  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "faster_whisper", fake)
    monkeypatch.setattr(models, "local_path", lambda _key: tmp_path)
    monkeypatch.setattr(protocol, "progress", lambda *_args: None)
    monkeypatch.setattr(asr_step, "_prepare_cuda_libraries", lambda: None)
    monkeypatch.setattr(asr_step, "load_track_audio", lambda _m, _t: np.zeros(16_000, np.float32))
    monkeypatch.delenv("BBB_ASR_BATCH", raising=False)

    # Put 30 filler terms before "Certbot" so "Certbot" falls past the 200-char hotwords cap.
    glossary = [f"Term{i:03d}" for i in range(30)] + ["Certbot"]
    asr_manifest = _make_manifest(
        meeting_dir,
        tracks=[{"name": "mic", "source": "microphone", "offset_ms": 0, "segments": ["mic/0.wav"]}],
        glossary=glossary,
    )
    asr_step.run(asr_manifest)

    glossary_file = work / merge_step.GLOSSARY_FILE
    assert glossary_file.is_file()
    assert json.loads(glossary_file.read_text(encoding="utf-8")) == glossary

    # Merge runs with an empty glossary in its manifest, just like the Rust queue runner.
    merge_manifest = _make_manifest(meeting_dir, glossary=[])
    merge_step.run(merge_manifest)

    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    _assert_valid_word_timestamps(doc)
    assert doc["segments"][0]["text"] == "Sprawdź Certbota."
    audit = json.loads((work / merge_step.AUDIT_FILE).read_text(encoding="utf-8"))
    assert [(r["original"], r["corrected"]) for r in audit["replacements"]] == [
        ("sertbota", "Certbota")
    ]

    # Re-running ASR without a glossary removes work/glossary.json so merge makes no changes.
    asr_empty = _make_manifest(
        meeting_dir,
        tracks=[{"name": "mic", "source": "microphone", "offset_ms": 0, "segments": ["mic/0.wav"]}],
        glossary=[],
    )
    asr_step.run(asr_empty)
    assert not glossary_file.exists()

    merge_step.run(merge_manifest)
    doc_after = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    assert doc_after["segments"][0]["text"] == "Sprawdź sertbota."
    assert not (work / merge_step.AUDIT_FILE).exists()


def test_multiple_corrections_in_single_word_token_keep_valid_timestamps():
    doc = {
        "version": 1,
        "meeting_id": "m-packed",
        "language": "pl",
        "speakers": [{"id": "user", "label": "You", "kind": "user"}],
        "segments": [
            {
                "id": 0,
                "track": "mic",
                "speaker": "user",
                "start_ms": 1000,
                "end_ms": 2000,
                "text": "doker, kanbas.",
                "words": [{"start_ms": 1000, "end_ms": 2000, "text": " doker, kanbas."}],
            }
        ],
    }
    updated, replacements = terms.correct_transcript(doc, ["Docker", "CAN bus"], enabled=True)
    _assert_valid_word_timestamps(updated)
    assert updated["segments"][0]["text"] == "Docker, CAN bus."
    assert [(r["original"], r["corrected"]) for r in replacements] == [
        ("doker", "Docker"),
        ("kanbas", "CAN bus"),
    ]


def test_corrupt_edits_and_glossary_files_do_not_break_merge(tmp_path, monkeypatch):
    monkeypatch.delenv(terms.TERM_CORRECT_VARIABLE, raising=False)
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    _write_json(
        work / "asr" / "mic.json",
        {
            "language": "pl",
            "segments": [{"words": [_word(" dokera", 0, 500)]}],
        },
    )
    (work / "edits.json").write_text("{not valid json", encoding="utf-8")
    (work / merge_step.GLOSSARY_FILE).write_text("{not valid json", encoding="utf-8")

    manifest = _make_manifest(meeting_dir, glossary=[])
    merge_step.run(manifest)
    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    _assert_valid_word_timestamps(doc)
    assert doc["segments"][0]["text"] == "dokera"
    assert (work / "edits.json").read_text(encoding="utf-8") == "{not valid json"


_REVIEW_GLOSSARY = [
    "Docker", "Certbot", "firmware", "bootloader", "WireGuard", "Jetson", "Ethernet", "CAN bus",
    "Lidar", "router", "Vite", "Stripe", "Thread", "Power BI", "Influx", "Vector", "Consul",
    "Celery", "Python", "Canna", "Caddy", "Matter", "Raspberry Pi 5", "ESP32", "STM32",
    "Kowalski", "Nowicki", "Component", "Container", "Controller", "Cluster",
]  # fmt: skip


@pytest.mark.parametrize(
    "sentence",
    [
        "I would rather wait.",
        "Use a white background here.",
        "Please strip the prefix.",
        "Do not tread there.",
        "It is power by design.",
        "The plan is in flux.",
        "Ten wektor jest długi.",
        "Nowy konsul przyjechał.",
        "Kupiłem seler na targu.",
        "To jest duży piton.",
        "Weź kana z półki.",
        "Stare kady stoją w rogu.",
        "Nie ma takiej materii.",
        "We bought a raspberry pi yesterday.",
        "We bought a raspberry pi 4 yesterday.",
        "Flash the stm 23 board.",
        "Version esp 3 is out.",
        "Pani Kowalska prowadzi spotkanie.",
        "Pan Nowacki prowadzi spotkanie.",
        "Raport od Kowalskiej i Nowackiego.",
        "Ten komponent i kontroler są w kontenerze na klaster.",
    ],
)
def test_correction_does_not_rewrite_facts_or_ordinary_words(sentence):
    assert terms.Corrector(_REVIEW_GLOSSARY).correct(sentence) == (sentence, [])


@pytest.mark.parametrize(
    ("raw", "expected"),
    [
        ("The new firmwar is out.", "The new firmware is out."),
        ("The boatloader is locked.", "The bootloader is locked."),
        ("The San Bus is silent.", "The CAN bus is silent."),
        ("A raspbery pi 5 is enough.", "A Raspberry Pi 5 is enough."),
        ("Flash the esp 32 board.", "Flash the ESP32 board."),
    ],
)
def test_correction_keeps_safe_fixes(raw, expected):
    assert terms.Corrector(_REVIEW_GLOSSARY).correct(raw)[0] == expected


def test_digits_are_never_collapsed_in_sound_keys():
    assert terms.sound_key("v33") != terms.sound_key("v3")
    assert terms.Corrector(["Modul X100"]).correct("modul x10")[1] == []


def test_failing_correction_keeps_the_uncorrected_transcript(tmp_path, monkeypatch, capsys):
    monkeypatch.delenv(terms.TERM_CORRECT_VARIABLE, raising=False)
    meeting_dir = tmp_path / "meeting"
    work = meeting_dir / "work"
    _write_json(
        work / "asr" / "mic.json",
        {"language": "pl", "segments": [{"words": [_word(" dokera", 0, 500)]}]},
    )
    _write_json(work / merge_step.AUDIT_FILE, {"stale": True})

    def boom(*_args: Any, **_kwargs: Any) -> None:
        raise RuntimeError("boom")

    monkeypatch.setattr(terms, "correct_transcript", boom)
    merge_step.run(_make_manifest(meeting_dir, glossary=["Docker"]))

    doc = json.loads((work / "transcript.json").read_text(encoding="utf-8"))
    assert doc["segments"][0]["text"] == "dokera"
    assert not (work / merge_step.AUDIT_FILE).exists()
    assert "term correction failed" in capsys.readouterr().err


@pytest.mark.parametrize(
    "raw, expected",
    [
        ("Sprawdzamy Zepiron jutro.", "Sprawdzamy Zefiron jutro."),
        ("Wyniki Zepironu są gotowe.", "Wyniki Zefironu są gotowe."),
        ("Pracujemy nad Zepironem.", "Pracujemy nad Zefironem."),
        ("Zepiron kosztuje 1250 zł i 37 części.", "Zefiron kosztuje 1250 zł i 37 części."),
    ],
)
def test_p_heard_for_f_is_corrected(raw, expected):
    assert terms.Corrector(["Zefiron"]).correct(raw)[0] == expected


@pytest.mark.parametrize(
    "term, sentence",
    [
        ("Zefirski", "Zadanie dostał Zepirski."),
        ("Zefiron 2", "Zepiron 3 jest nowy."),
        ("Zefiron", "Budżet 1250,37 części."),
    ],
)
def test_p_f_slip_leaves_surnames_and_numbers_alone(term, sentence):
    assert terms.Corrector([term]).correct(sentence)[0] == sentence
