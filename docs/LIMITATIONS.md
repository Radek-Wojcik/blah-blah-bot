# Limitations

What this build does not do, and what has not been measured. Numbers come from the files in [benchmarks/results](../benchmarks/results) and were taken on one machine (RTX 3080 with 12 GB, Windows 10 build 19045). The test meetings are synthetic: scripted text and synthesized voices, so treat them as a comparison between choices, not as a promise for real meetings. The numbered gaps (G1 to G13) are the open items of [TRACEABILITY.md](TRACEABILITY.md).

## Platform

- **Windows 10/11 only.** Linux is experimental and has [its own list](#linux). Recording uses Windows audio capture. Windows 10 was verified on build 19045 only; Windows 11 has not been tested, neither recording nor installation (G2).
- **NVIDIA GPU required for best speed.** Processing targets a 12 GB-class NVIDIA GPU and waits when the driver gives no NVML readings. Peak video memory was 8.5 GB for a 2 hour recording 9,743 MiB for the extraction of a 10 hour transcript; the highest peak of any Stage 8 regression step was 9,813 MiB. Smaller cards and non-NVIDIA/CPU-only setups have not been tested.
- **Large first-run downloads.** `llama-server` and the default language model (~8 GB), along with speech models and the Python environment (~7.4 GB), are downloaded on first run rather than bundled in the installer.
- **Unsigned installer.** Windows SmartScreen and Windows Defender warnings are expected ([INSTALL.md](INSTALL.md)); an earlier unsigned build triggered a Defender heuristic warning (`Bearfoos.A!ml`). Clean-machine installation and a Defender scan of the updated `zlib` build remain pending manual verification.
- **Per-user NSIS installer only.** Only a per-user NSIS installer exists (no machine-wide MSI).

## Linux

Experimental, tested on one machine ([LINUX.md](LINUX.md), [ADR 0030](decisions/0030-linux-support.md)).

- **X11 only.** Under Wayland screenshots and the global hotkeys are not supported, and recording was not tested.
- **x86_64 and NVIDIA only**, as on Windows. Only a `.deb` package can be built.
- The first 60 to 80 ms of every new playback stream of a recorded application are missing, because the stream has to appear before it can be recorded.
- An application is always recorded with its child processes. Sandboxed applications (Flatpak, Snap) may be missing from the list of applications, because they report process ids of their own namespace.
- A device that disappears is opened again for 10 seconds; after that the track ends with an error.
- The wake lock needs systemd-logind and stops automatic sleep. Closing the lid or choosing sleep in the menu may still suspend the computer.
- Deleting a project moves its folder to the trash with `gio`; without it the folder stays where it is.
- With 8 GB of video memory the default language model does not fit completely and a part runs on the processor: measured about 15 tokens per second written and 800 read. The report of a one minute meeting took 82 seconds. Long meetings were not measured.
- Not tested: real calls (Teams, Discord, a browser), a restart of the audio server or a change of the default device during a recording, several monitors or scale factors, recordings of several hours, the browser extension, and speaker separation with the real model.

## Recording

- Sound from the speakers that the microphone picks up appears in both tracks; echo is not removed (G10).
- **USB microphone discontinuity flags in soak test.** On the USB microphone track the audio engine flagged 194 discontinuities in a 10 hour soak test, about one every 3 minutes, although the audio was continuous and its length exact. The cause is unexplained and the zero-loss target is not met for the microphone. Application tracks had none (G5). Two 15 minute runs on 2026-11-27 showed the same rate (5 flags each, 0.33 per minute) with and without the capture tuning (`BBB_MIC_TUNING=buffer100,mmcss`), so the tuning is not enabled by default; with no silence filled and an exact length in every run, this looks like the audio driver or the USB clock adjustment, not lost audio (`benchmarks/results/stage8-mic-tuning.json`).
- Per-application capture was measured with test processes. Real Teams and Discord calls are not captured by hand, and the behavior of the new Teams client is unknown (G3).
- Region screenshots on several monitors with mixed scaling are tested with synthetic frames only (G7).

## Accepted for 1.0, to be improved later

These targets are missed in the Stage 8 regression run ([stage8-regression.md](../benchmarks/results/stage8-regression.md)). The project owner accepted them for 1.0; the plan to improve them is in the "Post-1.0 improvements" section of the [roadmap](ROADMAP.md).

- **Term recall is ~35% (35.1%, target 85%)** on the mixed set with the default settings: English technical terms spoken inside Polish sentences are often written phonetically or in Polish spelling. Terms in a project glossary help the report and are given to transcription as a hint (about the first 200 characters); this figure was measured without one (G1).
- **Speaker diarization error (DER) is ~29% (29.4% in the worst 2 to 4 speaker meeting, target 15%)**, accepted for 1.0. Short turns and overlapping speech are the main source. Treat speaker labels as suggestions and use the voice samples to confirm them (G1).

## Languages

- Polish and English, including mixed speech. Other languages are not supported.
- Whisper turbo on synthetic meetings: word error rate 8.9% Polish, 14.3% English, 16.4% mixed. The best recall of English terms inside Polish speech was 51% against a target of 85%, and the translation rate was 1.3% against a target of 1% (G1).
- The language of transcription is always detected automatically. The project's transcription language is stored but not applied to transcription (G9).
- Transcription uses only about the first 200 characters of the project glossary's terms, so their order matters.
- In mixed-language meetings the model writes task text in the report language, so English tasks are translated.

## Speakers

- Speaker separation error rate on synthetic meetings was 20.5% to 23.3% for 2 to 4 speakers (target 15%, not met) and 23.4% for 8 speakers. These are measured on synthetic voices; real conference audio is not measured (G1).
- **Many speakers.** Meetings were measured up to 16 speakers, with error rates of 21.3% and 27.4%. Automatic separation of more than about 8 voices from one mixed track is not promised. The requirement of up to 30 participants is an open gap (G4): separate source tracks, the participant list and voice profiles are the mitigations, not a solution.
- Voice recognition was measured with synthetic voices: 100% of enrolled speech named correctly and no false accept among 16 new voices. On band-limited, noisy audio some different voices come close to the range of the same voice, so a suggestion should be checked (G1).
- The speaker count cannot be bound from the project's participant list; it is not applied (G9).
- **Continued recordings.** Speakers are separated per track, so a remote person who is heard in both the original recording and a continuation appears as two speakers until they are named or merged by hand. The microphone is always one speaker.
- A meeting processed after its audio was deleted has no sample clips, so voices are named from the transcript.
- Exports and approved copies cannot go to network or mapped drives.
- The audio of a meeting is deleted after processing by default (turn on **Keep audio after processing** globally or per project to keep it). Once it is deleted, only the transcript can be corrected afterwards: the meeting cannot be transcribed, separated or matched against voices again from the audio, and no new sample clips can be cut. Audio is never deleted while a job is unfinished or failed.

## Reports

- Extraction was measured on ten synthetic meetings (4 Polish, 3 English, 3 mixed). With the default model, Gemma 4 12B, task recall is 86.0% and precision 89.3%; decision recall is 49.9% and budget recall 54.3%, so part of the decisions and budget lines are not extracted. Per-meeting task recall is 43.5% to 100% on Polish and mixed meetings. Qwen3 14B misses the task recall, assignee and due-date targets (G1).
- Quotes are matched against the transcript, but quality on real recordings with recognition errors is not measured.
- Other model servers (Ollama, LM Studio) and the cloud path are tested against mock servers only (G12).
- Open issues of a project are read from a cache; the application cannot yet configure the GitHub token that fetching them needs.
- Screenshots are described and placed in the transcript by time. The report text does not embed images (G8).

## Knowledge base and Ask

- **Search across languages is weaker.** A question in a different language than the document (Polish question, English file, or the reverse) finds the right passage about 70% of the time in our tests with invented questions. Ask in the language of the documents when you can.
- **No OCR.** Scanned PDFs, photos and text inside images are not read. Such a file is counted as read but has nothing to search, and it is not listed under **Skipped files**.
- **The quality of the summary is not measured.** It may miss what matters or give weight to minor things. Every fact names its file; check what you rely on.
- **The quality of answers is not measured on real projects.** The **From your project** mark means that numbers, dates, codes and names of the answer are in the cited passage, not that the passage says what the answer says about them. Ordinary words, and a name that only starts a sentence, are not checked.
- Text in your files can try to steer the model. It is fenced off and the model has no tools, but a misleading file can still produce a misleading answer or summary.
- The **From your project** mark errs on the side of caution: a true answer can lose it, for example when a figure with one comma could be read two ways.
- Only approved meetings are included: published ones, or in a project that publishes nowhere, those you approved.
- A removed or excluded file is no longer quoted and the summary made with it is removed, but its text leaves the index only with the next scan. Files changed or deleted on disk are noticed by the next scan.
- The summary reads README-like files most fully; other long files are sampled.
- Reading very large folders and computing meaning takes hours on the processor. Speed and search quality on very large knowledge bases are not measured on real data. Tables in PDFs can be read wrongly.
- At most 50,000 files per source and 2,000 pages per PDF.
- The list of secret file names cannot be complete. The index holds the text of your files, unencrypted, under your Windows account.

## Scale

- Measured: a 2 hour recording processed in 6.1 minutes, and a 10 hour transcript extracted in 51.4 minutes. The 10 hour estimate for transcription, speaker separation and extraction together, about 86 minutes, is a sum of separately measured stages. The 10 hour end-to-end run (synthetic audio) took 1.86 hours with a peak of 9.5 GB, above the 0.97 hour estimate because the extraction found more items than in the Stage 4 sample; that run is now the baseline. Running three extraction requests at once on the GPU was measured on 2026-11-27: 15 % less time per 1000 words, but decision recall and precision fell by about 6 points, so it stays off by default. Vision, publishing and model loading are not included (G11).

## Quality assurance

- The real-application end-to-end suite is unreliable in some sessions, so real-application behavior rests on mock suites plus manual runs (G6).
- There is no automated scan for hard-coded paths; they are checked by review (G13).
