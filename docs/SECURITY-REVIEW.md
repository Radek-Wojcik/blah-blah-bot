# Security review

Review date: 2026-11-22 (updated 2026-12-22 for 1.0.0 and 2026-12-23 for 1.1.0). This
page records what was reviewed, how, what was found and what was done about it. To report a
vulnerability, see `SECURITY.md`.

## Scope

Reviewed:

- The 1.0.0 codebase (the 1.0.0 release branch with Stages 5, 6 and 7 merged): the desktop application (Tauri
  shell, IPC commands, settings, secrets, GitHub OAuth device flow in `github_connect.rs`,
  pinned first-run downloads in `downloads.rs`), the Rust crates (`queue`, `cycle-store`,
  `store`, `recorder`, `bridge`, `publishers` including GitHub, Discord webhook/bot and
  Notion), the Chrome extension (`extension/`), the Python worker, the installer scripts and
  the CI and release workflows.

Not reviewed: third-party code (dependencies are covered by `docs/DEPENDENCY-AUDIT.md`), the
Windows operating system, and the security of the services the application talks to.

## Method

- Manual reading of the source, following each trust boundary in the threat model below:
  webview to Rust commands, application to worker process, application to `git`, application
  to the network, and the build and release pipeline.
- Targeted checks of the places where untrusted data meets a dangerous operation: process
  start, path handling, URL handling, logging, deserialization and model loading.
- Comparison of the preliminary findings of the release plan with the code, and a check of
  the fixes that were already made.
- Each finding was verified in the code before it was fixed. Tests were added where a test is
  practical (listed in the table).

## Summary

| Severity | Count |
|---|---|
| High | 0 |
| Medium | 1 |
| Low | 12 |
| Info | 10 |

No finding allows remote code execution without a preceding step by the user or a party that
already controls a repository, a model repository or the user's account.

## Findings

Status values: **fixed** (verified in the 1.0.0 release branch), **partially fixed** (mitigated in part, with the
remainder noted), **accepted** (with the reason), **open** (not yet fixed).

