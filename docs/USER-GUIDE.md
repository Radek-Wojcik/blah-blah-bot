# User guide

This guide covers installing Blah Blah Bot on Windows, completing the first-run setup, organizing meetings into Projects, recording or importing media, managing the processing queue, naming speakers, editing drafts, publishing to GitHub, Discord, and Notion, using the project knowledge base, and configuring the 6-tab Settings screen. Problems are covered in [TROUBLESHOOTING.md](TROUBLESHOOTING.md), known limits in [LIMITATIONS.md](LIMITATIONS.md).

## Requirements

| | |
|---|---|
| OS | Windows 10 version 2004 or newer (verified on build 19045). Windows 11 has not been tested. |
| GPU | NVIDIA with 12 GB of video memory (reference machine: RTX 3080). A job waits while the driver gives no readings. |
| Disk | About 7.4 GB for the Python environment, the models on top of that, and about 115 MB per track per recorded hour. A knowledge base holds a copy of the text of your files and takes space for it. |
| Network | Needed once to create the Python environment and download models, and when pulling/publishing Git remotes. Processing itself works offline. |
| Git | The `git` command line on the `PATH` if you use Git-backed project repositories. |
| Browser | Chrome 116 or newer (tested on 136) for browser tab capture and Google Meet detection. |

## Install

Download `Blah-Blah-Bot_<version>_x64-setup.exe` and `SHA256SUMS.txt` from the same release, compare the checksum, and run the installer. It installs for the current user and needs no administrator rights. Windows SmartScreen warns about the unsigned installer; see [INSTALL.md](INSTALL.md) for the checksum command and SmartScreen details.

You can also build from source using the commands in [README.md](../README.md) and [CONTRIBUTING.md](../CONTRIBUTING.md).

### Updating from 1.0.0

Run the new installer over the old one. It installs over the existing version without running its uninstaller, so projects, meetings, settings, downloaded models, the autostart entry and the shortcuts stay.

Check your save folders afterwards: exports now refuse network and mapped drives, links and folders inside application, Windows or recordings folders, and **Settings** shows why a configured folder is refused. An export made by 1.0.0 is reused only when it is certainly the same meeting's; otherwise the meeting is exported beside it, in `<date>-2`.
 The processing environment then needs one update, which downloads the libraries that read PDF and Office files: press the update button in the setup, or process a meeting. Without a network connection meetings are still processed with the previous environment. Until the update succeeds, each processing step tries it again first (which can add about half a minute to the step), and the knowledge base cannot be used.

## First run

On the first start the application opens a setup wizard. It prepares what processing needs and can be skipped step by step: nothing blocks you from exploring the app, and any incomplete item is listed at the end and explained again if you try to process a meeting.

1. **Welcome.** Overview of local processing and a reminder that the Python environment and models require tens of gigabytes of disk space. Audio, transcripts, and reports stay on your computer unless you choose a cloud language model per meeting.
2. **Processing environment.** Creates the isolated Python environment with `uv` from the bundled `worker/` lockfile. Progress streams live during creation.
3. **Speech models.** Downloads Whisper `large-v3-turbo` (~1.6 GB) and pyannote speaker diarization. The speaker model is gated: accept its terms on Hugging Face, create a read token, and store it under **Hugging Face token** (saved in the Windows Credential Manager).
4. **llama-server.** Download the pinned `llama.cpp` `b12774` + CUDA 12.4 runtime (`cudart`) pack directly, or scan `BBB_LLAMA_SERVER`, `PATH`, WinGet, and common folders for `llama-server.exe` / enter a local path (`winget install ggml.LlamaCpp`).
5. **Language model.** Download the default pinned Gemma 4 12B Q4_K_M model, scan for or pick an existing local `.gguf` file for `llama-server`, jump to Settings to configure an external OpenAI-compatible server, or skip reports for transcript-only mode. With the default model on a 12 GB graphics card, a small speed-up model (444 MB) then downloads by itself; you can cancel it on this step.
6. **Screenshot analysis.** Download the vision model (~5 GB) or choose **Skip screenshot analysis** to keep captured screenshots without describing them.
7. **Summary.** Shows every item's readiness state (`Ready`, `Missing`, `Needs fixing`, `Skipped`) with **Fix** buttons.

