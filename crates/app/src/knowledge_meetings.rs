//! Meetings and tasks of a project as a source of its knowledge base.
//!
//! The list of meetings comes from the database, never from the recordings folder: deleting a
//! meeting removes its rows but not its folder. A meeting is approved once the user (or the
//! automatic rule of the project) has sent it to a target; an operation that was only
//! cancelled does not count. In a project that publishes nowhere the user approves it instead
//! (`publishers::flow::approve_locally`).
//!
//! The report is taken from the snapshot that was approved (`work/publish/<n>/meeting.json`),
//! never from the draft, which stays editable while nothing has been sent. A transcript written
//! after that snapshot (the meeting was processed again) is left out.
//!
//! Nothing here logs the content of a meeting.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use cycle_store::{CorrectionsFile, Draft, ItemType};
use knowledge::meetings::{self, Correction, Export, Item, Meeting, Segment};
use knowledge::paths;
use knowledge::runner::{watched, Block};
use knowledge::state::Knowledge;
use queue::transcript::{TranscriptError, TranscriptFiles};
use queue::worker::{self, KbOp};
use serde_json::{json, Value};
use store::{OpState, ParticipantInfo, Store};

use crate::draft_commands;
use crate::ipc::{IpcError, IpcResult};
use crate::state::AppState;

/// How often the indexing looks whether the knowledge base is being deleted.
const WATCH_EVERY: Duration = Duration::from_millis(200);

/// One refresh of a project at a time, from reading the database to the end of the indexing:
/// an earlier list of meetings never overwrites a later one.
static REFRESHING: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);

/// Refreshes the meeting export of a project before a scan or a question and returns the ids
/// of the meetings an answer may use. The ids are read from the database on every call, so a
/// deleted meeting is out of the answers at once, also before the index is rewritten.
/// The indexing stops when `cancel` is set, or `blocked` names a reason (which also sets it).
pub(crate) fn prepare(
    state: &AppState,
    cycle_id: &str,
    cancel: &AtomicBool,
    blocked: impl Fn() -> Option<Block> + Send,
    indexing: impl FnOnce(&Export),
) -> IpcResult<Vec<String>> {
    let cfg = state.processing().worker_config();
    let knowledge = state.knowledge();
    refresh(
        knowledge,
        cycle_id,
        || export(state, cycle_id).inspect(indexing),
        cancel,
        blocked,
        |request, cancel| {
            worker::run_kb(
                None,
                &cfg,
                KbOp::Meetings,
                request,
                &paths::requests_dir(knowledge.root()),
                cancel,
                |_| {},
            )
        },
    )
}

/// The approved meetings of the project as they are now.
pub(crate) fn export(state: &AppState, cycle_id: &str) -> IpcResult<Export> {
    let root = state.recordings_root()?;
    let rows = state.with_store(|s| read_rows(s, &root, cycle_id))?;
    Ok(Export::new(
        rows.into_iter().filter_map(Row::load).collect(),
    ))
}

/// Reads the meetings and hands them to the indexer; returns their ids. Nothing is created
/// for a project that has neither an approved meeting nor an index.
fn refresh(
    knowledge: &Knowledge,
    cycle_id: &str,
    read: impl FnOnce() -> IpcResult<Export>,
    cancel: &AtomicBool,
    blocked: impl Fn() -> Option<Block> + Send,
    run: impl FnOnce(&Value, &AtomicBool) -> Result<bool, queue::RunError>,
) -> IpcResult<Vec<String>> {
    let dir = knowledge
        .project_dir(cycle_id)
        .map_err(|e| IpcError::new("invalid", e.to_string()))?;
    let project = knowledge.project(cycle_id);
    // Taken before any wait: a deletion during the wait must not be undone.
    let ticket = project.ticket();
    let one = REFRESHING
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(cycle_id.to_ascii_lowercase())
        .or_default()
        .clone();
    let _one = one.lock().unwrap_or_else(PoisonError::into_inner);
    let _read = project
        .read_unless_removed(ticket)
        .ok_or_else(|| IpcError::new(Block::Removal.code(), "the knowledge base was deleted"))?;
    let export = read()?;
    if export.meetings.is_empty() && !dir.join(paths::INDEX_FILE).is_file() {
        return Ok(Vec::new());
    }
    // Removed when this function returns, however it ends.
    let file = meetings::write(knowledge.root(), &export).map_err(|e| {
        IpcError::new(
            "io",
            format!("the meetings could not be exported: {}", e.kind()),
        )
    })?;
    let request = json!({ "kb_dir": dir, "meetings_path": file.path() });
    let shared = &project;
    let (result, block) = watched(
        cancel,
        // Moved in: `blocked` only has to be `Send`.
        move || {
            shared
                .removing()
                .then_some(Block::Removal)
                .or_else(&blocked)
        },
        WATCH_EVERY,
        || run(&request, cancel),
    );
    let code = match result {
        Ok(true) => return Ok(export.ids()),
        Ok(false) => block.map_or("internal", Block::code),
        Err(e) => worker::KB_ERROR_CODES
            .into_iter()
            .find(|code| *code == e.message)
            .unwrap_or("internal"),
    };
    Err(IpcError::new(code, "the meetings could not be indexed"))
}