| ID | Severity | Area | Finding | Status |
|---|---|---|---|---|
| F01 | Medium | Worker | Hugging Face downloads were not pinned to a commit. Fix: every model has a pinned 40-digit revision used by download and by the offline lookup; a test checks every configured model. | fixed |
| F02 | Low | Queue | `HF_TOKEN` was passed to every worker process, not only the model download. Fix: `HF_TOKEN` is now passed only to `models --ensure`, and both `HF_TOKEN` and `HUGGING_FACE_HUB_TOKEN` are stripped from inference steps (`asr`, `diarize`, `vision`, `extract`, `reduce`) and `models --status`; a unit test covers it. | fixed |
| F03 | Low | Worker | `llama-server` inherited the worker environment (including `HF_TOKEN`). Fix: `llama.llama_env()` strips `HF_TOKEN` and `HUGGING_FACE_HUB_TOKEN` before spawning `llama-server`; a unit test covers it. | fixed |
| F04 | Low | Cycle store | `git` ran the hooks, `core.fsmonitor` and helpers named by the repository's own configuration. Fix: every call now sets `core.hooksPath` to the null device, `core.fsmonitor=false`, `protocol.ext.allow=never` and `protocol.file.allow=user`; a test checks that a hook and a monitor do not run. | fixed |
| F05 | Low | Cycle store | The publish token was in the environment of every `git` command of a publish. Fix: `auth_env` is now passed only via `Git::run_network` on `fetch` and `push` commands (while preserving `F04` hardening on all commands). | fixed |
| F06 | Low | Cycle store | The authorization header was sent without `http.followRedirects=false`. Fix: `auth_env` now sets `GIT_CONFIG_COUNT=2` with `http.followRedirects=false`. | fixed |
| F07 | Low | Stage 5 & 7 UI | UI links took their address from API responses without a scheme check. Fix: Stage 5 and Stage 7 UI links (`CorrectionsPanel` including Discord thread URLs, `CycleTasks`, `PublishPanel`, `StatusProposals`, `DiscordInviteBox`, `ConnectorsTab`, `GithubConnect`, `MeetingDetail`, `ProjectDetail`) are checked via `safeHttpUrl`/`safeHttpsUrl`/`isSafeHttpUrl` and rendered through `ExternalLink` (`normalizeExternalUrl`), and the Rust `open_external_url` command re-validates `http://`/`https://` via `validate_external_url`. | fixed |
| F08 | Low | Stage 5 shell | The stage 5 content security policy lacked the hardening directives of the release branch. Fix: kept the hardened CSP (`base-uri 'none'; form-action 'none'; object-src 'none'`, tightened `connect-src`) across the merge. | fixed |
| F09 | Low | App | A stored `llama-server` or `uv` path that failed validation was still started. Fix: a path that fails the check is not returned for starting; a test covers it. | fixed |
| F10 | Low | App | Without a bundled `uv`, the first `uv.exe` on the `PATH` is used. Fix: installer builds (`scripts/build-installer.ps1`) bundle a pinned, SHA256-verified `bin/uv.exe` (`0.11.15`), enforced at build time by `crates/app/bundle_guard.rs` (`BBB_INSTALLER_BUILD=1`), and `resolve_uv` uses the configured path, then `<resources>/bin/uv.exe`, then `PATH`. Installer builds always carry the bundled file, so `PATH` is reached only if it is missing or in builds without the bundle. | fixed (installer builds) |
| F11 | Low | App | A repository folder or recordings folder could be a network (UNC) or relative path. Fix: both must be absolute and on a local drive when they are set; tests cover UNC, device-namespace and relative paths. Values saved by earlier versions are not changed. | fixed |
| F12 | Low | App, worker | A failed stage was logged at error level with the worker's message, which can quote meeting content. Fix: the log keeps the stage and the length of the message; the full text stays in the job record. The worker's schema messages no longer quote the offending value; a test covers it. | fixed |
| F13 | Low | CI | The release workflow kept the workflow token in the checkout. Fix: checkouts in both workflows do not persist credentials; the release workflow has no default permissions and gives its one job `contents: write`, used only by the last step. | fixed |
| F14 | Info | CI | Third-party actions were pinned to tags, not commit hashes. Fix: all actions in `.github/workflows/ci.yml` and `release.yml` are pinned to full commit SHAs with version comments. | fixed |
| F15 | Info | Worker | The local port of `llama-server` is chosen before the server starts and the server has no API key. Needs a process already running as the user. | accepted for now (local, same-user only) |
| F16 | Info | App | `BBB_LOG` could enable debug logging of the HTTP libraries in a release build. Fix: release builds clamp `ureq=warn` and `ureq_proto=warn` in `logging::build_filter`; a unit test covers it. | fixed |
| F17 | Info | Cycle store | `fetch_open_issues` HTTP agent did not require https. Fix: `validate_api_base` enforces `https://` (allowing `http://` only for loopback hosts in tests) and rejects credentials, and `agent()` disables redirects; a unit test covers it. | fixed |
| F18 | Info | App | Commands are not restricted per window; the style policy allows inline styles. Defense in depth only. | accepted (no webview content is untrusted today) |
| F19 | Info | Worker | `worker/src/bbb_worker/llm_client.py` (`check_base_url`) enforces `https://` for `cloud` (loopback excepted) but still allows plain `http://` for `external` if a caller passes `BBB_LLM_API_KEY`; the Rust application blocks sending keys over plain `http://` to remote hosts. | open (defended in app) |
| F20 | Info | Cycle store | Identifiers could be Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`). Fix: `is_identifier`, `Cycle::semantic_issues` and `repo_path_problem` now reject them case-insensitively; unit tests cover cycle IDs, participant IDs, template names and paths. | fixed |
| F21 | Info | Stage 5 secrets | A `cred:` reference can name a secret stored for another cycle. | accepted for now (needs the user's approval of the plan, which names the channel) |
| F22 | Info | Stage 6 | An empty allow-list accepted any browser extension origin for pairing, and `conn.rs` checked `<= 64` alphanumeric chars. Fix: `conn::request_allowed` now fails closed on empty `allowed_ids` and enforces 32-char `[a-p]`, `ServerConfig::default()` pins `EXTENSION_ID`, and `BridgeSettings::validate()` rejects empty `allowed_extension_ids`; unit tests cover it. | fixed |
| F23 | Info | App | Development overrides through environment variables in release builds. Fix (partial): `BBB_WORKER_DIR` is now ignored in release builds (`cfg!(debug_assertions)` in `processing.rs`), and `BBB_LOG` clamps HTTP client tracing in release builds (`F16`). Other overrides (including `BBB_DATA_DIR`, `BBB_DEMO`, `BBB_WORKER_ENV_DIR`, `BBB_LLAMA_SERVER`, `BBB_MODELS_DIR`, `BBB_VISION_DIR`, `BBB_GITHUB_CLIENT_ID`) remain active in release builds for tests and explicit user overrides. | partially fixed |

Checks of the preliminary findings of the release plan: the settings path validation, the
external API key rule, the content security policy and the pinned `uv` download were
confirmed fixed earlier on this branch; the unpinned model downloads and the publish-token
exposure were confirmed and are covered above.

## Model revisions

Model files are pinned to one commit per repository. The commits were read from the public
Hugging Face API on 2026-11-22.

| Model | Repository | Pinned commit |
|---|---|---|
| Whisper large-v3-turbo | `dropbox-dash/faster-whisper-large-v3-turbo` | `0a363e9161cbc7ed1431c9597a8ceaf0c4f78fcf` |
| Whisper large-v3 | `Systran/faster-whisper-large-v3` | `edaa852ec7e145841d8ffdb056a99866b5f0a478` |
| Speaker diarization | `pyannote/speaker-diarization-community-1` | `3533c8cf8e369892e6b79ff1bf80f7b0286a54ee` |
| Vision (GGUF) | `Qwen/Qwen3-VL-8B-Instruct-GGUF` | `f982a07559d4a2f6c8744d840bf6fccab30eea96` |
| Default LLM (GGUF, first-run download) | `bartowski/gemma-4-12B-it-GGUF` | `2ae7d41be21ca62de00a2d320ee9cec50daa3aa6` (pin unverified against live download; see `downloads.rs` & `INSTALL.md`) |
| MTP draft (GGUF, optional, automatic) | `ggml-org/gemma-4-12B-it-GGUF` | `501d13dba70e3c02b1b12c78fd9e6b08ad413960` (file `mtp-gemma-4-12B-it-Q8_0.gguf`, 465,109,152 bytes, SHA-256 `16c90eb9f2b2891cc138f3d2b3bf11e23b2ced2aeab9a9d39d90fe446f2f0610`; downloaded by `downloads.rs`, which checks size and SHA-256; both match the Hugging Face record of the file) |

The turbo repository moved from `mobiuslabsgmbh` to `dropbox-dash`; the API redirected the old
name to the new one at lookup time, so the registry now names the new owner.

Effect on existing installations: the cache is keyed by commit, so a model that was
downloaded before the pin is downloaded again once. Changing a pin is a reviewed change:
check the repository history between the old and the new commit, then update the table.

## Threat model

Assets: recordings, transcripts and voice profiles on the user's disk; the text of files indexed into a knowledge base; the Hugging Face,
GitHub, Discord and language-model credentials; the user's Windows account.

Trust boundaries and what is assumed:

- **The user and the local machine are trusted.** Malware already running as the user can do
  anything the user can; the application does not try to defend against it. Findings that
  need such code are rated Info.
- **Cycle repositories are data that others can change.** A shared remote, a synced or shared
  folder and committed hooks are written by other people. The application treats a repository
  as untrusted: it runs `git` without its hooks and helpers, validates names and paths from
  cycle files, and does not accept network paths.
- **Model repositories are third-party.** Weights are downloaded only from the pinned
  commits, and processing runs offline afterwards.
- **The webview is not trusted with the system.** The window has no shell, file, http or
  opener plugin, a restrictive content security policy and no generated HTML; every command
  re-validates its input in Rust.
- **The worker is a separate process.** It is started without a shell, with a reduced set of
  secrets, and its output is validated against schemas. Its error text can contain meeting
  content, so logs keep only sizes and identifiers.
- **Remote language models and services are optional and explicit.** Cloud use needs a
  per-meeting confirmation naming the host; keys are stored in the Windows Credential
  Manager and are never sent over plain http to another machine.
- **The build and release pipeline** runs on tags only, creates a draft release, pins the
  bundled `uv` by checksum and installs Python packages from a lock file with hashes.

Out of scope: physical access, a compromised Windows account, and attacks on the services the
user chooses to connect.

## Post-merge additions reviewed for 1.0.0

- **Stage 7 (Discord bot & Notion export — `crates/publishers/src/discord_bot.rs`, `notion.rs`, ADR 0023):**
  Merged into `1.0.0` (ADR renumbered to `0023-discord-bot-and-notion-export.md`). The Discord bot
  is REST-only with zero privileged intents and minimal permissions (`309237746688`). Both
  clients pin their production API bases (`https://discord.com/api/v10` and official Discord
  hosts; `https://api.notion.com/v1`; loopback HTTP allowed in tests only) so tokens cannot be
  sent to other hosts, validate IDs before path interpolation, percent-encode query values, and
  register tokens with `HttpClient` for error redaction. Secrets live only in the Windows
  Credential Manager via `cred:` references; `external_refs` stores IDs and URLs only, verified
  by `no_stage7_secret_ends_up_in_db_outbox_external_refs_snapshots_repos_or_logs`. Stage 7 UI
  links are scheme-checked (`F07`).
