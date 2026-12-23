//! IPC commands of the project knowledge base (`ui/src/ipc/types.ts`, `Knowledge*`).
//!
//! The model commands work; the others answer `not_implemented` until the source, scan and
//! answer code exists. Scan progress is the `knowledge-progress` event, the answer to a
//! question the `knowledge-ask` event.

use tauri::State;

use crate::ipc::{IpcError, IpcResult};
use crate::processing::SearchModelStatus;
use crate::state::AppState;

fn not_implemented<T>() -> IpcResult<T> {
    Err(IpcError::new(
        "not_implemented",
        "the project knowledge base is not available yet",
    ))
}

macro_rules! stubs {
    ($($name:ident($($arg:ident: $type:ty),*);)*) => {
        $(
            #[tauri::command]
            pub async fn $name($($arg: $type),*) -> IpcResult<serde_json::Value> {
                $(let _ = $arg;)*
                not_implemented()
            }
        )*
    };
}

stubs! {
    knowledge_overview(cycle_id: String);
    knowledge_add_source(cycle_id: String, path: String, kind: String);
    knowledge_remove_source(cycle_id: String, source_id: String);
    knowledge_update_source(cycle_id: String, source_id: String, index_only: bool, exclude: Vec<String>);
    knowledge_preview(cycle_id: String);
    knowledge_start_scan(cycle_id: String);
    knowledge_cancel_scan(cycle_id: String);
    knowledge_skipped_files(cycle_id: String);
    knowledge_brief(cycle_id: String);
    knowledge_save_brief(cycle_id: String, corrections: String);
    knowledge_delete(cycle_id: String);
    knowledge_ask(cycle_id: String, ask_id: String, question: String);
    knowledge_cancel_ask(ask_id: String);
}

#[tauri::command]
pub async fn knowledge_model_status(state: State<'_, AppState>) -> IpcResult<SearchModelStatus> {
    Ok(state.processing().search_model_status())
}

#[tauri::command]
pub fn knowledge_download_model(state: State<'_, AppState>) -> IpcResult<()> {
    state.processing().download_search_model()
}

#[tauri::command]
pub fn knowledge_cancel_model_download(state: State<'_, AppState>) -> IpcResult<()> {
    state.processing().cancel_search_model_download()
}
