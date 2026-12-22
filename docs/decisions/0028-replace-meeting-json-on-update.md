# 0028. `meeting.json` is replaced when a published meeting is updated

**Status:** Accepted. Changes one point of [0018](0018-publishing.md) and [0019](0019-default-publish-rule-per-target.md): "a commit only adds new files".

## Context

"Update published..." adds `report-update.md`, `report-update-2.md`, ... and updates issues and messages, but left `meeting.json` as it was published. The application, on this computer and on a colleague's, reads the tasks of published meetings from that file, so it kept showing the old text and due date.

## Decision

- `meeting.json` is the machine-readable current state of a meeting and may be replaced. The old version stays in the Git history.
- Files written for people (`report.md`, `transcript.md`, images, report updates, correction notes) are still only added.
- Correction notes still change no existing file.
- The update is one commit: the new report file and the new `meeting.json`.
- A file the application did not write is never overwritten. The file on the remote is replaced only when it equals the original publication snapshot or the snapshot of an earlier update. Every earlier update counts, whatever its outcome: its snapshot is content the application wrote, and its push may have arrived while the answer was lost. The check is repeated on every tip a push is built on.
- A deleted `meeting.json` or meeting folder is not recreated as data; the report update is still added.
- The result of the operation names what happened: `updated`, `unchanged`, `kept_foreign` or `missing`.
- Meetings corrected earlier are not rewritten; their file is brought up to date with their next update.
- The older "update published report" command has no snapshot of the tasks and does not touch `meeting.json`.
- Operations queued before this change run as before.

## Consequences

- A second clone reads the corrected tasks after a pull.
- A clone with uncommitted changes to `meeting.json` stays behind the remote until the user commits or discards them; nothing is lost.
- Once somebody edits `meeting.json` by hand, later updates leave it alone.

## Alternatives

- **Keep adding only new files** (for example `meeting-2.json`): every reader, older versions included, would have to find the newest file.
- **Overwrite whatever is there:** loses a colleague's edit without a word.