**Leave setup** closes the wizard at any point. While required processing pieces are missing, a readiness banner appears on the **Projects** page with **Open setup**. You can re-open the wizard anytime from **Settings > Processing > Run setup again**.

## Projects & briefings

The **Projects** view is the home screen of the application. Each project represents a recurring series of meetings backed by a Git repository (`cycle.yaml`, `topics.yaml`, and Markdown templates).

- **Project cards:** Each card shows participant count, repository sync state, and a live briefing summary (open tasks, overdue items, open discussion topics). Any unassigned/standalone recordings appear in **Unassigned / standalone meetings** below the project grid.
- **Default (no context):** The application creates a local project named **Default (no context)** (stable id `inbox`) for one-off meetings whose notes do not link to each other. It is listed first and is the default target of a new recording when no other project was used before. It has no GitHub, Discord or Notion publishing (you [approve its meetings](#approving-without-publishing) instead), carries no style or memory from earlier recordings (each meeting stands alone), has no **What to discuss next** section, and lists only the tasks assigned to you (the speaker marked as yourself under Speakers). Tasks you add by hand to an unassigned meeting are not listed unless you assign them to yourself. You can rename it; you cannot delete it. It is created at startup when no project with the id `inbox` exists, also next to your existing projects; existing installations whose `inbox` project is still named `Inbox` are migrated automatically (custom renames are kept).
- **New Project (`ProjectWizard`):** A 2-step wizard creates a new project:
  1. **Name & Repository:** Enter the project name and ID, then choose where the project lives among three options: **New private GitHub repository (Recommended)** (creates a local Git folder and, after a confirmation step, a new private repository on GitHub; falls back to a local project if no GitHub token is saved), **Only on this computer (no GitHub)** (local Git folder; connect GitHub later in Project settings), or **Connect existing repository** (clone a remote URL or point to an existing local folder, with an optional GitHub `owner/name` link).
  2. **Language & Saving:** Set report language, default report mode (defaults to `Auto`), and optional **Local folder auto-save** for `.md` notes. Discord (webhook or bot) and Notion are connected later in **Project settings > Integrations**.
- **Project workspace (`ProjectDetail`):**
  - **What to discuss next:** Numbered open discussion topics (first 5 visible with **Show more**) and briefing status (`Refresh` pulls the remote repository).
  - **Knowledge and Ask:** Buttons that open the [knowledge base](#knowledge-base-and-ask) of the project and questions to it.
  - **Tasks:** Single numbered task panel with checkboxes, colour-coded **Open** / **Done** badges, issue numbers, a limit of 5 visible tasks with **Show more**, removable rows, automatically collapsed **Done** list (limit 10, scrollable), plus **All tasks** and **Sync GitHub issues** to inspect open and closed GitHub issues.
  - **Meetings list:** Single-column list of recordings and imported meetings belonging to the project, newest first (10 visible initially with **Show more**).
- **Import existing media (`+ Add meeting`):** Opens `ImportMeetingModal` to ingest an external audio or video file (`.wav`, `.mp3`, `.m4a`, `.mp4`, `.mkv`, `.webm`, etc.):
  - **Audio only:** Extracts and chunks audio into 60-second 16 kHz mono WAV segments.
  - **Audio + Visual Slides:** Extracts audio and detects key slide changes from the video track into timestamped screenshots.
  - Choose the report mode, output language, and whether to start processing immediately or add the job to the queue.
- **Project settings (`⚙ Settings`):** Modal with tabs for **People & Glossary** (put the most important glossary terms first: speech recognition uses only about the first 200 characters as a hint, while the full list is applied afterwards by offline phonetic term correction without touching manual edits; `BBB_TERM_CORRECT=off` disables it), **Report & Templates**, **Integrations** (GitHub repository link, Discord webhook or Bot mode configuration with Store/Clear/Test, Notion database & property mapping, and per-target publishing rules), and **Local Preferences** (local `.md` auto-save and the **Local export folder**, which also receives [approved copies](#approving-without-publishing), per-project AI backend/model override, and **Audio after processing**: use the global setting, keep the audio of this project's meetings, or delete it after processing).

## Recording

You can record from either the **Record** tab in the Main UI or the compact **Tray widget**:

- **Live metering & controls:** Both views show a 12-bar live audio waveform equalizer (`WaveformEq`), elapsed time, active sources, and a **Screenshot** button.
- **Source picker:** Sources are grouped into **Microphone**, **Applications** (desktop apps with active audio sessions, filtering out `AudioSrv`), and **Browser** (tabs captured via the Chrome extension, or `Chrome (whole browser)` fallback).
- **Dynamic sources:** Add or remove sources mid-recording; tracks stay aligned on the session clock.
- **Report gate & briefing:** Choose the target project, report mode, template/meeting type, and output language before recording starts. Use **Open briefing** to jump to the project workspace, or review the selected project's **What to discuss next** and **Tasks** directly in the **Project briefing** panel below the recorder.
- **Region screenshots:** Press the global hotkey (`Ctrl+Alt+Shift+F10` by default) to freeze the desktop, drag a rectangle, and save a timestamped PNG.
- **Crash recovery & wake lock:** Audio writes in 60-second segments alongside an append-only journal. Crashed recordings appear as **Needs recovery** and can be recovered with at most the in-progress segment lost. A `SystemWakeLock` keeps the computer awake while recording or while jobs are scheduled/processing.

### Browser extension & call detection

The unpacked Chrome extension captures individual browser tabs and reports Google Meet calls over `127.0.0.1` without `tabs` or `history` permissions. Setup and pairing live under **Settings > Preferences > Browser extension**; see [guides/extension.md](guides/extension.md) for step-by-step installation. Call detection watches configured desktop apps (Discord, Teams, Zoom, Slack) and Google Meet and prompts once per call (`Record`, `Not now`, `Never`).

## Processing queue

Open the **Queue** page to monitor and control background processing jobs (`Transcription`, `Speaker separation`, `Merge`, `Speaker recognition`, `Clips`, `Screenshot description`, `Extraction`, `Draft`, `Audio cleanup`).

- **Progress & ETA:** Each job shows weighted stage progress, per-stage status/messages, and an estimated time remaining.
- **GPU guard & temporary Queue overrides:** By default, jobs pause if another app (such as a game) uses the GPU above the configured threshold or if free VRAM is below the stage budget. On the right side of the Queue page, **Queue GPU overrides (temporary)** lets you raise or lower the utilization limit and idle wait just for the current queue; it automatically reverts to global Settings once the queue finishes.
- **Schedule start:** For queued or waiting jobs, pick a **Run at** date/time and press **Schedule** (or **Clear schedule**). The PC stays awake while scheduled or running jobs exist.
- **Force process:** Bypasses the GPU utilization limit and any scheduled delay once to start a waiting/queued job immediately. A meeting that was not queued yet is planned as by **Process**, with its language model, also when you schedule it.
- **Small graphics cards:** when a stage asks for more video memory than the card can have free, it starts once the card is mostly free. If the model does not fit, the stage fails, the audio is kept and the next job runs.
- **Deleting a meeting** is refused while it is being recorded, processed or published.
- **Crash resume:** Interrupted jobs continue from the stage where they stopped.

## Meeting detail: Draft, Transcript, Speakers

Opening any meeting opens a tabbed workspace:

- **Draft & Report:**
  - Edit item text, assignee, and due date inline; add/delete items; rename, add, or reorder sections; move items between sections.
  - Inspect each item's verified source quote, timestamp, and jump directly to the transcript passage. Inferred values and unverified quotes carry visible markers.
  - Switch report mode (`fixed`, `template`, `auto`, `by-type`) while unpublished; a re-run never overwrites your manual edits unless you accept the new draft.
  - **Report header:** the names under the report title are the people detected in the meeting. Name the voices in **Speakers**, and mark your own voice profile as **This is me (owner)** in **Settings > Voice Profiles** to be listed yourself. A report edited by hand keeps its text; the detected people are shown beside it.
  - **Download note (.md):** Exports a clean standalone Markdown report with relative screenshot references to a chosen path or your local notes folder. In that folder each meeting is saved to `<project>/<date>/`; a second meeting of the same day goes to `<date>-2`, then `-3`. A folder on a network or mapped drive, a link, and a folder inside application, Windows or recordings folders are refused, and the settings say why. A hidden `.meeting-id` file marks which meeting a folder belongs to; a folder that holds another meeting, or files that cannot be proved to be this meeting's, is left alone. Screenshots of excluded passages are not exported, and copies an earlier export made of them are removed from that meeting's folder.
  - **Task descriptions:** a task can carry a description of what has to be done and how, written by the model when the meeting said it. Open it with the task's details button (also in **Browse all items**) to read or edit it, before or after publishing. It goes to the GitHub issue and `meeting.json`, not to the report, Discord or Notion.
  - **Neutral summary:** a second view of the report that you can edit too. Edits are saved as you type, used by Copy and **Download summary (.md)**, and kept through reprocessing until you accept the new draft; **Reset to generated summary** drops them.
  - **Status changes & Publishing:** Review AI-proposed issue/topic closures (`Approve` / `Reject`; changes the model is at least 90% sure of, with a verified quote, arrive pre-approved, and nothing is sent until **Publish**), preview rendered GitHub Markdown or Discord Chat formatting, review the operation plan and `topics.yaml` diff, and press **Publish** (public repositories require explicit confirmation). Failed or offline operations stay in the persistent **Outbox** for retry. After publishing, the draft locks and later updates go through **Update published...** and **Corrections** (`corrections.md` + optional issue comment).
  - **Changing decisions after publishing:** you can still approve, withdraw and add status changes. Nothing is ticked, closed or reopened until **Update published...**, which lists each action. Withdrawing an approval that was sent reopens the issue only if this app closed it and nobody acted on it since; see [CYCLES.md](CYCLES.md#changing-a-decision-after-publishing) for all cases and limits.
  - <a id="approving-without-publishing"></a>**Approving without publishing:** a project publishes nowhere when it is the default project, or when each of its targets is missing, switched off or not connected (the panel names those that are not connected). Its meetings show **Approve** instead of the publishing panel. Nothing is sent. Approving freezes the report and the transcript, records as done the tasks and topics whose "done" change is approved (pre-approved ones included), and adds the meeting to the project knowledge base. The draft stays editable: after a change to the report or the transcript the panel shows **Changed since approval**, and **Approve again** takes the new version.
    When **Project settings > Local Preferences > Local export folder** is filled in (the auto-save checkbox does not matter, and the global folder in **Settings** is not used), the approved `meeting.json`, `report.md`, `transcript.md` and key screenshots are also copied to `approved\<meeting id>` in that folder. An existing file is never overwritten: if the folder holds different files, the copy goes to `<meeting id>-2`, `-3` and so on. The folder must be on a disk of this computer (not a network location or mapped drive) and outside application, Windows and recordings folders. If the copy fails, the meeting is still approved and the reason is shown.
- **Transcript:** View speaker-attributed segments and timestamped screenshot descriptions. Click any segment to correct its text or exclude it from report extraction (edits survive re-processing).
- **Speakers:** Play short audio clips for detected voices in application tracks, assign them to participants, create new participants, merge duplicate voices, and confirm automatic matches.

## Knowledge base and Ask

Open a project and press **Knowledge**. A knowledge base is made of folders and files you choose, plus the approved meetings and tasks of the project. It stays on this computer.

1. **Add folder** or **Add file**. Sources must be on a local drive; a whole drive, Windows folders, application data and the recordings folder are refused. For a folder you can list excluded files and folders, and **Search only, leave out of the summary** keeps a source out of the summary.
2. **Preview scan** shows how many files, megabytes and pages there are, a time estimate and what is left out. Then **Start scan**. **Cancel scan** stops it; **Resume scan** continues.
3. **Words** become searchable first. **Meaning** needs the optional search model (**Download search model**, 348 MB) and is computed afterwards with the processor; a large folder can take hours.
4. The **Summary** is written at the end of a scan by your report model. README-like files at the top of a source or one folder below are read most fully; other long files are sampled, so the summary may miss details of them. Write your own additions under **Your corrections**; a scan never overwrites them.
   Sources cannot be changed while a scan is running; cancel it first.
5. **Delete knowledge base** removes the index, the summary, your corrections and the list of sources. Your files and meetings are not touched. Deleting the project does the same.

**What is read:** text, Markdown, HTML, source code and settings files, CSV and TSV, PDF, Word (`.docx`, `.docm`), PowerPoint (`.pptx`, `.pptm`) and Excel (`.xlsx`, `.xlsm`). Text files up to 10 MB, tables up to 20 MB and documents up to 100 MB. There is no OCR. Links and junctions, files that are only in the cloud, password-protected or damaged files, tool and build folders (including build output under `artifacts` and in `publish` folders), machine data, minified files and files that look like secrets (`.env`, keys, certificates, credential and token files, `appsettings*.json`, `.docker/config.json` and similar) are left out; **Skipped files** lists them with the reason. The list of secret names cannot be complete, so do not add folders whose content must not be indexed. Copies of meetings in the application's save folders (the exported date folders with `report.md` and `transcript.md`, and `approved` copies) are left out too; your own files beside them are read.

**Meetings** are included once they are approved: you pressed **Publish** (or the project's **Automatic** rule published it), which counts also while the sending still waits in the Outbox unless every operation was cancelled, or you pressed **Approve** in a project that publishes nowhere. Other meetings are not in the knowledge base. The report and its tasks are the approved version, replaced by **Update published...** or **Approve again**. The transcript is read with your current corrections, without excluded passages; if the meeting is processed again, its transcript is left out until a new approval (the report stays).

**Changes** to your files and sources reach the index with the next scan (**Scan again**). Removing a source or excluding a file works sooner: it is not quoted in answers any more and the summary is removed until the next scan writes a new one. A file you only changed or deleted on disk can still be found until you scan again. A summary written from a meeting that was since deleted or changed is not shown either.

**Ask:** on the project screen open Ask, type a question and press **Ask**. The passages found appear first, then the answer:

- **From your project:** every number, date, code and name in the answer was found in the passage it names (a unit may come from the name of a constant such as `TIMEOUT_MS`, and an acronym of your question from the file name). This is not a proof that the answer is right, so read the passage.
- **General knowledge:** not confirmed by your files.
- **Not in your files:** the files do not answer it.

Asking and writing the summary need a language model on this computer (the managed `llama-server`, or an external server on a loopback address); a cloud or remote model is refused. Each question loads the models again, so an answer takes a while. A question about the project as a whole ("What is this project about?") also looks at the README. While a recording or a job has the graphics card, Ask still shows the passages found, without an answer. A scan makes way for a recording and a processing job; questions and the summary also wait while any job wants the graphics card.

## Settings (6 tabs)

Settings uses left-hand section navigation and prompts via `UnsavedDialog` if you switch tabs or leave **Settings** with unsaved edits:

1. **AI Models:** Click **Auto-detect models on disk** to locate `llama-server.exe`, local LLM `.gguf` files, and vision `.gguf` models. Configure the default backend (`Managed local server` or `External local server`; `Cloud` is per-meeting only), context size (default `16384`), models folder, vision model path / **Skip screenshot analysis**, and download or check cached speech/vision models. **Faster summaries for Gemma 4 12B** shows the optional speed-up model: it downloads by itself for the default model, **Cancel** stops it and keeps it from starting again, and **Download** starts it by hand.
2. **Connectors:** Connect your GitHub account via **Connect account** (OAuth device flow, when configured) or store and test write-only credentials in the Windows Credential Manager: **GitHub Token** (per host), **Hugging Face Token** (for gated diarization weights), **External / Cloud LLM API Keys**, **Discord Bot Token** (per project, when the Discord target is in Bot mode), and **Notion Integration Token** (per project). Per-project Discord webhooks are configured in **Project Settings > Integrations**.
   - **Discord Bot setup (optional):** In the Discord Developer Portal, leave all privileged intents (**Presence**, **Server Members**, **Message Content**) switched off. If you keep the bot private (recommended), set **Installation → Install Link** to **None** so the portal does not reject changes with `"Private application cannot have a default authorization link"`. Use the invite-link generator in **Settings > Connectors** (or **Project Settings > Integrations**) with permissions integer `309237746688`, which grants the 6 required permissions: `VIEW_CHANNEL`, `SEND_MESSAGES`, `ATTACH_FILES`, `READ_MESSAGE_HISTORY`, `CREATE_PUBLIC_THREADS` (threads only), and `SEND_MESSAGES_IN_THREADS` (threads only).
3. **When to publish:** Set the global default publishing rule (`Off`, `On approval`, or `Automatic`) for **GitHub**, **Discord**, and **Notion**, plus expand **Per-project publishing rules** to view or override rules per project. Proposed status changes are sent only by your click on **Publish** or **Update published...**, regardless of rule; those rated 90% or higher arrive pre-approved.
4. **Preferences:** Configure **Local folder auto-save** for meeting notes & transcripts, **Chrome extension bridge** (enable, port, auto-add tabs), **Recordings & hotkeys** (default recordings directory, global hotkeys, mouse side buttons), **Speaker recognition** (**Auto-confirm threshold**, default `75%` / `0.75`), **Connected project repositories** (add/pull), **Call detection** sensitivity (`low`, `balanced`, `high`) and watched apps, and **Browser extension** pairing.
5. **Processing:** Configure post-recording prompt behavior (`Ask me`, `Process immediately`, `Do nothing`), global **GPU guard thresholds**, **Keep audio after processing** (off by default: the audio of a meeting is deleted once it was processed successfully and its report is ready; the transcript, the report, key screenshots and voice sample clips stay; keeping audio uses a lot of disk space, a 10 hour meeting takes several GB; use the **?** next to it for details), **Voice recognition thresholds** (`0.60` suggest score, `0.10` margin over second best match, `30` days clip retention; the `75%` / `0.75` auto-confirm threshold lives under **Settings > Preferences > Speaker recognition**), worker Python environment (`uv` and `worker/` paths), and **Run setup again**. The audio of a project meeting is also kept when a report was wanted but no language model was configured. A settings file that cannot be understood is kept beside the new one as `<name>.unreadable`.
6. **Voice Profiles:** View all enrolled profiles across projects with project badges, sample counts, and sample clip playback. Configure **Voice samples per person** (`3`, `4`, or `5`; default `5`) as the most samples kept per person. The limit only stops profiles from growing: when a person is at the limit, a new automatic sample replaces their weakest automatic sample only if it is stronger. Lowering the limit deletes nothing; people who already have more samples keep them until you press **Trim now**, which asks for confirmation and shows how many samples and clips are removed and for whom. Manually enrolled samples are never removed. Use **Add voice profile manually** to enroll a speaker ahead of time from a 15–30 s audio/video sample, or rename, reset, and delete individual profiles or all biometric voice data.

## Configuration & environment reference

- **`cycles/<ID>/cycle.yaml`:** Plain YAML validated before saving; see [CYCLES.md](CYCLES.md) and `schemas/cycle.schema.json`.
- **Environment variables (development and tests):** `BBB_DEMO=1` runs on demo data without audio hardware, `BBB_DATA_DIR` overrides the application data directory, `BBB_LOG` sets the log filter, `BBB_WORKER_DIR` points to the Python worker source folder, `BBB_WORKER_ENV_DIR` shares a worker virtual environment across runs, and `BBB_VISION_DIR` / `BBB_LLAMA_SERVER` override vision model / binary discovery.