- **GitHub OAuth device flow (`crates/app/src/github_connect.rs`, `crates/publishers/src/github/device.rs`, `ui/src/views/settings/GithubConnect.tsx`):**
  Uses only a public `client_id` (`BBB_GITHUB_CLIENT_ID`, no client secret). Requests are pinned
  to `https://github.com` and `https://api.github.com` (loopback HTTP in tests only), and the UI
  allows only `https://github.com/login/device` as the verification link. `AccessToken` and
  `DeviceCode::device_code` redact values in `Debug`; the device code stays in memory only; a
  generation counter discards tokens from cancelled or superseded attempts; the resulting token
  goes directly to Windows Credential Manager and is never returned to the UI or logged.
- **Pinned first-run downloads (`crates/app/src/downloads.rs`):**
  `DownloadPolicy::PRODUCTION` enforces `https://` on default port 443, rejects URL credentials,
  handles up to 5 redirects manually without `https://` to `http://` downgrades, and restricts
  hosts to an explicit allowlist (GitHub release hosts and Hugging Face / Xet / CDN-LFS hosts).
  Downloads stream to `<file>.part` under Local AppData (never `%TEMP%`) and verify exact byte
  size and streaming SHA-256 before atomic rename, deleting `.part` fail-closed on mismatch. ZIP
  extraction rejects path traversal, drive prefixes, NUL bytes, symlinks, and archives exceeding
  `MAX_UNPACKED_BYTES` (8 GiB). Open risk: the pinned sizes and SHA-256 hashes for `llama.cpp`
  `b12774`, `cudart`, and `gemma-4-12B-it-Q4_K_M.gguf` have not yet been verified against live
  upstream downloads (`docs/INSTALL.md`).