/// What the database says about one approved meeting.
struct Row {
    meeting: store::Meeting,
    folder: PathBuf,
    /// The snapshot that was approved.
    snapshot: PathBuf,
    /// The snapshot that holds the approved transcript: an update freezes the report alone.
    transcript_snapshot: PathBuf,
    voices: Vec<store::VoiceRow>,
    participants: Vec<store::ParticipantInfo>,
    cycle_id: String,
    /// The people of the project, also those shared with it, with their ids in it.
    members: Vec<store::ParticipantInfo>,
    /// Ids of the items that are done.
    done: HashSet<String>,
}

/// The approved meetings of the project. Reads the database only.
fn read_rows(store: &Store, root: &Path, cycle_id: &str) -> store::Result<Vec<Row>> {
    let completed: HashSet<String> = store
        .list_task_completions(cycle_id)?
        .into_iter()
        .filter(|c| c.done)
        .map(|c| c.task_key)
        .collect();
    let mut rows = Vec::new();
    for meeting in store.list_meetings_by_cycle(cycle_id)? {
        let ops = store.list_ops(Some(&meeting.id))?;
        let Some(publication) = store.get_publication(&meeting.id)? else {
            continue;
        };
        if ops.iter().all(|op| op.state == OpState::Cancelled)
            && !publishers::flow::is_local_approval(&publication, &ops)
        {
            continue;
        }
        let transcript_snapshot = root.join(&publication.snapshot_dir);
        // A later update of the published report replaces what was approved first.
        let snapshot =
            publishers::update::baseline_snapshot(&ops).unwrap_or(publication.snapshot_dir);
        // Done in the app, or through the GitHub issue the item became.
        let mut done: HashSet<String> =
            publishers::flow::locally_done_items(store, cycle_id, &meeting.id)?
                .into_iter()
                .collect();
        for op in &ops {
            let number = op
                .result
                .as_deref()
                .and_then(|r| serde_json::from_str::<Value>(r).ok())
                .and_then(|v| v.get("number").and_then(Value::as_u64));
            if let (Some(item), Some(number)) = (op.op_key.strip_prefix("issue:"), number) {
                if completed.contains(&format!("#{number}")) {
                    done.insert(item.to_string());
                }
            }
        }
        rows.push(Row {
            folder: root.join(&meeting.dir),
            snapshot: root.join(snapshot),
            transcript_snapshot,
            voices: store.list_meeting_voices(&meeting.id)?,
            participants: participants_of(store, cycle_id)?,
            cycle_id: cycle_id.to_string(),
            members: store.list_participants_for(Some(cycle_id))?,
            done,
            meeting,
        });
    }
    Ok(rows)
}

/// Every participant, with the slugs of `cycle_id` only: projects may use the same slug for
/// different people, and a shared person has a slug in each of them.
fn participants_of(store: &Store, cycle_id: &str) -> store::Result<Vec<ParticipantInfo>> {
    let here = store.list_participants_for(Some(cycle_id))?;
    let mut people = store.list_participants()?;
    for person in &mut people {
        person.cycle_participant_id = here
            .iter()
            .find(|p| p.id == person.id)
            .and_then(|p| p.cycle_participant_id.clone());
    }
    Ok(people)
}

impl Row {
    /// The meeting as it is exported. `None` when its files cannot be read: without them it
    /// is not known what was excluded, so the meeting is left out altogether.
    fn load(self) -> Option<Meeting> {
        let loaded = self.read_files();
        if loaded.is_none() {
            tracing::warn!("an approved meeting could not be read for the knowledge base");
        }
        loaded
    }

