# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Experimental Linux build** ([ADR 0030](docs/decisions/0030-linux-support.md), [how to build it](docs/LINUX.md)): recording of the microphone, all system sound or one application through PipeWire or PulseAudio, screenshots on X11, secrets in the system keyring, the pinned Linux `llama-server`, and a Debian package (`scripts/build-deb.sh`) that the release workflow attaches to the draft release. Windows stays the only supported platform.

### Changed

- When `llama-server` exits early with all layers on the graphics card, usually because the model does not fit, it is started once more with only the part that fits. Reports and screenshot descriptions then work on smaller cards, more slowly.

### Fixed

- The worker environment ignores an inherited `PYTHONPATH` or `PYTHONHOME`.
- Reports work with Ollama as the external server. It answered every extraction request with HTTP 500, because it cannot parse `\d` in the answer schema.

## [1.1.0] - 2026-12-23

A project can now have a knowledge base built from the owner's folders and files and from approved meetings, with a summary and questions answered with their sources. A project that publishes nowhere can now approve its meetings on this computer.

### Added

- **Approve meetings without publishing.** In a project that publishes nowhere (the default project, or one whose targets are all missing, switched off or not connected), **Approve** replaces the publishing panel. Nothing is sent. The report and the transcript are frozen as for publishing, approved "done" changes are recorded, and the meeting joins the knowledge base. When the project has a **Local export folder**, a copy goes to `approved\<meeting id>` inside it, never over an existing file. Edits made later need **Approve again**. Network and mapped drives, application, Windows and recordings folders are refused for the copy.
- **Project knowledge base** ([ADR 0029](docs/decisions/0029-project-knowledge-base.md)), opened with **Knowledge** on the project screen: add folders or files, preview the scan, scan, cancel and resume, see skipped files and why, and delete the knowledge base. It reads text, Markdown, HTML and source code, CSV and TSV, PDF, Word, PowerPoint and Excel files on a local drive. The originals are only read, files that look like secrets are never read, and links are not followed. Build output folders, machine data and minified files are left out, as are the meeting copies the application wrote to its save folders. It is stored under the local application data folder and is removed with its project.
- Approved meetings and their tasks are indexed with the files of the project: meetings you published (also while the sending still waits in the Outbox) or approved with **Approve**. Transcript passages you excluded are left out.
- **Search by words and by meaning.** Words work as soon as the files are read. Meaning needs an optional search model (348 MB, Apache-2.0) downloaded from the Knowledge screen; meeting processing never depends on it.
- **Project summary** written by the report model from the files, with the file and place of every fact, plus your own corrections that a scan never overwrites. README-like files near the top of a source are read most fully; other long files are sampled. Absolute paths are cut from it, and it is not shown once text it was written from has been removed.
- **Ask**: a question about the project shows the passages found first, then an answer marked **From your project**, **General knowledge** or **Not in your files**. The mark is set by code, which checks numbers, dates, codes and names against the passages; it does not check that a passage says what the answer says about them. A question about the project as a whole also gets the README. While a recording or a job has the graphics card, Ask shows the passages found but writes no answer. Removed or excluded files are not quoted, also before the next scan. Answers and the summary use a language model on this computer only.
- **Full task descriptions.** The model writes what has to be done and how for a task, when the meeting said it. The description is shown and edited in the draft and in **Browse all items**, before and after publishing, and goes to the GitHub issue and `meeting.json` (not to the report, Discord or Notion). Changing only descriptions of a published meeting updates those issues and `meeting.json`, without a new report file or message.
- **Automatic approval of status changes by confidence.** Each proposed change shows the model's confidence; one rated 90% or higher with a quote found in the transcript arrives pre-approved. Nothing is sent before you press **Publish** or **Update published...**, whatever the publishing rule.
- **Change decisions after publishing.** Status changes of a published meeting can be approved, withdrawn and added; **Update published...** lists each action before it is carried out. Withdrawing a change that was sent reopens the issue or topic only if this application closed it and nobody acted on it since ([details](docs/CYCLES.md#changing-a-decision-after-publishing)).
- Offline phonetic glossary term correction in the worker (`worker/src/bbb_worker/terms.py`): during `merge`, the full project glossary (passed in the manifest or persisted by `asr` in `work/glossary.json`) corrects phonetically misrecognized technical terms and their Polish declensions while keeping word timestamps and segment structure valid. Nothing changes without a glossary, user edits in `work/edits.json` are never touched, every replacement (original and corrected) is recorded in `work/term_corrections.json`, and `BBB_TERM_CORRECT=off` disables it. It favours precision over recall: numbers and Polish surname endings are never changed, and short or everyday-looking words are mostly left as heard.
- Faster report writing with the default Gemma 4 12B: when a small MTP draft model (444 MB) is downloaded, the managed `llama-server` is started with it. In a benchmark on an RTX 3080 12 GB it generated text about twice as fast and used about 520 MiB more video memory. It is used only with one slot, a context of at most 16384 and at least 10,300 MiB of free video memory; otherwise, or if that start fails, the server starts as before. `BBB_LLAMA_DRAFT=off` turns it off.
- The **Neutral summary** can be edited like the classic report: edits are saved as you type, used by Copy and **Download summary (.md)**, survive reprocessing until you accept the new draft, and **Reset to generated summary** drops them.
- The draft model downloads automatically in the background for the default model, including on existing installations, on a graphics card with at least 10,300 MiB of video memory. It never blocks processing or other downloads. It can be cancelled in Settings > AI Models or in the setup, a cancel is remembered, and **Download** starts it again.

### Changed

- The processing environment is updated once, to add the libraries that read PDF and Office files. Without a network connection the previous environment stays in use and meetings are still processed; each processing step first tries the update again, which can add about half a minute to the step, until the update succeeds. The knowledge base needs the updated environment.
- **Save folders are checked.** Network and mapped drives, links and folders inside application, Windows or recordings folders no longer take exports or **Download note (.md)**; the settings say why a configured folder is refused.
- **Each meeting has its own export folder.** A second meeting of the same day goes to `<date>-2`, then `-3`. An export made by 1.0.0 is reused only when it is certainly the same meeting's.
- **Upgrading from 1.0.0** installs over the old version without running its uninstaller, so data, the autostart entry and shortcuts stay.
- The cloud confirmation also names the private project memory and the corrections and hand edits of earlier reports, which are sent with a meeting.
- On a graphics card too small for a stage's video memory budget, the stage starts when the card is mostly free instead of waiting for good.
- **Browse all items** sits at the far right of its toolbar.
- Draft model files (`mtp-*.gguf`) are never offered or accepted as a language model.
- The report header (`{participants}`) lists the people detected in the meeting instead of the project's participants: named or numbered voices with speech that was not excluded, and the owner profile for the microphone. It falls back to the project's participants when nobody is detected.
- A speaker named or renamed after publishing is an unsent change: **Update published...** adds a new report file, without a Discord message, Notion or issue change. Custom Discord templates list the detected people too.

### Fixed

- An answer from project files is written in the language of the question, not of the files.
- The processing environment uses PyAV 18.1.1; 18.1.0 was withdrawn by its authors for memory corruption.
- Choosing a language model for a meeting, or **no draft**, is no longer replaced by the model settings of its project, also on retry. **No draft** sends nothing to a remote backend.
- In an answer from project files, the names Jan and Mar are checked against the source like other names.
- The audio of a meeting is kept when a report was wanted but no language model is configured.
- **Force process** or **Schedule** on a meeting that was not queued yet no longer skips the report and deletes the audio.
- A meeting that is being recorded, processed or published cannot be deleted, and a project that would stay listed without its data is not deleted.
- Exports no longer overwrite another meeting of the same day, and screenshots of excluded passages are left out of them.
- A project set to the cloud keeps the cloud confirmation of its meetings.
- A cancelled or offline environment update that changed nothing keeps the processing environment usable.
- A settings file that cannot be understood is kept as a `.unreadable` copy instead of being replaced by defaults, and the audio is then kept.
- Assignees are named from the meeting's own project.
- The GPU is read again after the NVIDIA driver was unavailable.
- **Download note (.md)** uses the project's report template, the meeting title and the current speaker names.
- Renaming or deleting a participant, changing which voice profile is the owner and excluding a transcript passage, saving a project's participants and deleting voice data update the local Markdown export and open reports. Such an update never writes over the export of a newer meeting of the same day.
- A report that lists the project's participants no longer picks up a person of another project.
- A repeated or too long glossary term no longer cuts off the terms after it, and a broken topics file no longer drops the glossary from transcription.
- The project glossary now reaches speech recognition. Only about the first 200 characters of its terms are used, so put the most important ones first.
- A glossary term heard with "p" instead of "f" is corrected.
- The project task list shows the due date of the GitHub issue, also when an edited `meeting.json` kept an older one.
- The progress of speaker separation no longer jumps to 98% and stays there.
- A hand-edited report is saved when you leave the field and is read-only while it is being sent; a late reload no longer undoes a change on screen, and text typed before **Accept new draft** is no longer written over the new draft.

### Known limitations

- Search for a question asked in a different language than the document finds the right passage about 70% of the time.
- There is no OCR: scanned PDFs and text in images are not searchable.
- The quality of the generated project summary has not been measured.

## [1.0.0] - 2026-12-23

First stable release. It brings the projects workspace, the guided first-run setup, the Windows installer, Notion and Discord bot publishing, published-meeting updates, and the fixes and improvements from stabilization.

### Added

- Default local **Default (no context)** project (stable id `inbox`) for one-off meetings whose notes do not link to each other, created at startup when it does not exist yet, also for installations that already have projects. Existing installations with the previous default name `"Inbox"` are migrated automatically while keeping user renames. It cannot be deleted, publishes nowhere, carries no style or memory between meetings, has no "What to discuss next" section and lists only the owner's tasks.
- Projects workspace: project list, project detail view (meetings, open tasks, topics), Project Settings, and a multi-step project creation wizard.
- The project wizard can create a private GitHub repository for a new project (`POST /user/repos`, or `/orgs/{org}/repos` for an organization owner) when a GitHub token is saved: it shows what will be created (name, private, owner), asks for confirmation before any request, links the repository as the project's `origin`, and falls back to a local-only Git folder with a clear message when there is no token or GitHub refuses. Discord stays a manual optional webhook field.
- GitHub account sign-in via the OAuth device flow in Settings > Connectors (`crates/app/src/github_connect.rs`, `crates/publishers/src/github/device.rs`, `ui/src/views/settings/GithubConnect.tsx`): requests a device code, opens `https://github.com/login/device`, polls until approved, stores the token directly in the Windows Credential Manager without exposing the token or device code to the UI or logs, and supports Disconnect. Requires `BBB_GITHUB_CLIENT_ID` in the build or runtime environment; when unset, sign-in is disabled and the manual token field stays available as a fallback.
- "Open token page" links in Settings > Connectors for GitHub (listing the required fine-grained permissions: Administration, Contents, Issues), Hugging Face, and known cloud LLM providers (OpenAI, OpenRouter, Groq, Mistral, Google AI Studio), plus "How to fix" help in the project wizard.
- Media import for existing audio and video files (`ffmpeg` ingest) and local Markdown note export.
- Processing queue controls: weighted progress with granular step reporting, scheduled or deferred processing, post-stop processing prompt, pause/resume/force-run actions, and a floating tray widget.
- Global voice profiles with voice sample clip playback and enrollment from audio files, plus key slide extraction in meeting details.
- Recorder enhancements: `AudioSrv` session filtering, 12-bar live audio metering, and `SystemWakeLock` during active recordings.
- Windows installer: a per-user NSIS installer with a desktop shortcut hook that needs no administrator rights. It contains the application, the processing worker, the schemas, the license notices and a pinned `uv`; model files are never part of it. A release workflow builds it on a version tag only, packs the browser extension zip, writes `SHA256SUMS.txt` for both files and creates a draft release. The installer is not signed, so Windows SmartScreen shows a warning ([docs/INSTALL.md](docs/INSTALL.md), [ADR 0024](docs/decisions/0024-installer-signing.md), status Proposed).
- First-run setup wizard (7 steps): welcome, processing environment, speech models and Hugging Face token, `llama-server`, language model, screenshot analysis (download or skip), and a summary with a Fix button for every open item. Every step can be skipped. A readiness banner appears while something that processing needs is missing, and **Run setup again** in Settings reopens the wizard.
- Setup readiness check in the application: processing is refused up front with a stable `setup_*` code and a message that says how to fix it, instead of failing inside a job. Paths entered in the settings are checked before they are saved.
- Option to skip screenshot analysis: with **Describe screenshots** off, the vision stage is skipped and screenshots are kept but not described.
- Regression runner (`scripts/regression.ps1`) with a CPU part and an opt-in GPU part, a report with per-threshold verdicts and a go/no-go recommendation, and a ten hour end-to-end run script ([docs/REGRESSION.md](docs/REGRESSION.md)).
- Requirements traceability matrix for all 52 requirements, with a script that checks its references ([docs/TRACEABILITY.md](docs/TRACEABILITY.md)).
- Documentation: user guide, troubleshooting by error code, limitations, install guide with the clean-machine test procedure, security review, dependency audit, contributor test rules.
- `scripts/test-all.ps1` and helpers that keep every test's temporary files inside the repository and check that none are left in the system temp folder.
- Read-only dependency audit script, `deny.toml` and an audit job in CI.
- `NOTICE` completed with every dependency and downloadable model.

- Learned project report style: the report follows the layout of a project's recent approved meetings, and sections you wrote by hand are kept when the report is regenerated.
- Task assignment: tasks can be assigned to speakers, to people who are only mentioned in the meeting, and to you (the owner), without guessing when the name is unclear. Assignees outside the project participant list can be added to the project people from the draft editor.
- Continue recording: a new recording of a project can continue into its newest meeting instead of starting a new one.
- Hidden project memory and report detail level: each project keeps a local-only memory (goal, roles, terms, ongoing topics, key decisions) that is learned after approved meetings and used only as background for the model, never published or shown. **Reset project memory** in the project settings clears it. A new project setting **Report detail level** (Short, Standard, Detailed) changes the length of the report. A `cycle.yaml` that sets `report.detail_level` is rejected by older versions.
- Processing queue: **Clear all** for finished entries, finished entries expire after a week, waiting entries are numbered, and a date and time picker sets a scheduled start.
- **Refresh sources** button on the Record tab, with live polling of audio sources and safer removal of a source.
- Audio capture of whole application process trees (apps that play sound from child processes) and a system audio fallback when no application session can be captured.
- Voice profiles: an owner flag marks the profile that is you, a refined layout and a threshold gate for automatic speaker matches.
- Draft editor: working drag and drop, section limits and an automatic publish view; one tasks panel, a one-per-row meetings list and a recording briefing panel.
- Notes quality: the extraction and report prompts have an explicit relevance rule (key decisions and reasons, numbers, deadlines, people, open questions; skip digressions and trivia).
- Optional recorder and worker tuning: opt-in 100 ms microphone buffer and MMCSS registration (`BBB_MIC_TUNING`), opt-in worker batching and parallel extraction settings.
- New project wizard with three explicit choices in step 1: a new private GitHub repository, only on this computer, or an existing repository. Step 2 keeps the report language, default report mode and local Markdown auto-save; Discord and Notion are set in Project settings.
- Project settings > Integrations > GitHub has a **Project repository** section: it shows the local folder and the linked repository (or "Local only"), and offers a new private repository, another existing repository and Disconnect. Moving to another repository asks first, is refused while the project is busy, keeps the old meetings and issues in the old repository, and forgets the local ticks of the old issues.
- Tasks and "What to discuss next" without a repository: the project page also reads the local drafts of meetings that are not published yet and shows their tasks (marked "Not published yet") and topics. A task ticked before publishing stays done afterwards and gets no GitHub issue.
- Record tab: the project briefing sits in the right half, the Record button is larger, recording tips are behind a popover, sources can be ticked and unticked live, and a per-meeting **Report detail** setting (Short, Standard, Detailed) overrides the project setting.
- Voice profiles show a colour-coded recognition confidence percentage, a **Voice samples per person** limit (3, 4 or 5) that only stops profiles from growing, and a **Trim now** button with a confirmation.
- The queue button shows a small activity indicator while a job is processing.
- Editable published meetings and multi-target update flow: published meetings stay editable until an update is sent, can be updated across every target where they were published, show a short per-target summary of what will be published, preview the Discord message, and list unconnected targets.
- Cross-meeting item browsing and filtering: a **Browse all items** modal with paging, lazy meeting loading, and mark-done actions, plus a unified filter panel across meetings that splits done tasks into recent and archived.
- **No tasks** toggle on the Record tab and per meeting, transcript filtering by clicking speakers, transcript and summary export, an image lightbox, and compact status change cards that flag undecided items.

### Changed

- Global hotkeys: the defaults are now Ctrl+Alt+Shift+F9 (Record / Stop) and Ctrl+Alt+Shift+F10 (region screenshot); the old Ctrl+Alt+R / Ctrl+Alt+S defaults are migrated once, unless that would give both hotkeys the same shortcut. Both can be recorded by pressing the keys in Settings > Preferences or on the Record tab; the shortcut needs Ctrl, Alt or Super (Shift alone only with F1-F24), global hotkeys are paused while a shortcut is being recorded, and a hotkey that another application has taken is reported on the Record tab.
- Redesigned main shell with a navigation sidebar, updated Record view, and tabbed Settings (`AI Models`, `Connectors`, `When to publish`, `Preferences`, `Processing`, `Voice Profiles`; detection and browser extension settings live under `Preferences`).
- GitHub issues no longer receive a `cycle:` label.
- Updating a published meeting replaces `meeting.json` instead of leaving the earlier snapshot untouched; a file that somebody else changed is left alone, with a warning ([ADR 0028](docs/decisions/0028-replace-meeting-json-on-update.md)).
- Done tasks are archived once a later recording is processed, and manual hand edits are carried to the next meeting.
- Fluid centered layout for wide screens.
- The interface says "project" everywhere it said "cycle" (recorder panel, Preferences, speaker header, report mode help, publishing messages); the old Cycles, Cycle editor, Briefing, Publishing, Processing and report gate screens, which nothing opened any more, are removed. Every option they offered lives in Project settings, the project page and the Settings tabs.
- Missing `llama-server` and missing or incomplete models now produce messages that say what is missing and how to fix it.
- Screenshot GIFs are assembled with Pillow from a `uv` environment instead of the system Python.
- Release notes of a version are extracted from this changelog by the release workflow, and a check keeps the version numbers consistent.
- Audio after processing: the source audio of a meeting is deleted only once the whole job succeeded and the draft exists (the `audio_cleanup` stage now runs last, after `reduce`), never while a job is unfinished or failed. Transcript, draft, key screenshots and voice sample clips are kept; a media file that an import left in the meeting folder is deleted too. Paths are checked to lie inside the meeting folder, the removed file names are logged, and the cleanup can be repeated safely.
- Settings: **Keep audio after processing** (off by default, with a help popover) in Settings > Processing replaces the three-way audio retention choice. A value saved by an older version as `keepDays` is read as keep. A project can override the global setting in its project settings (use the global setting, keep, or delete).

- Publishing: "When to publish" in Preferences is a global default per target; a project follows it and overrides it only with its own rule, and can return to the global setting with one click.
- Voice profiles are global across projects: per-project badges, and renames and merges stay consistent across projects.
- Recording levels are shown in dBFS with peak hold and decay on silence; idle GPU countdowns update every second, the queue view is tidier and empty queue numeric fields are rejected.
- Mouse side buttons navigate back, and every sub-page has a back button.
- Installer hardening: NSIS version metadata, writable install-directory checks, a guarded uninstall step in update mode, an optional signing hook, `zlib` compression and no bundled WebView2 bootstrapper.
- Automatic processing starts when a recording stops, and failures are reported; a task can have several assignees and the queue runs one job at a time.
### Fixed

- Continue recording speakers: appended recording parts now match their diarized speakers against the speaker centroids from earlier parts of the same meeting (persisted in `work/diarize/speaker_centroids.json`), reusing existing speaker IDs, `"Speaker N"` labels, voice profile matches, and manual assignments across both the transcript and the Speakers tab; only unmatched voices create new speaker entries.
- Continue recording speakers, review fixes: a corrupt or unknown `speaker_centroids.json` no longer aborts speaker identification, aliases are read only from that file, manual naming and merges survive re-processing and are never overridden by an automatic alias onto a different person, ambiguous matches (less than 0.10 ahead of the runner-up) stay separate, and a stale centroid file is replaced on every run.
- New Project wizard: "Create & auto-setup new repository" now creates the private GitHub repository by default (through the existing confirm step, exactly one creation), and without a saved token the local project is still created with a visible notice that GitHub is not connected and how to add the repository later.
- First-run model downloads and scanning: extended the HTTPS download host allowlist to current Hugging Face CDN subdomains (`*.cdn.hf.co`, `*.cdn.huggingface.co`) with strict dot-boundary and per-hop redirect validation, expanded "Find model files" to scan Hugging Face snapshot folders (`hub/models--*/snapshots/*`), the app's own downloads/models folders (prioritized so previously downloaded models are always found), and user `Models`/`Downloads`/`Documents` folders with depth, time, count, and local-drive bounds, and aligned the step 5 language model text and `docs/INSTALL.md` (7 wizard steps) with the actual behaviour.
- Meeting detection: answering "Not now" now applies only to the current call and resets after a short microphone-inactive debounce (5 s) or when the process ID changes, so disconnecting and starting a new call shortly after prompts again while still avoiding duplicate prompts and audio flaps within the same call.
- Moved speaker naming instructions out of task rules and compacted the speaker line in the extraction prompt.
- Guarded local note export against path traversal, fixed voice clip cleanup, `cycleId` handling, and vision settings persistence.
- Fixed the NSIS installer desktop shortcut hook to target the installed executable and use an ASCII publisher name.
- Windows NSIS installer: removed the unconditional `CreateShortcut` call in `crates/app/nsis/hooks.nsh` so unticking "Create a desktop shortcut" on the finish page (default ticked) is honoured (no shortcut is created on fresh install and any existing shortcut is removed on update/reinstall), silent installs (`/S`) keep and update the desktop shortcut only if one already existed, and the uninstaller deletes `"$DESKTOP\${PRODUCTNAME}.lnk"` under the matching `SetShellVarContext`.
- Worker environment setup and rebuild: builds only from `uv`-managed Python, guards rebuilds against running processes, keeps the app usable while updating, hardens interpreter download handling, and reports named stages and percent progress during installation.
- Managed `llama-server` is named after the app and stops child processes when closed; worker steps have an idle watchdog and pyannote telemetry is disabled.
- Automatic model search cancels on user choice, covers LM Studio locations, and scans deep folders for downloaded language models.
- Speaker names propagate across drafts, tasks, summaries, and exports; unrelated voice profiles are excluded from report participants; group and placeholder assignees are cleaned up; neutral note export keeps doubtful subjects and companions intact and avoids repeating the team.
- Reprocessing from a saved transcript uses a single shared confirmation dialog; **Continue recording** is hidden after publishing; status decision tags are dropped and undecided status questions are skipped once a meeting is published.
- GitHub issue reads retry on failure and explain failed refreshes plainly; repository visibility probes and git/disk work run outside the UI thread and store lock; UI repaint and re-render storms were reduced.
- Modals render in the document body with a close button and wrapping titles; status change cards lay out side by side; the item browser and the report pane no longer share state.
- Discord update messages list the real changes.
- Fixed the NSIS writable-folder check (`crates/app/nsis/hooks.nsh`) by placing `/SD IDOK` after the `MessageBox` text (so `makensis` accepts the hook) and using a literal product name before `PRODUCTNAME` is defined.
- Target gating for unconfigured publishing targets: targets without configuration (no GitHub remote or linked repository, no stored Discord webhook secret or bot channel, no Notion database) plan no operations and never lock a draft, so local-only projects stay editable. Only sent or running operations lock a draft; stale unsent local commits are cancelled at startup (releasing dependent operations), and a historical local-only commit is superseded only when a newly linked remote plans a commit.
- The Connectors and Voice Profiles tabs now take part in the unsaved-changes prompt: a token or API key typed but not stored, an edited LLM host or model, an un-enrolled voice entry or a pending rename asks to save or discard before you leave the tab or Settings, and each field says whether it saves immediately (Store, Enroll) or is still unsaved.
- Publishing sends only the draft's key screenshots to GitHub and Discord when the draft has any (excluded passages still win); without key screenshots nothing changes.
- Import, voice enrollment, project folders and "Download note (.md)" use the native file, folder and Save as dialogs (`tauri-plugin-dialog`, only `dialog:allow-open` and `dialog:allow-save` for the main window); the browser file input that never gave a full path is gone, so an import no longer fails on a bare file name.
- Region screenshot (Ctrl+Alt+S) showed a black screen over every monitor. The desktop was captured correctly; the cause was in the display path. The content security policy did not allow the page to reach the IPC protocol, so Tauri fell back to the postMessage interface, which returns binary results as an array of numbers; the overlay built its image from that array as if it were bytes, the PNG could not be decoded and the black page background was all that was left. The policy now allows the IPC protocol, binary results are converted correctly in both modes, and the frozen desktop is encoded with fast compression off the main thread.
- The overlay no longer stays as a black sheet when something goes wrong: a capture that is all black, cannot be decoded or does not arrive within 20 seconds is reported in a message and the overlay closes itself. Escape, a click and a right click close it in every state.
- The overlay window is read back after it is placed over the monitors and placed again when the system changed its position or size.
- The regression report keeps the step summary of partial runs and removes its scratch files.

- Voice sample clips play in the interface (the content security policy allows `blob:` media).
- Task owners outside the participant list are kept when briefings are merged, resolved names get a higher certainty, and speaker labels with underscores are rejected.
- Publishing: upstream tracking, pushing to an attached repository, closing issues in sync, topic layout and the Discord report.
- A project cannot be deleted while a recording of that project is running ("Stop the recording first"); other projects delete normally.
- Dialogs, popovers, window scaling, the setup wizard and the settings layout were polished; external links open in the default browser.
- Model downloads from the Hugging Face content delivery hosts work again, and **Find model files** scans the usual model folders.
- Automatic project setup creates the repository by default (after the confirmation step) and says so when no GitHub account is connected.
- Declining the recording prompt applies only to the current call; a second call asks again.
- Tasks with several assignees or an assignee outside the project people are kept and named correctly in drafts, Notion and GitHub issues.
- The same speakers are recognized after **Continue recording**, and manual speaker decisions are carried over.
- **Force process** interrupts the running stage and resumes afterwards; media import runs off the interface with percent, time left and cancel, and a half-built import is swept after a crash.
### Security

- Model downloads are pinned to one commit per repository, and the turbo Whisper model uses its new repository owner. Models downloaded by earlier versions are downloaded once more.
- The application runs `git` without the repository's hooks, filesystem monitor and `ext::` remotes.
- Repository folders and the recordings folder must be absolute paths on a local drive; a stored `llama-server` or `uv` path that fails the check is no longer started.
- An external API key is never sent over plain `http` to another machine.
- Failed stages are logged by stage and message length only; worker schema messages no longer quote model output.
- CI and release checkouts do not keep the workflow token, and the release workflow has no default permissions.
- Updated `url` (RUSTSEC-2026-0592) and `typescript-eslint` (minimatch advisory). Remaining advisories and why they are accepted (including `pillow 13.0.0` GHSA-rr9w-vmjp-9cg9 / CVE-2026-137940, where `ImageMath` is never imported) are listed in [docs/DEPENDENCY-AUDIT.md](docs/DEPENDENCY-AUDIT.md).
- Added [docs/SECURITY-REVIEW.md](docs/SECURITY-REVIEW.md).

### Known limitations

- The installer is unsigned. Windows SmartScreen and Windows Defender may show a warning. The clean-machine installation test has not been done, and Windows 11 has not been tested.
- Term recall (about 35%) and speaker separation error (about 29%) on synthetic meetings miss their targets; treat speaker labels as suggestions.
- The microphone track of a USB microphone showed discontinuity flags in a 10 hour test although the audio was continuous.
- The first setup downloads several GB (a processing environment of about 7.4 GB plus models).
- Quality was measured on synthetic meetings only. The full list is in [docs/LIMITATIONS.md](docs/LIMITATIONS.md).

### Stage 7

Notion task export and REST-only Discord bot publishing. Everything in Stage 7 is tested against fake servers (`FakeNotion`, `FakeDiscordBot`, fake GitHub, local bare Git repositories) and the UI mock backend only; real-service checks are provided as `#[ignore]`d release checks (`crates/app/src/release_check/integrations.rs`) and have not been run against live Notion or Discord servers yet.

#### Added

- Generic task export contract (`crates/publishers/src/export.rs`: `TaskKey` `bbb:v1:<cycle>:<meeting>:<item>`, `TaskRecord`, `Assignee`, `TaskExporter`, `UpsertOutcome`) so Notion and future task trackers share one idempotent export model.
- Notion task exporter (`crates/publishers/src/notion.rs`): REST client (`Notion-Version: 2026-03-11`), database and data-source inspection, automatic property mapping suggestion and validation across `title`, `key` (`rich_text`), `assignee` (`rich_text`, `select`, `multi_select`), `due` (`date`), `status` (`status`, `select`) with `status_value`, `meeting` (`url`, `rich_text`) and `cycle` (`select`, `rich_text`), and idempotent page upsert that checks `external_refs` first, falls back to querying by the `key` property, assigns `status` only when creating a new page so manual status updates in Notion are preserved, and leaves trashed pages (`in_trash: true`) untouched.
- Discord bot publisher (`crates/publishers/src/discord_bot.rs`): REST-only bot client (no Gateway WebSocket connection and zero privileged intents required), OAuth2 invite URL builder with minimal permissions bitmask `309237746688` (`VIEW_CHANNEL`, `SEND_MESSAGES`, `ATTACH_FILES`, `READ_MESSAGE_HISTORY`, `CREATE_PUBLIC_THREADS`, `SEND_MESSAGES_IN_THREADS`), channel and permission inspection, server member prefix search (`GET /guilds/{id}/members/search`) and role listing (`GET /guilds/{id}/roles`), deterministic message nonces (`enforce_nonce: true`) so retries do not duplicate posts, optional public thread per meeting under the summary message for issue links and screenshots, and in-place summary editing plus a thread reply when a correction is published (`edit_on_correction`).
- Cycle configuration (`cycle.yaml`, `schemas/cycle.schema.json`): `targets.discord.bot` (`token`, `guild`, `channel`, `thread`, `edit_on_correction`, mutually exclusive with `targets.discord.webhook`) and `targets.notion` (`token`, `database`, `data_source`, `publish`, `properties`).
- Database schema version 8 (`crates/store`): outbox rebuild migration from schema version 7 to 8 adding target `notion` and operation kinds `export_notion` and `edit_discord`, plus the `external_refs` table recording external identifiers per meeting (`notion` task page ids and `discord` bot post channel, thread and message ids).
- Secret management and IPC commands (`crates/app`): discovery, shape validation and safe masking of `discord-bot` (`bot <first4>...`) and `notion` (`ntn_...<last4>`) secrets in the `target:` namespace of the Windows Credential Manager; commands `test_notion_access`, `notion_schema`, `set_notion_mapping`, `test_discord_bot`, `search_discord_members`, `list_discord_roles`, `set_participant_discord` and `reexport_notion`; `set_target_rule` extended to `notion`.
- UI bindings, screens, and mock backend (`ui/`): IPC types, Tauri bindings, mock backend support (`ui/src/ipc/mock-integrations.ts`, `ui/src/ipc/mock-publish.ts`), and the Notion and Discord bot configuration screens are in the build under Project settings > Integrations and Settings > Connectors.
- ADR 0023 (`docs/decisions/0023-discord-bot-and-notion-export.md`), Stage 7 documentation in `docs/ARCHITECTURE.md`, `docs/CYCLES.md` and `docs/TESTING.md`, in-process `FakeNotion` and `FakeDiscordBot` test servers, and `#[ignore]`d release checks in `crates/app/src/release_check/integrations.rs`.

## [0.7.0] - 2026-11-23

### Stage 6 (convenience)

Briefing, call detection, a Chrome extension for browser tabs and the whole-browser fallback. Tested on the mock backend, on recorded session traces, over real loopback sockets and in a scripted Chrome; not yet run on real calls.

#### Added

- Bridge (`crates/bridge`): a WebSocket server on `127.0.0.1` for the Chrome extension, protocol version 2 (JSON control messages and binary audio frames on one connection, schema `schemas/bridge-message.schema.json`, fixtures shared with the extension tests). Pairing with a one-time 8-character code valid for 5 minutes, a 32-byte secret per paired browser (only its SHA-256 is kept), checks of the peer, `Host` and `Origin`, size limits, a heartbeat and a resume after a lost connection. `examples/test_receiver` runs the bridge alone. ADR 0020.
- Browser tabs as tracks: a tab is a pushed track placed by sample count; missing frames become silence journaled as `stream_gap`, and the sender clock feeds drift correction. A closed tab ends only its own track. Tabs the application did not take stay on offer and join a recording that starts later.
- Chrome extension (`extension/`, Manifest V3, TypeScript, plain `tsc`): captures a tab with `tabCapture` in an offscreen document, keeps the tab audible, streams 16 kHz mono audio to the application, reconnects with a backoff and a 30 second buffer, survives a stopped service worker, and reports Google Meet calls with the site name only. Permissions: `tabCapture`, `offscreen`, `activeTab`, `storage`, `tabGroups` and `meet.google.com`; no `tabs` or `history`. Shortcut Alt+Shift+R.
- Guided capture of tab groups: the popup lists the tabs of the group with their status (captured, waiting for a click, not audible, failed) and a Next tab button; a tab added later waits and shows a badge. The group status is also shown in Settings, Browser extension.
- Extension packaging: `npm run pack` writes `target/extension/blah-blah-bot-extension-<version>.zip` without the test hook; the extension is installed unpacked from the release zip in developer mode ([docs/guides/extension.md](docs/guides/extension.md), ADR 0021) and has a fixed id derived from its manifest key.
- Settings, Browser extension: pairing code, connection and group status, unpair, switching the bridge off.
- Meeting detection: Discord, Teams, Zoom and Slack (the list is a setting) are recognized by a microphone session that stays open for the sustain time of the chosen sensitivity (low, balanced, high; default balanced); a session is tied to its application through the parent chain of its process (the new Teams plays from a webview child). One prompt per call with Record, Not now and Never for the application, no prompt while the application is recorded, browsers excluded from the audio rule, Meet reported by the extension through the same rules. Nothing is recorded to detect a call. ADR 0022.
- Detection tools: `record_session_trace` records the audio sessions of a machine (enumeration only, no audio) and anonymizes the trace; `score_detection` replays the committed traces for each sensitivity.
- Settings, Detection: on and off, sensitivity, watched programs, opt-out and its undo.
- Source picker grouped as Microphone, Applications and Browser; captured tabs (`Tab: <title> (<host>)`, grouped as they are in Chrome) and `Chrome (whole browser)` as the fallback with the reason it is offered; a warning when a tab and the whole browser are both chosen; a tab captured during a recording joins it. Only the site name of a tab is stored with a recording.
- Briefing screen (`?page=briefing`, opened from the cycle list and from the report mode gate): open tasks by person with overdue marks, tasks without an owner, open topics, finished tasks kept apart, "state as of" when the repository cannot be updated. The data comes through a `BriefingSource` trait, so the source can be replaced.
- Briefing from the issues of Stage 5: `PublishingSource` is the default source and lists open and done tasks from the issues read back from GitHub (a meeting task that became an issue is shown once, topics still from the cycle files); `get_briefing` with `refresh` also reads the issues again and, when the network fails, shows the cached state with its date and the reason. A repository that is not on GitHub or whose issues were never read uses the cycle files as before.
- Tests under `target/` only (`test_tmp::TestDir` under `target/test-tmp`, `target/e2e-tmp`); scripted Chrome tests for the extension; a mock end-to-end test of the briefing, a detected call, a recording with a tab and the process prompt.

#### Measured

- Continuity of a synthetic tone through the extension, the bridge and the recorder, **2 minute run** (the 30 minute run is open): 5,978 frames, none lost, longest gap 46.3 ms (limit 100 ms). Raw data: `benchmarks/results/stage6-tab-30min-synthetic.json`.
- Detection replayed over 11 session traces (one real idle trace of 4 minutes, ten made by hand), per sensitivity (`stage6-detection-*.json`). Balanced: 6 of 6 labelled calls prompted once after 8 to 10 s, no false prompt on the real idle trace, 1 on a synthetic non-call trace (a 12 s microphone test). Low: 5 of 6, after 20 s. High: 6 of 6 after 3 s, 2 false prompts on synthetic non-call traces.

#### Known issues

- A real tab was not recorded for 30 minutes, and Chrome's capture of a real tab and the keyboard shortcut are not covered by automated tests.
- False prompts over a working day, real Discord, Teams and Meet calls and Windows 11 are not measured; the hand-made traces hold assumptions about how those applications use the microphone.
- The default sensitivity (`balanced`, ADR 0022) and unpacked extension distribution (ADR 0021) are Accepted, though the preset numbers have not yet been tuned against a real working-day trace.
- Only Chrome is supported. The extension is installed in developer mode, so Chrome shows a warning and may switch it off after an update; there is no automatic update.
- A call in a browser other than Meet, and a call in an application that closes its microphone while muted, are not detected. A short microphone test in a watched application can raise a prompt.

## [0.6.0] - 2026-11-22

### Fixed

- The first `extract` of any meeting that belongs to a cycle could hang forever in the state running without starting a worker (v0.5.0): the queue reported progress while it held the database lock and the application callback locked it again. Progress is now reported after the lock is released, a panic in the queue marks the stage as failed with a fixed message, the queue driver can be restarted after a panic, and the panic hook logs the location only. A regression test covers it.
- The built-in short Discord message printed an empty `Tasks` heading for a meeting without tasks (the link under it counted as content). A heading followed only by placeholders that came out empty is now removed in every template and variant, so neither the short message nor the report shows an empty section.
- A speaker the user named in the Voices screen was called "participant" ("uczestnik") in the summary. The extraction prompt now lists the speakers of each window as named, unnamed or the person who recorded the meeting, tells the model to call named people by their names and to keep generic labels such as `Speaker 2`, and the summary prompt gets the same names; quotes verify against the same lines as before. A name given after the draft was written applies to the next run of `extract`, not to the existing draft.
- Region screenshot (Ctrl+Alt+S) showed a black screen over every monitor. The desktop was captured correctly; the cause was in the display path. The content security policy did not allow the page to reach the IPC protocol, so Tauri fell back to the postMessage interface, which returns binary results as an array of numbers; the overlay built its image from that array as if it were bytes, the PNG could not be decoded and the black page background was all that was left. The policy now allows the IPC protocol, binary results are converted correctly in both modes, and the frozen desktop is encoded with fast compression off the main thread. The overlay window now stays hidden until its page has decoded the frozen desktop, so the live desktop remains on screen until then, and it closes before the region is cropped and saved, which happen off the window thread. A capture that is all black, cannot be decoded or does not arrive within 20 seconds is reported in a message and the overlay closes itself (Escape and a click close it in every state), and the window is placed again when the system moved or resized it.

### Stage 5

Publishing. Tested against fake servers and local Git repositories, and run once against a real test repository and a real test Discord webhook, including a publish from the application window.

#### Added

- Publishing to the cycle repository: the report, the transcript with a time anchor per line, the meeting data and the screenshots are committed as new files under `<path>/<ID>/<date>` (`meetings` unless `targets.github.path` says otherwise; a suffix `-2`, `-3` for a second meeting on a date) and pushed. The commit is built from the remote's tip with Git plumbing and a temporary index, so the working copy is never touched; a push refused because of a concurrent commit is built again on the new tip, up to three times per run. `topics.yaml` is merged per topic (last write wins, overridden remote versions are recorded).
- GitHub issues: one per task with the label `cycle:<id>`, the assignee from the participant's GitHub login, the due date, a link to the report and to the transcript passage, the quote and a hidden marker that keeps a retry from creating a duplicate. The due date goes into the organization issue field "Target date" when there is one, otherwise a `Due:` line in the body.
- Status proposals: `extract` returns `status_changes` and `reduce` turns them into `status_proposals` of the draft, which you approve, reject or comment on. An approved proposal closes or reopens the issue with a comment (or changes the topic in `topics.yaml`). Nothing is approved automatically.
- Issue state is read before the briefing and on a manual pull (all states, with the links of issues to items): an item whose issue was closed counts as done, an item with an open issue carries its number in the context.
- Discord webhook publisher: per-target template (a built-in short one by default) and `{report_link}`, mentions of participants' Discord users and roles with an explicit `allowed_mentions` on every message, `@everyone` and `@here` neutralized, the built-in message kept to one message of 2000 characters that ends with the link to the full report (a template of your own is split instead), screenshots in batches of at most 10 files and 8 MiB, rate limits honoured, a retry resumes after the messages already sent.
- Rules per target (`auto`, `on-approval`, `off`) and an outbox in the local database (schema version 5, with a migration): operations are retried with a backoff or the wait a service names, survive a restart, are idempotent, pause per target when a host is unreachable, and can be retried or cancelled by the user. A frozen snapshot is what gets published, and the draft of a meeting with queued or finished operations is read-only.
- Public-repository warning: a repository that is public, or whose visibility cannot be read, needs a confirmation once per repository, checked when the plan is built, when publishing starts and before each operation reaches the repository.
- Secrets for publishing: a GitHub token per API host and the Discord webhooks that cycle files refer to as `cred:` references, stored in the Windows Credential Manager in a namespace of their own, validated when saved, never returned to the interface and scrubbed from every stored or logged error.
- `targets.github.issues` in `cycle.yaml` (default `true`); optional `status_proposals` in `meeting.json`, `previous_items[].issue` in the context and `status_changes` in the extraction answer (schema versions unchanged).
- Publishing screens: status changes with approve, reject and comment in the draft editor, the publishing panel (rules per target, what will happen, outbox with retry and cancel, `topics.yaml` differences, the public-repository dialog), previews of the report as GitHub and of the summary as Discord show them, and the token and webhook setup in the settings. Screenshots and a GIF of them were taken on the mock backend with fake services.
- The rule of each target is chosen explicitly, with a switch (Off, On approval, Automatic) that explains what each position does: in the cycle editor where the GitHub or Discord target is switched on (it shows and saves On approval until another is picked), in the publishing panel and in the settings; it writes `targets.<name>.publish` only (`set_target_rule`), and the interface says that status changes are never written back automatically. The public-repository check holds under every rule.
- `targets.github.path` places the meeting folder in the repository (validated: relative, no `..`, no drive letter, no `.git`).
- The publishing panel shows `topics.yaml` before and after per topic before publishing, with a fallback to topic names when it cannot compare.
- Corrections to a published meeting. The draft stays locked after publishing, and what changes afterwards is written as a correction: a text, a date and an optional item or issue, kept in `work/corrections.json` (new `schemas/corrections.schema.json`). **Add correction** in the draft editor writes it; **Publish** (or the Automatic rule) adds a new file `corrections.md`, `corrections-2.md`, ... to the meeting's folder in the repository, never changing an existing one, and, for a note about an item or an issue, a comment on that issue, once. It goes through the same outbox, rules and public-repository check as the meeting (database schema version 6, with a migration: two more kinds of outbox operation). Later meetings are given the corrections: an optional `corrections` list in the cycle context, read from the repository files and the local notes, shown by the extraction prompt only when there are some. Commands `list_corrections`, `add_correction`, `publish_corrections` and `delete_correction`.
- ADR 0018 (publishing) and ADR 0019 (default publish rule per target, explicit choice and corrections, accepted); documentation of the publishing setup in the README and of the publishing rules in `docs/CYCLES.md`.
- Tests: the Git side against local bare remotes, the outbox state machine, the publish plan and rules, both publishers against stateful fake GitHub and Discord servers with fault injection, a whole-loop test and resilience tests (no network and recovery, rejected push, lost answers without duplicates, rate limits, a crash while an operation runs, no secret in any file, log or the database), worker tests for status proposals, and release checks for a real test repository and webhook that are ignored by default.

#### Changed

- The extraction answer must contain `status_changes` (possibly empty); answers without it are retried. Existing `windows.json` files still reduce.
- Open issues are read through the new HTTP layer (no redirects, redaction) and, with a token, also from private repositories.
- Publishing commits only the meeting folder and `topics.yaml`; edits of `cycle.yaml` and templates stay in the working tree.
- An issue whose assignee GitHub refuses with 422 (a login that does not exist) is made without the assignee instead of failing; the outcome says that the assignee was dropped.
- After a push, the clone catches up when its `topics.yaml` was never committed (a cycle created in the clone) or lacks the topics the meeting added; before, the branch stayed behind and the next briefing did not see the meeting.

#### Known issues

- The whole flow was checked once against a private test repository and a test Discord webhook (`full_loop_demo_meeting`, `docs/TESTING.md`): the commit, the issues with assignee, due date and marker, an issue closed by a status change, the post, a correction to the published meeting (a new file in its folder and a comment on its issue) and the next briefing. A public repository, GitHub Enterprise and the rest of this list were not.
- Still unverified: the organization issue field "Target date", the Discord upload limits for webhooks (a conservative 8 MiB per message is used), whether GitHub scrolls to the transcript anchors and the quality of status proposals from a real model.
- A meeting cannot be published twice or edited after publishing; what changes afterwards is a correction, which is a new file and a comment, never a rewrite. A Discord message can be posted twice when a request times out after Discord stored it.
- The Discord bot and Notion publishers are not part of this stage.

## [0.5.0] - 2026-11-16

### Added

- Cycles: a cycle repository (a Git clone or a local repository) with `cycle.yaml`, `topics.yaml` and Markdown templates, validated against versioned schemas. The `cycle-store` crate parses, validates and writes the files, runs the `git` command line, keeps the pull state and an issue cache inside `.git`, and works offline with a visible "state as of" date.
- Cycle screens: list of repositories and cycles, add a repository by address or folder, create a cycle, edit participants, glossary, report defaults and targets, and a template editor with placeholder validation. Participants belong to a cycle, and voice profiles are kept per participant of a cycle.
- Report mode gate before recording: cycle, mode, template or meeting type, and report language; a recording cannot start without a cycle and a mode.
- Four report modes (`fixed`, `template`, `auto`, `by-type`) rendered by deterministic templates from the same extracted items, so the mode can be changed after recording while the draft is not published.
- Pipeline stages `extract` and `reduce`: windows of 15 minutes, items validated against `schemas/extraction.schema.json`, quote verification against the transcript, deduplication across windows, links to open topics and issues, hierarchical summary and proposed sections. Result: `work/draft.json` (`schemas/meeting.schema.json`).
- Context for the extraction (`work/context.json`) built from the cycle, its open topics, cached open issues and the items of previous meetings; a named transcript with participant names.
- Draft editor: edit items, assignees and due dates, add and delete items, rename, add and reorder sections, move items between sections, and open the source of an item (quote, time, jump to the transcript). A new draft is kept aside when the existing one has edits.
- Output language `auto`, `pl` or `en` per cycle and per meeting.
- Language model backends: managed `llama-server`, external OpenAI-compatible server and a cloud endpoint chosen per meeting. The cloud needs a confirmation that states the endpoint host and the amount of text, and is refused by the supervisor, the runner and the worker without it. Keys stay in the Windows Credential Manager.
- Schema version 4 of the local database, with a migration of existing data.
- ADR 0017; tests for cycle files, templates and rendering, the context builder, draft operations, the new stages with a fake worker, contracts on shared fixtures, the worker steps against a mock server, the new screens on the mock backend; a test with real models for meetings of a cycle through all nine stages; the benchmark script `bbb_bench.proto.stage4_extraction`.

### Measured

- Extraction on ten synthetic meetings with the production steps (`benchmarks/results/stage4-extraction-*.json`). Gemma 4 12B Q4_K_M: schema validity 100%, task recall 86.0%, task precision 89.3%, assignee accuracy 92.8%, due-date accuracy 92.2%, quote validity 100%, 41.3 s per 1,000 words, peak VRAM 8,867 MiB above baseline; all extraction thresholds met. Qwen3 14B Q4_K_M: recall 71.7%, precision 94.1%, assignee 65.5%, due date 60.2%, quote validity 99.4%, 46.3 s per 1,000 words, 11,129 MiB; recall, assignee and due-date accuracy below the thresholds.
- The first run with an earlier prompt gave task recall of 58.6% (Gemma 4 12B) and 58.4% (Qwen3 14B); the final prompt asks for the task text as an infinitive phrase and takes weekday dates from the calendar.
- 10 hour transcript (repeated synthetic meetings, so time and memory only): 43 windows, none skipped, extraction and reduce 51.4 minutes (21.4% of the 4 hour budget), peak VRAM 9,217 MiB above baseline, valid draft with 1,431 items. With the Stage 0 transcription and diarization times the estimate for the whole pipeline is about 86 minutes.
- All four report modes produce a valid draft on one meeting with both models.

### Changed

- A window whose answer is cut off by the token limit is split in two (at most two levels) instead of being asked again.
- Meetings of a cycle use the participants of the cycle instead of the local participant list of the previous version; a meeting without a cycle still uses the local list.
- `targets.<name>.publish` accepts a third value, `off`.

### Known issues

- The cloud backend is tested only against a mock server.
- Open issues are read from a cache. Fetching them from GitHub needs a token, and the application has no setting for one yet, so the cache stays empty unless it is filled otherwise.
- Cycle files edited in the application are not committed or pushed until the publishing stage.
- Extraction quality in Polish depends on the model and was measured on synthetic transcripts only; per-meeting task recall of Gemma 4 12B is 43.5% to 100% in Polish and mixed meetings.
- In mixed-language meetings the task text is written in the report language, so English tasks are translated.
- Qwen3 14B misses the extraction thresholds (task recall, assignee and due-date accuracy) on this set; Gemma 4 12B stays the default.
- The new screens are tested on the mock backend; an end-to-end test in the real application is not part of this release.

## [0.4.0] - 2026-11-15

### Added

- Speaker recognition: every detected voice gets an embedding that is compared with the known voice profiles. A strong, clearly leading match names the voice automatically, a weaker one is only suggested, and everything else stays unknown. A participant is never assigned to two voices of one meeting automatically.
- Sample clips: up to three short, isolated and voiced clips per detected voice, cut before the full audio is deleted, so a voice can be named by listening.
- Speaker labeling screen: play clips, name a voice after an existing or a new participant, accept or reject a suggestion, skip a voice, merge voices that are the same person, and confirm all automatic matches in one click. Names appear in the transcript.
- Voice profiles per participant that learn only from confirmed labels, with a participant list, reset of a voice, deleting a participant and deleting all voice data (profiles, stored embeddings, clips). Nothing biometric leaves the machine.
- Clip retention: clips are deleted once every voice of the meeting is decided, after 30 days at the latest, and with the meeting.
- Settings for the matching thresholds (0.75 automatic, 0.60 suggestion, 0.10 margin) and the clip limit.
- Pipeline stages `speaker_id` and `clips`; the full audio is deleted only after the clips are cut. Jobs from the previous version get the new stages when they are next processed.
- ADR 0016; tests for similarity and thresholds, profile updates, clip selection, naming and retention; a test with the real models that enrolls voices from one meeting and recognizes them in the next; a series test over seven synthetic meetings.
- Measurements: on synthetic meetings 100% of enrolled speech was named correctly and none of 16 new voices was named automatically (targets 90% and 2%).

### Known issues

- Recognition was measured on synthetic voices only. With band-limited, noisy audio some different voices come close to the same-voice range, so real recordings need the confirmation step and may need other thresholds.
- Rejecting a suggestion only clears it on the screen; it returns after reloading.
- A minimal local participant list is used until cycles arrive in the next stage.

### Changed

- Full audio is now deleted after successful processing by default (it can still be kept, or kept for a number of days). Deletion still happens only after every stage that reads the audio succeeded.

## [0.3.0] - 2026-11-15

### Added

- Processing queue: one job per meeting with resumable stages (transcription, speaker separation, merge, audio cleanup, screenshot description), stored in the local database. Jobs start on request, run one stage at a time, continue after a crash and wait for an explicit retry after a failure.
- GPU guard on NVML readings: a stage starts only when the GPU stayed below a utilization limit for a configurable time and enough memory is free; the queue shows the reason for waiting.
- Python worker (`worker/`) created with `uv` on first use: transcription with Whisper large-v3-turbo and word timestamps, diarization with pyannote community-1, merge of tracks into one transcript, and description of screenshots with Qwen3-VL through a managed `llama-server`. Models are downloaded with progress and read from the local cache afterwards, so processing works offline.
- Versioned schemas for the job manifest, the transcript and the screenshot descriptions (`schemas/`), checked from Python and from Rust.
- Queue screen, transcript viewer and editor (correct a passage, exclude a passage, screenshots with descriptions), a process prompt after recording and processing settings (retention, GPU thresholds, tool paths, Hugging Face token, model downloads).
- Audio retention: full audio is deleted only after every audio-dependent stage succeeded; keeping it was the default in this release (changed afterwards, see Unreleased).
- Hugging Face token in the Windows Credential Manager.
- Tests: state machine, GPU guard on a recorded NVML trace, retention, merge and schema contracts in CI; pipeline tests with the real models (end to end, worker killed in each stage, no network, GPU held by another process); end-to-end test of the real application from recording to an excluded passage.
- ADR 0015 on the processing pipeline; `NOTICE` extended.
- Stage 2 measurements: a 2 hour recording is processed in 6.1 minutes with a peak of 8.5 GB of VRAM.

### Known issues

- Transcription quality and speaker separation were measured on synthetic recordings only.
- Stage 1 open items remain: microphone buffer flags in the 10 hour run, Windows 11, real Teams and Discord calls, multi-monitor setups with different scaling.

## [0.2.0] - 2026-11-15

### Added

- Tray application (Tauri 2) with a recorder widget and a main window: Record and Stop, source picker for the microphone and applications, adding and removing sources while recording, and a local meeting list.
- Recorder crate: session clock, segmented 16 kHz mono PCM tracks, append-only session journal, drift correction, and recovery of a meeting from its journal after a crash.
- Region screenshot overlay with a global hotkey; screenshots are saved with their offset on the session clock.
- Local SQLite store with migrations for meetings, tracks, segments and screenshots.
- Settings for the recordings folder and hotkeys, with validation of hotkeys that are already taken.
- Responsive interface in a cyberpunk style with reduced-motion support.
- Demo mode with a fictional cycle, a reproducible screenshot script and a record-flow GIF.
- Tests: unit and integration tests with generated tones (including a killed process), Playwright flows on a mock backend, and end-to-end tests that drive the real application through its WebView.
- Soak example that measures CPU, memory and lost buffers with the real audio backend.
- ADR 0014 on recorder control, IPC conventions and region screenshots.
- Stage 1 measurements: a 10 hour recording used 0.017% of total CPU and 10.1 MB of memory, with continuous tracks (ADR 0002).

### Known issues

- In the 10 hour recording the microphone track carried 194 data discontinuity flags from the audio engine (about one every 3 minutes) although no audio was found missing; the zero-drop target is not met for the microphone and the cause is not established. The application tracks had none.
- Windows 11, real Teams and Discord calls, and multi-monitor setups with different display scaling are not tested yet.

## [0.1.0] - 2026-11-14

### Added

- Architecture overview, roadmap to 1.0, testing strategy, risk register and architecture decision records.
- Measurement harness in `benchmarks/`: metrics for word error rate, diarization error rate and task extraction, a generator of scripted test meetings with planted tasks, and a unit-tested scoring code.
- Prototype of per-application audio capture on Windows (WASAPI process loopback) with clock drift correction.
- Prototypes and measurements for speech recognition, diarization, speaker recognition, structured extraction with local language models, slide description, Chrome tab capture and Python environment creation, with raw results under `benchmarks/results/`.
- Pipeline timing for a ten-hour recording.
- Continuous integration (lint, tests, secret scan, commit message check) and contribution templates.
- Measured results in the architecture decision records, license notices for models and tools.
- Stage 0 decision gate: Whisper large-v3-turbo as the primary speech recognition model and Gemma 4 12B as the default language model; ADRs 0002 to 0006 accepted. The Chrome tab capture test was repeated on an idle machine and met the 100 ms gap criterion (longest gap 47 ms), so ADR 0008 is accepted too.

