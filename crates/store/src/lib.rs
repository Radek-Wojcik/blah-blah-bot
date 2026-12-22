//! Local SQLite state: meetings, tracks, segments and screenshots, processing jobs, voice
//! profiles, cycle settings and the publishing outbox.
//!
//! Paths stored here are relative to the recordings root, so the database never contains
//! absolute paths. The schema is versioned with `PRAGMA user_version` and migrated forward
//! on open.

mod cycles;
mod external_refs;
mod jobs;
mod migrations;
mod outbox;
mod publications;
mod voices;

pub use cycles::{LlmChoice, LlmKind, ProjectPrefs, ReportSettings, SyncOutcome, TaskCompletion};
pub use external_refs::{ExternalRef, RefTarget};
pub use jobs::{JobRow, StageRow, StageStatus};
pub use outbox::{
    retry_delay_ms, Failure, NewOp, OpState, OutboxKind, OutboxOp, OutboxTarget, BACKOFF_BASE_MS,
    BACKOFF_MAX_MS, MAX_ATTEMPTS, RETRY_AFTER_MAX_MS,
};
pub use publications::{repo_key, Publication, RepoConfirmation};
pub use voices::{
    blob_to_embedding, cycle_participant_key, embedding_to_blob, voice_confirmed_at_threshold,
    voices_confirmed_at_threshold, ClipRow, Participant, ParticipantInfo, SampleRow, VoiceDecision,
    VoiceRow,
};

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

/// Errors returned by the store.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("database schema version {found} is newer than supported version {supported}")]
    SchemaTooNew { found: u32, supported: u32 },
    #[error("unknown meeting state: {0}")]
    UnknownState(String),
    #[error("invalid value: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// Lifecycle of a recorded meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingState {
    /// A recording is in progress.
    Recording,
    /// The recording ended normally.
    Stopped,
    /// The recorder died; the journal can be replayed to recover the meeting.
    Recoverable,
    /// The meeting was rebuilt from its journal after a crash.
    Recovered,
}

impl MeetingState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Stopped => "stopped",
            Self::Recoverable => "recoverable",
            Self::Recovered => "recovered",
        }
    }

    fn parse(s: &str) -> Result<Self> {
        match s {
            "recording" => Ok(Self::Recording),
            "stopped" => Ok(Self::Stopped),
            "recoverable" => Ok(Self::Recoverable),
            "recovered" => Ok(Self::Recovered),
            other => Err(StoreError::UnknownState(other.to_string())),
        }
    }
}

/// A meeting row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meeting {
    pub id: String,
    pub title: String,
    pub started_unix_ms: i64,
    pub duration_ms: Option<i64>,
    pub state: MeetingState,
    /// Folder of the meeting, relative to the recordings root.
    pub dir: String,
}

/// A track row: one audio source recorded within a meeting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub name: String,
    pub source: String,
    pub pid: Option<u32>,
    /// Start of the track on the session clock.
    pub offset_ms: f64,
    pub ended: bool,
    pub end_offset_ms: Option<f64>,
    pub total_samples: Option<u64>,
}

/// A segment row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub track: String,
    pub segment: u32,
    /// File path relative to the meeting folder.
    pub file: String,
    pub offset_ms: f64,
    pub samples: u64,
}

/// A region screenshot row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Screenshot {
    /// File path relative to the meeting folder.
    pub file: String,
    /// Offset from the start of the recording on the session clock.
    pub offset_ms: f64,
}

/// A meeting row with counts, for lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingSummary {
    pub meeting: Meeting,
    pub track_count: u32,
    pub screenshot_count: u32,
    pub skip_tasks: bool,
}

/// Batch-loaded meeting row with all SQLite fields needed by the meeting list
/// (avoids N+1 queries and omits large blobs like voice embeddings and outbox payloads).
#[derive(Debug, Clone, PartialEq)]
pub struct EnrichedMeetingRow {
    pub summary: MeetingSummary,
    pub cycle_id: Option<String>,
    pub report_url: Option<String>,
    pub needs_reprocess: bool,
    pub is_latest_in_project: bool,
    pub has_unconfirmed_speakers: bool,
}

/// A meeting with everything attached to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingDetails {
    pub meeting: Meeting,
    pub tracks: Vec<Track>,
    pub segments: Vec<Segment>,
    pub screenshots: Vec<Screenshot>,
}