## Additions reviewed for 1.1.0 (project knowledge base)

Reviewed on 2026-12-23 by reading the code and its tests (`crates/knowledge`, `crates/app/src/knowledge_*.rs`, `worker/src/bbb_worker/kb`, `worker/src/bbb_worker/answer`, the Knowledge and Ask screens). The new input is the content of files and meetings, which may hold secrets and may try to instruct a model.

| Risk | Control |
|---|---|
| Indexing secrets or system data | A list of secret file and folder names wins over the file type and the owner's choice; whole drives, Windows, application data and recordings folders are refused or left out; links and junctions are not followed; files only in the cloud are not downloaded |
| Malicious or broken files | Reading in a child process with time and memory limits; size limits per type; limits on the entries, unpacked size and compression ratio of Office files; a failed file is listed and the scan goes on |
| Text leaving the computer | Summary and answers only with the managed server or a loopback external server; no `kb` process gets a Hugging Face token; the report and publishing modules do not depend on the knowledge base |
| Text in logs, command lines and temporary files | The question and the folders are only in a request file, removed after the run and at start; failures are reported as one code; SQLite keeps temporary data in memory |
| Instructions hidden in files | Passages are fenced as data, the model has no tools, answers are plain text (no HTML or links), and code, not the model, sets the trust mark |
| Removed text staying in the index | Secure delete for the tables and the word index, and the write-ahead log is emptied after removals |
| Deleting the wrong folder | Deletion works only on the project's own folder under `knowledge/`, named from a validated id (ids that differ only in case get separate folders), and does not follow links |

Limits of these controls, accepted for 1.1:

- The child process that reads files is not a security sandbox. A flaw in a parser library (PDFium, lxml) triggered by a crafted file would run with the user's rights. Index only files you would open.
- The index and summary are stored unencrypted under the user's account.
- The secret list is by name; a secret inside an ordinary document is indexed.
- A removed or excluded source is no longer quoted and the summary is removed, but its text stays in the index until the next scan.
- Resistance to instructions hidden in files was tested with a stand-in model, not measured with the real one.

Controls added after that review (#128), covered by tests and not reviewed separately:

- Exports and copies of approvals go only to local disks, never into application, Windows or recordings folders; links are not written through, and the export of another meeting is not overwritten.
- Screenshots taken during excluded passages are left out of local exports.
- The cloud confirmation names the project memory, corrections and hand edits that are sent. An explicit choice of a local model or no draft is not replaced by a project's cloud setting.
- The reader of Office files refuses a package that unpacks to more than it declares, and a source that a link has replaced since it was added is not read.
- Other projects' participant names stay out of a knowledge base, and recordings folders are left out of what questions quote.

The search model is pinned like the other models: `ibm-granite/granite-embedding-311m-multilingual-r2`, commit `44399559930365213510b1ee2eb15ded83374f0e`, an explicit file list, downloaded only from the Knowledge screen.

The GitHub OAuth client id is not part of the repository; it is supplied to a build or at run time through `BBB_GITHUB_CLIENT_ID`.

## Remaining open items

- `F19` (worker-side plain `http://` API-key guard for external endpoints, currently enforced in the Rust app).
- `F23` (remaining non-worker `BBB_*` environment overrides in release builds).
- Live-download verification of the pinned SHA-256 hashes and byte sizes in `crates/app/src/downloads.rs`.
