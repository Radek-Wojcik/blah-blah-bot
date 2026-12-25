# Blah Blah Bot

Local meeting recorder and notes assistant for Windows, with an experimental Linux build, that turns calls and media files into structured drafts, GitHub issues, Discord summaries, Notion tasks, and local Markdown notes using on-device models.

[![CI](https://github.com/Radek-Wojcik/blah-blah-bot/actions/workflows/ci.yml/badge.svg)](https://github.com/Radek-Wojcik/blah-blah-bot/actions/workflows/ci.yml)
[![Version: 1.1.0](https://img.shields.io/badge/version-1.1.0-green)](https://github.com/Radek-Wojcik/blah-blah-bot/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)
![Platform: Windows, Linux (experimental)](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20(experimental)-blue)
[![Rust: 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange)](Cargo.toml)

![Animated tour in demo mode: first-run setup, processing a meeting, naming voices and the report](docs/img/hero.gif)

## Why Blah Blah Bot

- **Local-first by default:** Transcription, speaker diarization, slide vision, and report extraction run on your GPU using local models by default; transcripts go to another machine for processing only if you configure an external model server there or confirm cloud inference for a meeting.
- **No bot joins the call:** Captures your microphone, Windows desktop apps via process loopback (`AudioSrv`-filtered), and individual Chrome tabs without inviting a third-party bot.
- **Traceable, Git-backed notes:** Extracted tasks, decisions, and topics carry verified transcript quotes and timestamps and can live as plain Markdown and YAML in a Git repository.
- **Built for interruptions:** Audio writes in 60-second WAV segments beside an append-only journal (crash recovery loses at most the segment in progress), a `SystemWakeLock` keeps the PC awake during active work, the queue pauses when the GPU is busy, and publishing retries offline via an outbox.

## Features

- **Projects workspace & briefings:** Organize recurring series with a 2-step `ProjectWizard` (new private GitHub repo, local-only, or existing repo), live open-task and topic briefings, a `Default (no context)` inbox, and optional local `.md` auto-save ([User guide](docs/USER-GUIDE.md#projects--briefings), [Project format](docs/CYCLES.md)).
- **Record or import media:** Record from the `Record` tab (12-bar `WaveformEq`) or tray widget, capture region screenshots (`Ctrl+Alt+Shift+F10`), pair the unpacked Chrome extension for per-tab capture and Google Meet detection, or import audio/video with automatic slide detection ([User guide](docs/USER-GUIDE.md#recording), [Browser extension](docs/guides/extension.md)).
- **Staged 9-stage local queue:** Runs Whisper `large-v3-turbo`, pyannote diarization, Qwen3-VL vision, and Gemma 4 12B one stage at a time via `uv` with a GPU guard, temporary queue overrides, scheduled starts, `Force process`, and crash resume ([How it works](docs/HOW-IT-WORKS.md)).
- **Speakers & voice profiles:** Play voice sample clips, confirm automatic matches, merge voices, and enroll participants from 15–30 s samples under `Settings > Voice Profiles` ([User guide](docs/USER-GUIDE.md#meeting-detail-draft-transcript-speakers)).
- **Transcript, draft editing & publishing:** Correct or exclude transcript segments (edits survive re-processing), switch report modes (`fixed`, `template`, `auto`, `by-type`), approve proposed status changes, export standalone `.md` notes, or publish to GitHub (reports, transcripts, issues), Discord (webhooks or REST-only bot with zero privileged intents), and Notion ([User guide](docs/USER-GUIDE.md#meeting-detail-draft-transcript-speakers)).
- **First-run setup & 6-tab Settings:** Guided 7-step wizard prepares the `uv` worker environment, speech/vision models, pinned `llama-server` (`b12774` + `cudart`), and Gemma 4 12B GGUF (or local files); `Settings` covers `AI Models`, `Connectors`, `When to publish`, `Preferences`, `Processing`, and `Voice Profiles` ([User guide](docs/USER-GUIDE.md#settings-6-tabs)).

## Screenshots

Captured in demo mode (`BBB_DEMO=1`) with fictional data and mock servers. See the [full visual tour and workflow GIFs](docs/SCREENSHOTS.md).

| | |
|---|---|
| ![Main recording view with source picker, project briefing and live waveform](docs/img/record-view.png) | ![Transcript with speakers, an edited passage and described screenshots](docs/img/transcript.png) |
| ![Draft editor with the source of an item opened: quote, time and a jump to the transcript](docs/img/draft-source-popover.png) | ![Briefing of a project: open tasks by person, overdue marks and open topics](docs/img/briefing.png) |

## Install

| Platform | Artifact | Size | SHA-256 |
|---|---|---|---|
| Windows 10 x64 | [`Blah-Blah-Bot_1.1.0_x64-setup.exe`](https://github.com/Radek-Wojcik/blah-blah-bot/releases) (per-user NSIS; no MSI) | Published on release (no models bundled) | See [`SHA256SUMS.txt`](https://github.com/Radek-Wojcik/blah-blah-bot/releases) ([verify](docs/INSTALL.md#verify-the-download)) |

> **Windows SmartScreen:** The installer is **not signed** by default. After verifying its SHA-256 hash against `SHA256SUMS.txt`, choose **More info** then **Run anyway** ([SmartScreen & Defender guide](docs/INSTALL.md#smartscreen)). Clean-machine installation and a Defender scan of the 1.1.0 build are still pending manual verification.

### Linux (experimental)

A `.deb` for Ubuntu 24.04 (x86_64) is attached to [releases](https://github.com/Radek-Wojcik/blah-blah-bot/releases) after 1.1.0. It needs PipeWire or PulseAudio and an NVIDIA card. Use an X11 session: under Wayland, screenshots and the global hotkeys do not work. To build the package yourself, with the [build packages](docs/LINUX.md#build-and-install-the-package) installed:

```bash
scripts/build-deb.sh
sudo apt install ./target/installer/blah-blah-bot_1.1.0_amd64.deb
```

It was tested on one machine (Ubuntu 24.04), and not on real calls. See [Building and running on Linux](docs/LINUX.md) and its [limitations](docs/LIMITATIONS.md#linux).

### Requirements

- **OS:** Windows 10 version 2004+ (verified on build 19045; Windows 11 is untested). For Linux, see [above](#linux-experimental).
- **GPU:** NVIDIA with 12 GB VRAM (reference: RTX 3080; peak 9.7 GB absolute in 10 h extraction; smaller cards and non-NVIDIA/CPU-only setups are untested).
- **Disk & network:** ~7.4 GB for the `uv` Python environment, ~8 GB for pinned `llama-server` + Gemma 4 12B GGUF, ~1.6 GB Whisper + pyannote + optional ~5 GB vision model downloaded on first run, plus ~115 MB per track per recorded hour. Offline after setup.
- **Optional tools:** `git` on `PATH` for Git-backed project repositories; Chrome 116+ (tested on 136) for the unpacked browser extension.

## Quick start

1. **Install and complete the 7-step setup wizard** to build the `uv` worker environment, store a Hugging Face read token (for gated speaker diarization), and download or locate `llama-server` and models.
2. **Record or import a meeting:** Open the `Record` tab (or tray widget), pick microphone, app, or Chrome tab sources, choose a project and report mode, and press **Record** (or click `+ Add meeting` to import audio/video).
3. **Review and publish:** Name or confirm voices in **Speakers**, verify quotes and edits in **Draft & Report**, then export `.md` locally or publish to GitHub, Discord, or Notion.

## Privacy and data

- **Where files live:** Installed under `%LOCALAPPDATA%\Blah Blah Bot`. The worker environment, `uv` cache, and downloads live in `%LOCALAPPDATA%\com.github.radek-wojcik.blah-blah-bot`; settings and the SQLite database live in `%APPDATA%\com.github.radek-wojcik.blah-blah-bot`; recordings default to `%USERPROFILE%\Documents\BlahBlahBot\recordings`.
- **Secrets & hardening:** GitHub, Hugging Face, Discord, and Notion tokens plus LLM API keys are stored write-only in the Windows Credential Manager and never written to settings or logs. Strict Tauri CSP, local-drive path checks (UNC paths refused), and public-repo publish confirmation apply.
- **What leaves the machine:** Nothing during recording and local processing. Data leaves when you publish (manually, on approval or automatically, as set under `When to publish`), sync Git remotes, or confirm a per-meeting cloud LLM call (never a default or fallback). An external model server receives transcript text; if you make a server outside your machine or private network the default, Settings shows a warning, but there is no per-meeting confirmation.
- **Audio & voice retention:** Source audio is deleted after successful processing by default (opt in to keep globally or per project). Voice profiles and sample clips stay local. A meeting's clips are removed once all its voices are confirmed or after 30 days by default; one sample per confirmed participant is kept. Voice data can be deleted per person or globally.

## Status & known limitations

Version 1.0.0 was verified on Windows 10 build 19045 with an RTX 3080 12 GB. Benchmarks use synthetic recordings and scripted traces; GitHub publishing and Discord webhooks ran once against a real test repo/webhook, while Notion export and Discord bot publishing are tested against fake servers only. Tab capture and call detection have not been verified on real calls.

Several quality targets are **not met** in 1.0.0, and some results are weak — see [Limitations](docs/LIMITATIONS.md) and [Measured benchmarks](docs/BENCHMARKS.md) for full details:

- **Mixed-language term recall:** 35.1% vs. >=85% target (accepted for 1.0; glossaries reach extraction, not Whisper).
- **Speaker diarization error (DER, 2–4 speakers):** 29.4% on the worst meeting vs. <=15% target (accepted for 1.0).
- **Translation rate (worst meeting):** 5.0% vs. <=1% target (missed with no recorded acceptance).
- **Decision & budget recall (no target set):** 49.9% and 54.3% on the 10-meeting synthetic set (Gemma 4 12B Q4).
- **USB microphone 10 h soak:** 194 discontinuity flags vs. 0 target (audio continuous and exact in length; 0 drops on app tracks).

## Documentation

Browse the full [Documentation index](docs/README.md):

- [Installing on Windows](docs/INSTALL.md) · [Building on Linux](docs/LINUX.md) · [User guide](docs/USER-GUIDE.md) · [Browser extension](docs/guides/extension.md) · [Troubleshooting](docs/TROUBLESHOOTING.md)
- [How it works](docs/HOW-IT-WORKS.md) · [Project format](docs/CYCLES.md) · [Architecture](docs/ARCHITECTURE.md) · [Decision records](docs/decisions/README.md)
- [Limitations](docs/LIMITATIONS.md) · [Measured benchmarks](docs/BENCHMARKS.md) · [Testing](docs/TESTING.md) · [Traceability](docs/TRACEABILITY.md)
- [Security policy](SECURITY.md) · [Security review](docs/SECURITY-REVIEW.md) · [Dependency audit](docs/DEPENDENCY-AUDIT.md) · [Changelog](CHANGELOG.md)

## Development

Requires Rust 1.85+, Node.js 22+, `git`, and [uv](https://docs.astral.sh/uv/) on `PATH`. Build and run from source:

```bash
cd ui && npm ci && npm run build && cd ..
cargo run -p app --release --features custom-protocol
```

Set `BBB_DEMO=1` to run on generated demo data without audio hardware. Run tests locally with `scripts\test-all.ps1` or individually:

```bash
cargo test --workspace
cd ui && npm test && npx playwright test --project=mock
```

For Linux (experimental), see [Building and running on Linux](docs/LINUX.md). See [Testing strategy](docs/TESTING.md) for GPU preflight and real-app E2E suites, and [Installing on Windows](docs/INSTALL.md#building-the-installer) to build the NSIS installer via `scripts\build-installer.ps1`.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for commit conventions, local checks, and temp-folder hygiene rules. Report vulnerabilities privately per [SECURITY.md](SECURITY.md). Track planned post-1.0 work in [Roadmap](docs/ROADMAP.md) and release history in [CHANGELOG.md](CHANGELOG.md).

## License

Released under the [MIT License](LICENSE) by Radosław Wójcik. Third-party attributions and model licenses are listed in [NOTICE](NOTICE).