/// Handle to the local database.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (and migrate) the database at `path`, creating it when missing.
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    /// In-memory database for tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        // busy_timeout first so the WAL switch (which locks the database) also waits.
        conn.pragma_update(None, "busy_timeout", 5_000)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        migrations::migrate(&conn)?;
        Ok(Self { conn })
    }

    /// Current schema version.
    pub fn schema_version(&self) -> Result<u32> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    pub fn create_meeting(&self, m: &Meeting) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meetings (id, title, started_unix_ms, duration_ms, state, dir)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                m.id,
                m.title,
                m.started_unix_ms,
                m.duration_ms,
                m.state.as_str(),
                m.dir
            ],
        )?;
        Ok(())
    }

    pub fn set_meeting_state(
        &self,
        id: &str,
        state: MeetingState,
        duration_ms: Option<i64>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE meetings SET state = ?2, duration_ms = COALESCE(?3, duration_ms) WHERE id = ?1",
            params![id, state.as_str(), duration_ms],
        )?;
        Ok(())
    }

    /// User-initiated meeting rename: marks the title as hand-edited so speaker sync
    /// never overwrites it.
    pub fn rename_meeting(&self, id: &str, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE meetings SET title = ?2, title_edited = 1, title_auto = 0 WHERE id = ?1",
            params![id, title],
        )?;
        Ok(())
    }

    /// Automatic title update (e.g. speaker name substitution): only applies when the title
    /// was not hand-edited by the user, and marks `title_auto = 1` so subsequent renames
    /// continue updating the substituted names.
    pub fn rename_meeting_auto(&self, id: &str, title: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE meetings SET title = ?2, title_auto = 1 WHERE id = ?1 AND title_edited = 0",
            params![id, title],
        )?;
        Ok(())
    }

    /// Marks whether a meeting's title was authored or edited by the user.
    pub fn set_meeting_title_edited(&self, id: &str, edited: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE meetings SET title_edited = ?2, title_auto = CASE WHEN ?2 = 1 THEN 0 ELSE title_auto END WHERE id = ?1",
            params![id, i32::from(edited)],
        )?;
        Ok(())
    }

    /// Returns `(title_edited, title_auto)` flags for a meeting.
    pub fn meeting_title_flags(&self, id: &str) -> Result<(bool, bool)> {
        let row: Option<(i32, i32)> = self
            .conn
            .query_row(
                "SELECT title_edited, title_auto FROM meetings WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map_or((false, false), |(e, a)| (e != 0, a != 0)))
    }

    /// Marks whether an already-processed meeting has new continued audio that needs reprocessing.
    pub fn set_meeting_needs_reprocess(&self, id: &str, needs: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE meetings SET needs_reprocess = ?2 WHERE id = ?1",
            params![id, i32::from(needs)],
        )?;
        Ok(())
    }

    /// Whether a meeting has new continued audio waiting to be reprocessed.
    pub fn meeting_needs_reprocess(&self, id: &str) -> Result<bool> {
        let row: Option<i32> = self
            .conn
            .query_row(
                "SELECT needs_reprocess FROM meetings WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(row.is_some_and(|v| v != 0))
    }

    /// Persist the per-recording "Don't create tasks" flag. Returns `false` when the meeting
    /// does not exist.
    pub fn set_meeting_skip_tasks(&self, id: &str, skip_tasks: bool) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE meetings SET skip_tasks = ?2 WHERE id = ?1",
            params![id, i32::from(skip_tasks)],
        )? > 0)
    }

    /// Whether task creation and task publishing are skipped for this meeting.
    pub fn meeting_skip_tasks(&self, id: &str) -> Result<bool> {
        let row: Option<i32> = self
            .conn
            .query_row(
                "SELECT skip_tasks FROM meetings WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(row.is_some_and(|v| v != 0))
    }

    /// Record a continuation start offset on a meeting's timeline.
    pub fn add_continuation(
        &self,
        meeting_id: &str,
        offset_ms: f64,
        started_unix_ms: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO meeting_continuations (meeting_id, offset_ms, started_unix_ms)
             VALUES (?1, ?2, ?3)",
            params![meeting_id, offset_ms, started_unix_ms],
        )?;
        Ok(())
    }

    /// Continuation start offsets of a meeting, in chronological order (ms).
    pub fn list_continuations(&self, meeting_id: &str) -> Result<Vec<f64>> {
        let mut stmt = self.conn.prepare(
            "SELECT offset_ms FROM meeting_continuations
             WHERE meeting_id = ?1 ORDER BY offset_ms ASC",
        )?;
        let rows = stmt.query_map(params![meeting_id], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Id of the newest meeting belonging to `cycle_id` (by `started_unix_ms DESC, id DESC`).
    pub fn latest_meeting_in_cycle(&self, cycle_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM meetings
                 WHERE cycle_id = ?1
                 ORDER BY started_unix_ms DESC, id DESC
                 LIMIT 1",
                params![cycle_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Insert or update a track.
    pub fn upsert_track(&self, meeting_id: &str, t: &Track) -> Result<()> {
        self.conn.execute(
            "INSERT INTO tracks (meeting_id, name, source, pid, offset_ms, ended, end_offset_ms, total_samples)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(meeting_id, name) DO UPDATE SET
               source = excluded.source, pid = excluded.pid, offset_ms = excluded.offset_ms,
               ended = excluded.ended, end_offset_ms = excluded.end_offset_ms,
               total_samples = excluded.total_samples",
            params![
                meeting_id,
                t.name,
                t.source,
                t.pid,
                t.offset_ms,
                t.ended,
                t.end_offset_ms,
                t.total_samples.map(|v| v as i64),
            ],
        )?;
        Ok(())
    }

    /// Insert or replace a segment.
    pub fn add_segment(&self, meeting_id: &str, s: &Segment) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO segments (meeting_id, track, segment, file, offset_ms, samples)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                meeting_id,
                s.track,
                s.segment,
                s.file,
                s.offset_ms,
                s.samples as i64
            ],
        )?;
        Ok(())
    }

    pub fn add_screenshot(&self, meeting_id: &str, s: &Screenshot) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO screenshots (meeting_id, file, offset_ms) VALUES (?1, ?2, ?3)",
            params![meeting_id, s.file, s.offset_ms],
        )?;
        Ok(())
    }

    /// Meetings, newest first.
    pub fn list_meetings(&self) -> Result<Vec<Meeting>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, started_unix_ms, duration_ms, state, dir
             FROM meetings ORDER BY started_unix_ms DESC, id DESC",
        )?;
        let rows = stmt.query_map([], meeting_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r??);
        }
        Ok(out)
    }

    /// Meetings with track and screenshot counts, newest first.
    pub fn list_summaries(&self) -> Result<Vec<MeetingSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.title, m.started_unix_ms, m.duration_ms, m.state, m.dir,
                    (SELECT COUNT(*) FROM tracks t WHERE t.meeting_id = m.id),
                    (SELECT COUNT(*) FROM screenshots s WHERE s.meeting_id = m.id),
                    m.skip_tasks
             FROM meetings m ORDER BY m.started_unix_ms DESC, m.id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let meeting = meeting_row(r)?;
            let skip_tasks = r.get::<_, i64>(8)? != 0;
            Ok((
                meeting,
                r.get::<_, u32>(6)?,
                r.get::<_, u32>(7)?,
                skip_tasks,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (meeting, track_count, screenshot_count, skip_tasks) = r?;
            out.push(MeetingSummary {
                meeting: meeting?,
                track_count,
                screenshot_count,
                skip_tasks,
            });
        }
        Ok(out)
    }

    /// Batch-loads meetings with track/screenshot counts, publication metadata, cycle ownership,
    /// `needs_reprocess`, `is_latest_in_project`, and unconfirmed-speaker flags in O(1) queries
    /// (without loading voice embedding BLOBs or outbox payloads).
    pub fn list_meetings_enriched(
        &self,
        speaker_threshold: f32,
    ) -> Result<Vec<EnrichedMeetingRow>> {
        use std::collections::{HashMap, HashSet};

        // 1. Identify meetings with at least one unconfirmed unmerged voice (scalar columns only).
        let mut unconfirmed_meetings: HashSet<String> = HashSet::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT meeting_id, confirmed, score
                 FROM meeting_voices
                 WHERE merged_into IS NULL AND confirmed IN (0, 2)",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<f64>>(2)?,
                ))
            })?;
            for r in rows {
                let (meeting_id, confirmed_code, score) = r?;
                let confirmed = if confirmed_code == 2 {
                    score.is_some_and(|s| (s as f32) >= speaker_threshold)
                } else {
                    false
                };
                if !confirmed {
                    unconfirmed_meetings.insert(meeting_id);
                }
            }
        }

        // 2. Single query for meetings + counts + report/publication metadata, newest first.
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.title, m.started_unix_ms, m.duration_ms, m.state, m.dir,
                    (SELECT COUNT(*) FROM tracks t WHERE t.meeting_id = m.id),
                    (SELECT COUNT(*) FROM screenshots s WHERE s.meeting_id = m.id),
                    m.skip_tasks,
                    m.needs_reprocess,
                    m.cycle_id,
                    p.cycle_id,
                    p.report_url
             FROM meetings m
             LEFT JOIN publications p ON p.meeting_id = m.id
             ORDER BY m.started_unix_ms DESC, m.id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let meeting = meeting_row(r)?;
            Ok((
                meeting,
                r.get::<_, u32>(6)?,
                r.get::<_, u32>(7)?,
                r.get::<_, i64>(8)? != 0,
                r.get::<_, i64>(9)? != 0,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<String>>(12)?,
            ))
        })?;

        // Track the newest meeting per `meetings.cycle_id` (rows are already ordered newest first).
        let mut latest_by_cycle: HashMap<String, String> = HashMap::new();
        let mut raw = Vec::new();
        for r in rows {
            let (
                meeting,
                track_count,
                screenshot_count,
                skip_tasks,
                needs_reprocess,
                meeting_cycle_id,
                pub_cycle_id,
                report_url,
            ) = r?;
            let meeting = meeting?;
            if let Some(ref cid) = meeting_cycle_id {
                latest_by_cycle
                    .entry(cid.clone())
                    .or_insert_with(|| meeting.id.clone());
            }
            let effective_cycle_id = meeting_cycle_id
                .filter(|s| !s.trim().is_empty())
                .or_else(|| pub_cycle_id.filter(|s| !s.trim().is_empty()));
            raw.push((
                MeetingSummary {
                    meeting,
                    track_count,
                    screenshot_count,
                    skip_tasks,
                },
                effective_cycle_id,
                report_url,
                needs_reprocess,
            ));
        }

        let mut out = Vec::with_capacity(raw.len());
        for (summary, cycle_id, report_url, needs_reprocess) in raw {
            let is_latest_in_project = cycle_id.as_deref().is_some_and(|cid| {
                latest_by_cycle.get(cid).map(String::as_str) == Some(summary.meeting.id.as_str())
            });
            let has_unconfirmed_speakers = unconfirmed_meetings.contains(&summary.meeting.id);
            out.push(EnrichedMeetingRow {
                summary,
                cycle_id,
                report_url,
                needs_reprocess,
                is_latest_in_project,
                has_unconfirmed_speakers,
            });
        }
        Ok(out)
    }

    /// Meetings in a given state, newest first.
    pub fn list_meetings_in_state(&self, state: MeetingState) -> Result<Vec<Meeting>> {
        Ok(self
            .list_meetings()?
            .into_iter()
            .filter(|m| m.state == state)
            .collect())
    }

    pub fn get_meeting(&self, id: &str) -> Result<Option<MeetingDetails>> {
        let meeting = self
            .conn
            .query_row(
                "SELECT id, title, started_unix_ms, duration_ms, state, dir FROM meetings WHERE id = ?1",
                params![id],
                meeting_row,
            )
            .optional()?;
        let Some(meeting) = meeting else {
            return Ok(None);
        };
        let meeting = meeting?;

        let mut stmt = self.conn.prepare(
            "SELECT name, source, pid, offset_ms, ended, end_offset_ms, total_samples
             FROM tracks WHERE meeting_id = ?1 ORDER BY offset_ms, name",
        )?;
        let tracks = stmt
            .query_map(params![id], |r| {
                Ok(Track {
                    name: r.get(0)?,
                    source: r.get(1)?,
                    pid: r.get(2)?,
                    offset_ms: r.get(3)?,
                    ended: r.get(4)?,
                    end_offset_ms: r.get(5)?,
                    total_samples: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut stmt = self.conn.prepare(
            "SELECT track, segment, file, offset_ms, samples
             FROM segments WHERE meeting_id = ?1 ORDER BY track, segment",
        )?;
        let segments = stmt
            .query_map(params![id], |r| {
                Ok(Segment {
                    track: r.get(0)?,
                    segment: r.get(1)?,
                    file: r.get(2)?,
                    offset_ms: r.get(3)?,
                    samples: r.get::<_, i64>(4)? as u64,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut stmt = self.conn.prepare(
            "SELECT file, offset_ms FROM screenshots WHERE meeting_id = ?1 ORDER BY offset_ms, file",
        )?;
        let screenshots = stmt
            .query_map(params![id], |r| {
                Ok(Screenshot {
                    file: r.get(0)?,
                    offset_ms: r.get(1)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(Some(MeetingDetails {
            meeting,
            tracks,
            segments,
            screenshots,
        }))
    }

    /// Delete a meeting and everything attached to it. Files on disk are not touched.
    pub fn delete_meeting(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM meetings WHERE id = ?1", params![id])?
            > 0)
    }

    /// Mark every meeting still in the `recording` state as `recoverable`. Called at start:
    /// no recording can be in progress in a fresh process, so these are crash leftovers.
    pub fn mark_interrupted_recoverable(&self) -> Result<Vec<String>> {
        let ids: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id FROM meetings WHERE state = 'recording'")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        self.conn.execute(
            "UPDATE meetings SET state = 'recoverable' WHERE state = 'recording'",
            [],
        )?;
        Ok(ids)
    }
}

fn meeting_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Meeting>> {
    let id: String = r.get(0)?;
    let title: String = r.get(1)?;
    let started_unix_ms: i64 = r.get(2)?;
    let duration_ms: Option<i64> = r.get(3)?;
    let state: String = r.get(4)?;
    let dir: String = r.get(5)?;
    Ok(MeetingState::parse(&state).map(|state| Meeting {
        id,
        title,
        started_unix_ms,
        duration_ms,
        state,
        dir,
    }))
}

#[cfg(test)]
pub(crate) mod test_tmp {
    use std::ops::Deref;
    use std::path::{Path, PathBuf};

    pub struct TestDir(tempfile::TempDir);

    fn root() -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("the workspace root")
            .to_path_buf();
        let root = workspace.join("target").join("test-tmp");
        std::fs::create_dir_all(&root).expect("create target/test-tmp");
        root
    }

    impl TestDir {
        pub fn new(label: &str) -> Self {
            let dir = tempfile::Builder::new()
                .prefix(&format!("bbb-{label}-"))
                .tempdir_in(root())
                .expect("create a scratch folder in target/test-tmp");
            Self(dir)
        }

        pub fn path(&self) -> &Path {
            self.0.path()
        }
    }

    impl Deref for TestDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            self.0.path()
        }
    }

    impl AsRef<Path> for TestDir {
        fn as_ref(&self) -> &Path {
            self.0.path()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meeting(id: &str, started: i64) -> Meeting {
        Meeting {
            id: id.into(),
            title: format!("Meeting {id}"),
            started_unix_ms: started,
            duration_ms: None,
            state: MeetingState::Recording,
            dir: format!("meetings/{id}"),
        }
    }

    fn track(name: &str, offset_ms: f64) -> Track {
        Track {
            name: name.into(),
            source: "microphone".into(),
            pid: None,
            offset_ms,
            ended: false,
            end_offset_ms: None,
            total_samples: None,
        }
    }

    #[test]
    fn fresh_database_is_at_latest_version() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.schema_version().unwrap(), migrations::LATEST);
    }

    #[test]
    fn reopening_keeps_data_and_version() {
        let dir = test_tmp::TestDir::new("store-reopen");
        let path = dir.path().join("test.db");
        {
            let s = Store::open(&path).unwrap();
            s.create_meeting(&meeting("a", 1)).unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.list_meetings().unwrap().len(), 1);
        assert_eq!(s.schema_version().unwrap(), migrations::LATEST);
        drop(s);
    }

    #[test]
    fn newer_schema_is_refused() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", migrations::LATEST + 1)
            .unwrap();
        let err = Store::init(conn).err().unwrap();
        assert!(matches!(err, StoreError::SchemaTooNew { .. }));
    }

    #[test]
    fn meetings_are_listed_newest_first() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("old", 100)).unwrap();
        s.create_meeting(&meeting("new", 200)).unwrap();
        let ids: Vec<_> = s
            .list_meetings()
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["new", "old"]);
    }

    #[test]
    fn details_round_trip() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("m", 1)).unwrap();
        s.upsert_track("m", &track("mic", 0.0)).unwrap();
        s.upsert_track("m", &track("app-discord", 5000.0)).unwrap();
        for i in 0..3 {
            s.add_segment(
                "m",
                &Segment {
                    track: "mic".into(),
                    segment: i,
                    file: format!("mic/seg-{i:05}.wav"),
                    offset_ms: f64::from(i) * 60_000.0,
                    samples: 960_000,
                },
            )
            .unwrap();
        }
        s.add_screenshot(
            "m",
            &Screenshot {
                file: "img/0001-00-12-41.png".into(),
                offset_ms: 761_000.0,
            },
        )
        .unwrap();
        s.set_meeting_state("m", MeetingState::Stopped, Some(180_000))
            .unwrap();

        let d = s.get_meeting("m").unwrap().unwrap();
        assert_eq!(d.meeting.state, MeetingState::Stopped);
        assert_eq!(d.meeting.duration_ms, Some(180_000));
        assert_eq!(d.tracks.len(), 2);
        assert_eq!(d.tracks[1].name, "app-discord");
        assert_eq!(d.segments.len(), 3);
        assert_eq!(d.segments[2].offset_ms, 120_000.0);
        assert_eq!(d.screenshots[0].offset_ms, 761_000.0);
    }

    #[test]
    fn summaries_carry_counts() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("m", 1)).unwrap();
        s.upsert_track("m", &track("mic", 0.0)).unwrap();
        s.upsert_track("m", &track("app", 0.0)).unwrap();
        s.add_screenshot(
            "m",
            &Screenshot {
                file: "a.png".into(),
                offset_ms: 1.0,
            },
        )
        .unwrap();
        let list = s.list_summaries().unwrap();
        assert_eq!((list[0].track_count, list[0].screenshot_count), (2, 1));
    }

    #[test]
    fn upsert_track_updates_in_place() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("m", 1)).unwrap();
        s.upsert_track("m", &track("mic", 0.0)).unwrap();
        let mut t = track("mic", 0.0);
        t.ended = true;
        t.end_offset_ms = Some(10_000.0);
        t.total_samples = Some(160_000);
        s.upsert_track("m", &t).unwrap();
        let d = s.get_meeting("m").unwrap().unwrap();
        assert_eq!(d.tracks, vec![t]);
    }

    #[test]
    fn delete_cascades() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("m", 1)).unwrap();
        s.upsert_track("m", &track("mic", 0.0)).unwrap();
        assert!(s.delete_meeting("m").unwrap());
        assert!(s.get_meeting("m").unwrap().is_none());
        let n: i64 = s
            .conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        assert!(!s.delete_meeting("m").unwrap());
    }

    #[test]
    fn interrupted_recordings_become_recoverable() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("crashed", 1)).unwrap();
        let mut done = meeting("done", 2);
        done.state = MeetingState::Stopped;
        s.create_meeting(&done).unwrap();
        let ids = s.mark_interrupted_recoverable().unwrap();
        assert_eq!(ids, ["crashed"]);
        let rec = s.list_meetings_in_state(MeetingState::Recoverable).unwrap();
        assert_eq!(rec.len(), 1);
        assert_eq!(rec[0].id, "crashed");
    }

    #[test]
    fn rename_meeting_marks_edited_and_blocks_rename_meeting_auto() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("m", 1)).unwrap();
        assert_eq!(s.meeting_title_flags("m").unwrap(), (false, false));

        // Auto rename updates an unedited title and sets title_auto = true.
        s.rename_meeting_auto("m", "Ola and Jan sync").unwrap();
        assert_eq!(
            s.get_meeting("m").unwrap().unwrap().meeting.title,
            "Ola and Jan sync"
        );
        assert_eq!(s.meeting_title_flags("m").unwrap(), (false, true));

        // User rename marks title_edited = true, clears title_auto, and blocks future auto renames.
        s.rename_meeting("m", "Custom Roadmap").unwrap();
        assert_eq!(
            s.get_meeting("m").unwrap().unwrap().meeting.title,
            "Custom Roadmap"
        );
        assert_eq!(s.meeting_title_flags("m").unwrap(), (true, false));

        s.rename_meeting_auto("m", "Should Not Overwrite").unwrap();
        assert_eq!(
            s.get_meeting("m").unwrap().unwrap().meeting.title,
            "Custom Roadmap"
        );
        assert_eq!(s.meeting_title_flags("m").unwrap(), (true, false));
    }

    #[test]
    fn meeting_skip_tasks_persists_and_toggles() {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&meeting("m", 1)).unwrap();
        assert!(!s.meeting_skip_tasks("m").unwrap());
        assert!(s.set_meeting_skip_tasks("m", true).unwrap());
        assert!(s.meeting_skip_tasks("m").unwrap());
        assert!(s.set_meeting_skip_tasks("m", false).unwrap());
        assert!(!s.meeting_skip_tasks("m").unwrap());
        assert!(!s.set_meeting_skip_tasks("missing", true).unwrap());
    }
}
