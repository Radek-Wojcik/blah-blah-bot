# How it works

Blah Blah Bot is a Tauri + Rust desktop application that manages audio capture, the SQLite store, the 9-stage job queue, and publishing. Python workers run one stage at a time via `uv` so models never compete for VRAM. For crate boundaries, IPC contracts, and storage schemas, see [Architecture](ARCHITECTURE.md).

## Processing pipeline

```mermaid
flowchart LR
    A["Record or Import<br/>mic + apps + tabs / media"] --> B["Queue<br/>GPU guard & schedule"]
    B --> C["Transcribe, Diarize & Merge<br/>Whisper + pyannote"]
    C --> D["Speaker ID & Clips<br/>voice profiles + sample clips"]
    D --> E["Describe Slides<br/>vision model"]
    E --> F["Extract & Reduce<br/>quotes, tasks, topics, draft"]
    F --> G["Audio Cleanup<br/>remove or keep source audio"]
    G --> H["Review & Publish<br/>GitHub, Discord, Notion, .md"]
```

### Queue stages

Each processing job runs up to nine resumable stages in order (`crates/queue/src/stage.rs`). If a worker crashes or the PC restarts, the queue resumes from the interrupted stage.

| Stage | GPU required | Purpose |
|---|---|---|
| `asr` | Yes | Transcribe each audio track with word timestamps (`faster-whisper-large-v3-turbo`) |
| `diarize` | Yes | Separate speakers on tracks that mix multiple voices (`pyannote/speaker-diarization-community-1`) |
| `merge` | No | Combine tracks and speaker segments into one timeline and apply offline glossary term correction when the project has a glossary (`work/term_corrections.json`; `BBB_TERM_CORRECT=off` disables it) |
| `speaker_id` | No | Match detected voice embeddings against local voice profiles |
| `clips` | No | Cut short sample clips of detected voices for manual naming or confirmation |
| `vision` | Yes | Describe captured or slide-detected screenshots in transcript context (`Qwen3-VL-8B`, optional) |
| `extract` | Managed LLM only | Extract tasks, decisions, open topics, budgets, and verified quotes across transcript windows |
| `reduce` | Managed LLM only | Deduplicate items, link open topics/issues, propose status changes, and assemble the draft report |
| `audio_cleanup` | No | Remove source audio after every prior stage succeeds and the draft exists (skipped when keep-audio is enabled) |

## Report modes & LLM backends

| Mode / Backend | Behavior |
|---|---|
| `fixed` | Built-in sections: summary, decisions, tasks, open topics, notes, ideas, budgets |
| `template` | Sections declared in a project Markdown template (see [Project repository format](CYCLES.md)) |
| `auto` | Sections proposed by the model from extracted items (editable in the draft) |
| `by-type` | Template mapped from the meeting type chosen before recording |
| `managed` (default) | Local `llama-server` with a `.gguf` model (`16384` context by default) |
| `external` | Any OpenAI-compatible server you configure, normally on this machine or your network; a default server elsewhere raises a warning in Settings; API keys are sent over plain `http` only to this machine |
| `cloud` | Per-meeting opt-in only, never a default or fallback; shows endpoint host and byte count before confirming |

## On-device models & hardware

Models are never bundled in the Windows installer. On first run, the 7-step setup wizard prepares the `uv` worker environment and downloads pinned revisions (or lets you point to existing local files):

| Component | Default artifact | Pinned source | Notes |
|---|---|---|---|
| Speech recognition | Whisper `large-v3-turbo` (`int8_float16`) | `dropbox-dash/faster-whisper-large-v3-turbo` | MIT, ~1.6 GB |
| Speaker diarization | pyannote `community-1` | `pyannote/speaker-diarization-community-1` | CC-BY-4.0, gated (requires your Hugging Face read token) |
| Vision (optional) | Qwen3-VL 8B Instruct Q4_K_M + mmproj | `Qwen/Qwen3-VL-8B-Instruct-GGUF` | Apache-2.0, ~5 GB; can be skipped |
| LLM runtime | `llama-server` + CUDA 12.4 runtime (`cudart`) | `ggml-org/llama.cpp` release `b12774` | ~750 MB combined zip archives |
| Language model | Gemma 4 12B Instruct Q4_K_M | `bartowski/gemma-4-12B-it-GGUF` | ~7.7 GB GGUF; or use any compatible local `.gguf` |
| Summary speed-up (optional) | Gemma 4 12B MTP draft Q8_0 | `ggml-org/gemma-4-12B-it-GGUF` | Apache-2.0, 444 MB; only with the default language model |

- **Hardware baseline:** Verified on Windows 10 build 19045 with an NVIDIA RTX 3080 (12 GB VRAM). Peak VRAM was 8.5 GB on a 2-hour recording (transcription, speaker separation and vision) and 9.7 GB absolute (9,743 MiB) for the extraction of a 10-hour transcript; the highest peak of any Stage 8 regression step was 9,813 MiB. Smaller GPUs and CPU-only setups are untested.
- **Summary speed-up:** the draft model downloads by itself in the background when the default language model is used by the managed backend and the graphics card has at least 10,300 MiB of video memory. The application fetches it like the default model (pinned commit, exact size and SHA-256, resumable), so it needs no processing environment. An unknown size skips it. It can be cancelled in Settings > AI Models or in the setup; a cancel is remembered and **Download** starts it again. A failed download is tried again at the next start. The server is started with it only for one slot, a context of at most 16384 and at least 10,300 MiB of free video memory, and without it if that start fails. It adds about 520 MiB to the peak ([Benchmarks](BENCHMARKS.md#summary-speed-up-mtp-draft-model)). `BBB_LLAMA_DRAFT=off` turns it off.
- **Offline operation:** After the Python environment and models are cached locally, recording and processing with the managed `llama-server` run completely offline.
- **Download verification note:** Pinned sizes and SHA-256 digests for `llama.cpp` `b12774`, `cudart`, and `gemma-4-12B-it-Q4_K_M.gguf` in `crates/app/src/downloads.rs` have not yet been verified by a live download; the downloader checks exact size and SHA-256 and fails closed if either differs (see [Installing on Windows](INSTALL.md#downloaded-on-first-run-pinned)).