    fn read_files(&self) -> Option<Meeting> {
        let approved = self.snapshot.join("meeting.json");
        let draft = Draft::from_json_str(&std::fs::read_to_string(&approved).ok()?).ok()?;
        let reprocessed =
            modified(&self.folder.join("work/transcript.json")).is_some_and(|written| {
                modified(&self.transcript_snapshot.join("meeting.json"))
                    .is_none_or(|at| written > at)
            });
        let view = if reprocessed {
            Err(TranscriptError::NotReady)
        } else {
            TranscriptFiles::new(&self.folder).view()
        };
        let transcript = match view {
            Ok(mut view) => {
                let names = queue::voices::speaker_names(&self.voices, &self.participants);
                queue::voices::apply_names(&mut view, &self.voices, &names);
                let labels: HashMap<&str, &str> = view
                    .speakers
                    .iter()
                    .map(|s| (s.id.as_str(), s.label.as_str()))
                    .collect();
                view.segments
                    .iter()
                    .filter(|s| !s.excluded)
                    .map(|s| Segment {
                        speaker: labels
                            .get(s.speaker.as_str())
                            .copied()
                            .unwrap_or(&s.speaker)
                            .to_string(),
                        start_ms: s.start_ms,
                        text: s.text.clone(),
                    })
                    .collect()
            }
            Err(TranscriptError::NotReady) => Vec::new(),
            Err(_) => return None,
        };
        let corrections = CorrectionsFile::read(&self.folder.join("work/corrections.json"))
            .ok()?
            .map(|file| file.corrections)
            .unwrap_or_default();
        // Items name a participant of the project, or a voice profile. Other projects use the
        // same ids for other people, whose names stay out.
        let name = |id: &str| {
            let cycle = self.cycle_id.as_str();
            let own = self
                .members
                .iter()
                .find(|p| p.cycle_participant_id.as_deref() == Some(id));
            if let Some(p) = own {
                return Some(p.name.clone());
            }
            match self.participants.iter().find(|p| p.id == id) {
                Some(p) if draft_commands::of_another_project(p, cycle) => None,
                Some(p) => Some(p.name.clone()),
                None => Some(id.to_string()),
            }
        };
        let items = draft
            .items
            .iter()
            .map(|item| {
                let mut assignees: Vec<String> = item
                    .effective_assignees()
                    .into_iter()
                    .filter_map(name)
                    .collect();
                if item.assign_everyone {
                    assignees = vec!["everyone".to_string()];
                } else if assignees.is_empty() {
                    assignees.extend(item.assignee_name.clone());
                }
                Item {
                    kind: item_kind(item.item_type).to_string(),
                    text: item.text.clone(),
                    details: item.details.clone(),
                    assignees,
                    due: item.due.clone(),
                    done: self.done.contains(&item.id),
                }
            })
            .collect();
        Some(Meeting {
            id: self.meeting.id.clone(),
            title: draft
                .short_title
                .clone()
                .unwrap_or_else(|| self.meeting.title.clone()),
            date: draft.date.clone(),
            summary: draft.summary.clone(),
            items,
            corrections: corrections
                .into_iter()
                .map(|c| Correction {
                    date: c.date,
                    text: c.text,
                })
                .collect(),
            transcript,
        })
    }
}

fn modified(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}

