# Architecture decision records

Each record states the context, the decision, its consequences and the alternatives considered. Records marked *Proposed* wait for confirmation: at the Stage 0 decision gate (see [RISKS-AND-POC.md](../RISKS-AND-POC.md)) or at the stop-and-ask point of their stage in [ROADMAP.md](../ROADMAP.md).

| No. | Decision | Status |
|---|---|---|
| [0001](0001-technology-stack.md) | Technology stack and build-versus-fork strategy | Accepted |
| [0002](0002-audio-capture.md) | Audio capture and recording format | Accepted |
| [0003](0003-speech-recognition.md) | Speech recognition | Accepted |
| [0004](0004-diarization-and-speaker-recognition.md) | Diarization and speaker recognition | Accepted |
| [0005](0005-llm-backend.md) | Language model and backend | Accepted |
| [0006](0006-vision.md) | Screenshot description | Accepted |
| [0007](0007-long-transcripts.md) | Long transcripts and structured extraction | Accepted |
| [0008](0008-chrome-extension.md) | Browser tab capture | Accepted |
| [0009](0009-git-as-source-of-truth.md) | Git repository as the source of truth | Accepted |
| [0010](0010-discord-webhook-and-bot.md) | Discord webhook and bot | Accepted |
| [0011](0011-secret-storage.md) | Secret storage | Accepted |
| [0012](0012-model-licensing.md) | Model licensing and distribution | Accepted |
| [0013](0013-languages.md) | Interface and content languages | Accepted |
| [0014](0014-recorder-ipc-and-screenshot-overlay.md) | Recorder control, IPC conventions and region screenshots | Accepted |
| [0015](0015-processing-pipeline.md) | Processing pipeline: queue, worker contract and GPU guard | Accepted |
| [0016](0016-speaker-recognition.md) | Speaker recognition: embeddings, thresholds, profiles and sample clips | Accepted |
| [0017](0017-cycles-extraction-and-drafts.md) | Cycles, extraction, report modes and drafts | Accepted |
| [0018](0018-publishing.md) | Publishing: commit, issues, Discord and the outbox | Accepted |
| [0019](0019-default-publish-rule-per-target.md) | Default publish rule per target, explicit choice, corrections after publication | Accepted |
| [0020](0020-bridge-protocol-and-pairing.md) | Bridge protocol version 2, pairing and pushed tab tracks | Accepted |
| [0021](0021-extension-distribution.md) | Browser extension: distribution, identity and defaults | Accepted |
| [0022](0022-meeting-detection.md) | Meeting detection: rules, sensitivity and the default | Accepted |
| [0023](0023-discord-bot-and-notion-export.md) | Discord bot and Notion export | Accepted |
| [0024](0024-installer-signing.md) | Installer signing | Proposed |
| [0025](0025-model-revision-pinning.md) | Model revision pinning | Accepted |
| [0026](0026-global-people-and-voice-profiles.md) | Global people and voice profiles | Proposed |
| [0027](0027-bundled-worker-and-first-run-downloads.md) | Bundled worker and first-run downloads | Proposed |
| [0028](0028-replace-meeting-json-on-update.md) | `meeting.json` is replaced when a published meeting is updated | Accepted |
| [0029](0029-project-knowledge-base.md) | Project knowledge base | Accepted |
| [0030](0030-linux-support.md) | Linux support | Proposed |
