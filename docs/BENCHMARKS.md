# Measured benchmarks

Measurements were collected on the reference machine (NVIDIA RTX 3080 12 GB, Windows 10 build 19045) using synthetic recordings and scripted traces unless noted. Raw JSON outputs and regression logs live in [benchmarks/results](../benchmarks/results). For metric definitions, target thresholds, and how to run the harness, see [Testing strategy](TESTING.md), [Regression suite](REGRESSION.md), and [benchmarks/README.md](../benchmarks/README.md).

## Summary by stage

| Stage / Benchmark | Measured result | Target / Note |
|---|---|---|
| Stage 1 · 10 h recording soak (`stage1-soak-10h.json`) | 0.017% CPU, 10.1 MB peak RAM, 0 app track drops | Target <=3% CPU, <=200 MB; mic logged 194 continuity flags (audio continuous, exact length; zero-loss target not met for mic) |
| Stage 2 · 2 h pipeline (`stage2-pipeline-2h.json`) | 6.1 min total (ASR 234 s, diarize 106 s, vision 22 s), 8.5 GB VRAM | Target <=45 min, <=11.5 GB VRAM; VRAM returned to idle after every stage. No report extraction in this run; the Stage 8 full 2 h pipeline took 18 min |
| Stage 3 · Speaker recognition (`stage3-speaker-recognition.json`) | 100% of 3,302 s enrolled speech named; 0/16 false accepts | Target >=90% recall, <=2% false accepts (clean synthetic voices) |
| Stage 4 · Extraction, Gemma 4 12B Q4 (`stage4-extraction-*.json`) | 100% schema & quote validity; 86.0% task recall, 89.3% precision, 92.8% assignee, 92.2% due date; 49.9% decision recall, 54.3% budget recall; 8,867 MiB VRAM above baseline | Met task/schema/quote targets; decision and budget recall are ~50–54% (Qwen3 14B missed task recall, assignee, and due date on the same 10 meetings) |
| Stage 4 · 10 h transcript extraction (`stage4-long-gemma-4-12b-q4.json`) | 51.4 min (43 windows), 9,743 MiB absolute VRAM, 1,431 valid items | Separate-stage 10 h estimate ~86 min; see Stage 8 full 10 h E2E run below |
| Stage 6 · Tab stream & detection (`stage6-tab-30min-synthetic.json`, `stage6-detection-balanced.json`) | 5,978 frames over 120 s (0 lost, 46.3 ms max gap); 6/6 synthetic calls prompted, 0 false prompts on 4 min real idle trace | Reduced 2 min continuity run (`full_run: false`); 30 min real tab, real calls, and 8 h day unverified |
| Stage 8 · Regression & 10 h E2E (`stage8-regression.md`) | Mixed-set term recall 35.1%, worst-meeting DER (2–4 speakers) 29.4%, worst-meeting translation rate 5.0%; 10 h full pipeline E2E 1.86 h (peak 9,490 MiB VRAM); highest peak of any regression step 9,813 MiB | Missed and accepted for 1.0: term recall (target >=85%), DER 2–4 speakers (target <=15%); translation rate 5.0% (target <=1%) is missed with no recorded acceptance; 10 h E2E within <=4 h target (above both the 0.97 h Stage 0 estimate and the ~86 min sum of separately measured stages) |

## Summary speed-up (MTP draft model)

Extraction with Gemma 4 12B Q4 on the RTX 3080 12 GB: 10 synthetic sets, context 16384, one slot, `llama.cpp` `b12774` for all three columns. `ngram-mod` is shown for comparison and is not used by the application.

| | Without speculation | `ngram-mod` | MTP draft |
|---|---|---|---|
| Seconds per 1000 words | 57.3 | 35.4 | 33.9 |
| Generation, tokens/s (range over sets) | 65-68 | 84-128 | 133-143 |
| Task recall / precision | 85.6 / 88.3 % | 83.1 / 88.9 % | 86.9 / 88.9 % |
| Assignee / due date accuracy | 89.6 / 86.9 % | 90.4 / 88.0 % | 93.0 / 88.5 % |
| Peak VRAM above baseline, MiB | 9,385 | 9,559 | 9,905 |

Answer length varies between runs, so tokens/s (about 2x) is the reliable speed figure. The quality figures come from one run each: read them as no loss, not as an improvement. No meeting failed. Long transcripts have not been run with the draft.

## Unmet targets & caveats

Targets are listed in [Testing strategy](TESTING.md#5-thresholds). The list below covers those missed in version 1.0.0 and other weak results. See [Limitations](LIMITATIONS.md) for the full list of open gaps (G1–G13) and [Roadmap](ROADMAP.md) for post-1.0 improvement plans:

- **Mixed-language term recall:** 35.1% against a >=85% target (accepted for 1.0). Project glossaries assist report extraction, not Whisper transcription.
- **Speaker diarization error (DER, 2–4 speakers):** 29.4% on the worst meeting against a <=15% target (accepted for 1.0). Treat speaker labels as suggestions and verify using sample clips.
- **Translation rate (worst meeting):** 5.0% against a <=1% target (missed with no recorded acceptance).
- **Decision and budget recall (no target set):** 49.9% decision recall and 54.3% budget recall on the 10-meeting synthetic set (Gemma 4 12B Q4).
- **USB microphone continuity flags:** 194 discontinuity flags in the 10-hour soak test (about one every 3 minutes) against a 0-drop target, though recorded audio was continuous and exact in length (application tracks had 0 drops).
- **Test provenance:** Audio benchmarks use synthetic voices and scripted transcripts; browser tab capture continuity used a 2-minute synthetic stream; Notion export and Discord bot publishing are tested against fake servers only.
