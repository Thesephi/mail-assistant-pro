//! `conversations list` / `conversations show` (SPEC-006 §6.4).
use crate::backend::tracker;
use crate::cli::{CliError, fail, ok, ok_text, resolve_data_dir};

pub fn list() {
    let data_dir = resolve_data_dir();
    let items = tracker::list_conversations(&data_dir);
    ok(&serde_json::json!({ "conversations": items }));
}

pub fn show(name: &str) {
    let data_dir = resolve_data_dir();
    match tracker::show_conversation(&data_dir, name) {
        Ok(markdown) => ok_text(&markdown),
        Err(e) => fail(CliError::Backend, e),
    }
}