fn item_kind(kind: ItemType) -> &'static str {
    match kind {
        ItemType::Task => "task",
        ItemType::Decision => "decision",
        ItemType::Topic => "topic",
        ItemType::Note => "note",
        ItemType::Idea => "idea",
        ItemType::Budget => "budget",
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use queue::draft::DraftFiles;
    use store::{MeetingState, NewOp, OutboxKind, OutboxTarget, Publication, ReportSettings};

    use super::*;

    const DRAFT: &str = include_str!("../../../worker/tests/fixtures/meeting.valid.json");
    const TRANSCRIPT: &str = include_str!("../../../worker/tests/fixtures/transcript.json");

    fn add_meeting(store: &Store, root: &Path, id: &str, published: bool) -> PathBuf {
        store
            .create_meeting(&store::Meeting {
                id: id.into(),
                title: format!("Meeting {id}"),
                started_unix_ms: 1,
                duration_ms: Some(1),
                state: MeetingState::Stopped,
                dir: id.into(),
            })
            .unwrap();
        store
            .set_report_settings(
                id,
                &ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    ..ReportSettings::default()
                },
            )
            .unwrap();
        if published {
            store
                .enqueue_op(
                    &NewOp {
                        meeting_id: id.into(),
                        target: OutboxTarget::Discord,
                        kind: OutboxKind::PostDiscord,
                        op_key: "discord".into(),
                        payload: "{}".into(),
                        after_op_key: None,
                    },
                    1,
                )
                .unwrap();
            approve(store, id, "1");
        }
        let work = root.join(id).join("work");
        fs::create_dir_all(work.join("publish/1")).unwrap();
        fs::write(work.join("draft.json"), DRAFT).unwrap();
        fs::write(work.join("transcript.json"), TRANSCRIPT).unwrap();
        fs::write(work.join("publish/1/meeting.json"), DRAFT).unwrap();
        written_at(&work.join("transcript.json"), 1000);
        written_at(&work.join("publish/1/meeting.json"), 2000);
        work
    }

    fn approve(store: &Store, id: &str, n: &str) {
        store
            .put_publication(&Publication {
                meeting_id: id.into(),
                cycle_id: "NOMAD".into(),
                folder: None,
                repo_key: None,
                commit_sha: None,
                report_url: None,
                snapshot_dir: format!("{id}/work/publish/{n}"),
                published_unix_ms: None,
            })
            .unwrap();
    }

    fn written_at(file: &Path, seconds: u64) {
        fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn a_task_names_the_person_of_its_project_when_two_projects_share_a_slug() {
        let dir = test_tmp::TestDir::new("app-knowledge-slug");
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        // The other project comes first in the list.
        for (cycle, name) in [("ALPHA", "Alex Adams"), ("NOMAD", "Alex Jones")] {
            store
                .create_participant_in(Some(cycle), &format!("{cycle}:alex"), name, 1)
                .unwrap();
        }
        add_meeting(&store, &root, "approved", true);

        let export = collect(&store, &root);
        assert_eq!(export.meetings[0].items[0].assignees, ["Alex Jones"]);
    }

    #[test]
    fn a_task_names_a_person_shared_with_the_project_by_its_slug_there() {
        let dir = test_tmp::TestDir::new("app-knowledge-shared");
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        store
            .create_participant_in(Some("ALPHA"), "ALPHA:al", "Alex Jones", 1)
            .unwrap();
        store
            .add_participant_to_project("ALPHA:al", "NOMAD", Some("alex"), 2)
            .unwrap();
        add_meeting(&store, &root, "approved", true);

        let export = collect(&store, &root);
        assert_eq!(export.meetings[0].items[0].assignees, ["Alex Jones"]);
    }

    fn collect(store: &Store, root: &Path) -> Export {
        let rows = read_rows(store, root, "NOMAD").unwrap();
        Export::new(rows.into_iter().filter_map(Row::load).collect())
    }

    #[test]
    fn only_approved_meetings_of_the_database_are_exported_without_excluded_passages() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        let work = add_meeting(&store, &root, "approved", true);
        add_meeting(&store, &root, "draft-only", false);
        add_meeting(&store, &root, "deleted", true);
        store.delete_meeting("deleted").unwrap();
        assert!(root.join("deleted").is_dir());

        let export = collect(&store, &root);
        assert_eq!(export.ids(), ["approved"]);
        let all = export.meetings[0].transcript.len();
        assert!(all > 1);
        assert!(!export.meetings[0].items.is_empty());

        let raw = TranscriptFiles::new(&root.join("approved"))
            .load_raw()
            .unwrap();
        let secret = &raw.segments[0];
        TranscriptFiles::new(&root.join("approved"))
            .set_edit(
                secret.id,
                queue::transcript::SegmentEdit {
                    text: None,
                    excluded: true,
                },
            )
            .unwrap();
        let after = collect(&store, &root);
        assert_eq!(after.meetings[0].transcript.len(), all - 1);
        assert!(after.meetings[0]
            .transcript
            .iter()
            .all(|s| s.text != secret.text));

        // Unreadable exclusions: nothing of the meeting is exported.
        fs::write(work.join("edits.json"), "{").unwrap();
        assert!(collect(&store, &root).meetings.is_empty());
    }

    #[test]
    fn a_ticked_task_is_done_and_a_cancelled_publication_is_not_approved() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        let work = add_meeting(&store, &root, "m1", true);
        let draft = DraftFiles::new(&root.join("m1")).load().unwrap();
        let task = draft
            .items
            .iter()
            .position(|i| i.item_type == ItemType::Task)
            .unwrap();
        assert!(!collect(&store, &root).meetings[0].items[task].done);
        store
            .set_task_done(
                "NOMAD",
                &format!("draft:m1/{}", draft.items[task].id),
                true,
                None,
                2,
            )
            .unwrap();
        assert!(collect(&store, &root).meetings[0].items[task].done);

        let op = store.list_ops(Some("m1")).unwrap().remove(0);
        store.cancel_op(op.id, 3).unwrap();
        assert!(collect(&store, &root).meetings.is_empty());
        assert!(work.join("draft.json").is_file());
    }

    #[test]
    fn the_report_is_the_approved_one_and_not_a_replaced_draft() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        let work = add_meeting(&store, &root, "m1", true);
        let approved = collect(&store, &root).meetings.remove(0);
        let op = store.list_ops(Some("m1")).unwrap().remove(0);
        assert_eq!(store.claim_next_op(2, &[]).unwrap().unwrap().id, op.id);
        store
            .fail_op(op.id, store::Failure::Permanent, "offline", 3)
            .unwrap();

        let files = DraftFiles::new(&root.join("m1"));
        let mut draft = files.load().unwrap();
        draft.summary = "never approved".into();
        draft.items.clear();
        files.save(&draft).unwrap();
        let after = collect(&store, &root).meetings.remove(0);
        assert_eq!(after, approved);

        // Processed again since the approval: the new transcript was approved by nobody.
        written_at(&work.join("transcript.json"), 3000);
        let after = collect(&store, &root).meetings.remove(0);
        assert!(after.transcript.is_empty());
        assert_eq!(after.items, approved.items);

        // Without the approved snapshot there is nothing to take.
        fs::remove_dir_all(work.join("publish")).unwrap();
        assert!(collect(&store, &root).meetings.is_empty());
    }

    #[test]
    fn the_indexing_sees_the_stop_of_its_caller_and_a_block() {
        let dir = tempfile::tempdir().unwrap();
        let knowledge = Knowledge::new(dir.path());
        for (stopped, block) in [(true, None), (false, Some(Block::Recording))] {
            let cancel = AtomicBool::new(stopped);
            let error = refresh(
                &knowledge,
                "NOMAD",
                || Ok(export_of_one()),
                &cancel,
                || block,
                |_, cancel| {
                    let started = std::time::Instant::now();
                    while !cancel.load(std::sync::atomic::Ordering::SeqCst) {
                        assert!(started.elapsed() < Duration::from_secs(10), "not stopped");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(false)
                },
            )
            .unwrap_err();
            assert_eq!(error.code, block.map_or("internal", Block::code));
        }
    }

    #[test]
    fn a_meeting_approved_without_publishing_is_exported() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        add_meeting(&store, &root, "m1", false);
        approve(&store, "m1", "1");
        // A publication row alone (nothing sent, no approval time) is not an approval.
        assert!(collect(&store, &root).meetings.is_empty());

        let mut row = store.get_publication("m1").unwrap().unwrap();
        row.published_unix_ms = Some(5);
        store.put_publication(&row).unwrap();
        assert_eq!(collect(&store, &root).ids(), ["m1"]);
    }

    #[test]
    fn a_later_report_update_does_not_approve_a_new_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        let work = add_meeting(&store, &root, "m1", true);
        // Processed again, then an update that froze the report alone.
        written_at(&work.join("transcript.json"), 3000);
        fs::create_dir_all(work.join("publish/2")).unwrap();
        fs::write(work.join("publish/2/meeting.json"), DRAFT).unwrap();
        written_at(&work.join("publish/2/meeting.json"), 4000);
        store
            .enqueue_op(
                &NewOp {
                    meeting_id: "m1".into(),
                    target: OutboxTarget::Discord,
                    kind: OutboxKind::PostDiscord,
                    op_key: "discord-update:1".into(),
                    payload: json!({ "snapshot": "m1/work/publish/2" }).to_string(),
                    after_op_key: None,
                },
                5,
            )
            .unwrap();
        let ops = store.list_ops(Some("m1")).unwrap();
        assert_eq!(
            publishers::update::baseline_snapshot(&ops).as_deref(),
            Some("m1/work/publish/2")
        );
        assert!(collect(&store, &root).meetings[0].transcript.is_empty());
    }

    #[test]
    fn a_second_refresh_reads_only_after_the_first_has_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let knowledge = Knowledge::new(dir.path());
        let steps = Mutex::new(Vec::new());
        let step = |name: &'static str| steps.lock().unwrap().push(name);
        let (started, running) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                refresh(
                    &knowledge,
                    "LOCKED",
                    || Ok(export_of_one()),
                    &AtomicBool::new(false),
                    || None,
                    |_, _| {
                        started.send(()).unwrap();
                        std::thread::sleep(Duration::from_millis(200));
                        step("first indexed");
                        Ok(true)
                    },
                )
                .unwrap();
            });
            running.recv().unwrap();
            refresh(
                &knowledge,
                "locked",
                || {
                    step("second read");
                    Ok(export_of_one())
                },
                &AtomicBool::new(false),
                || None,
                |_, _| Ok(true),
            )
            .unwrap();
        });
        assert_eq!(*steps.lock().unwrap(), ["first indexed", "second read"]);
    }

    fn export_of_one() -> Export {
        Export::new(vec![Meeting {
            id: "m1".into(),
            title: "m1".into(),
            date: "2026-12-01".into(),
            summary: "s".into(),
            items: Vec::new(),
            corrections: Vec::new(),
            transcript: Vec::new(),
        }])
    }

    #[test]
    fn the_export_is_gone_after_the_indexing_also_when_it_fails() {
        let dir = tempfile::tempdir().unwrap();
        let knowledge = Knowledge::new(dir.path());
        for outcome in [Ok(true), Err(queue::RunError::new("model_missing"))] {
            let failed = outcome.is_err();
            let mut seen = PathBuf::new();
            let result = refresh(
                &knowledge,
                "NOMAD",
                || Ok(export_of_one()),
                &AtomicBool::new(false),
                || None,
                |request, _| {
                    seen = PathBuf::from(request["meetings_path"].as_str().unwrap());
                    assert!(seen.is_file());
                    outcome
                },
            );
            let expected = if failed {
                Err("model_missing")
            } else {
                Ok(vec!["m1".to_string()])
            };
            assert_eq!(result.map_err(|e| e.code), expected);
            assert!(!seen.exists());
        }
    }

    #[test]
    fn nothing_is_created_without_approved_meetings_and_an_index() {
        let dir = tempfile::tempdir().unwrap();
        let knowledge = Knowledge::new(dir.path());
        let ids = refresh(
            &knowledge,
            "NOMAD",
            || Ok(Export::new(Vec::new())),
            &AtomicBool::new(false),
            || None,
            |_, _| panic!("nothing to index"),
        )
        .unwrap();
        assert!(ids.is_empty());
        assert!(!knowledge.root().exists());
    }

    #[test]
    fn an_assignee_never_takes_the_name_of_another_projects_person() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.sqlite")).unwrap();
        let root = dir.path().join("recordings");
        store
            .sync_cycle_participants("AAA", &[("alex", "Alex Elsewhere")])
            .unwrap();
        store
            .sync_cycle_participants("NOMAD", &[("alex", "Alex Here")])
            .unwrap();
        let work = add_meeting(&store, &root, "m1", true);
        let file = work.join("publish/1/meeting.json");
        let mut draft = Draft::from_json_str(DRAFT).unwrap();
        draft.items[0].assignee = Some("alex".into());
        draft.items[0].assignees = Vec::new();
        draft.items[0].assign_everyone = false;
        fs::write(&file, draft.to_value().to_string()).unwrap();
        written_at(&file, 2000);

        assert_eq!(
            collect(&store, &root).meetings[0].items[0].assignees,
            ["Alex Here"]
        );

        // Somebody of another project who is shared with this one under an id of its own.
        store
            .sync_cycle_participants("AAA", &[("alex", "Alex Elsewhere"), ("sam", "Sam Shared")])
            .unwrap();
        let sam = store.participants_for_cycle("AAA").unwrap();
        let sam = sam.iter().find(|p| p.name == "Sam Shared").unwrap();
        store
            .add_participant_to_project(&sam.id, "NOMAD", Some("sammy"), 1)
            .unwrap();
        draft.items[0].assignee = Some("sammy".into());
        fs::write(&file, draft.to_value().to_string()).unwrap();
        written_at(&file, 2000);
        assert_eq!(
            collect(&store, &root).meetings[0].items[0].assignees,
            ["Sam Shared"]
        );
    }
}
