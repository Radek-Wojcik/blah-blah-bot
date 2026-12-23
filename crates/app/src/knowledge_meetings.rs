//! Meetings and tasks of a project as a source of its knowledge base.

use crate::ipc::IpcResult;
use crate::state::AppState;

/// Refreshes the meeting export of a project before a scan or a question and returns the ids
/// of the meetings an answer may use. None until the export exists.
#[allow(dead_code)] // Called by the scan and ask commands once they are written.
pub(crate) fn prepare(_state: &AppState, _cycle_id: &str) -> IpcResult<Vec<String>> {
    Ok(Vec::new())
}
