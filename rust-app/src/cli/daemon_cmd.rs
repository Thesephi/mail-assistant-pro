//! `daemon start` / `daemon stop` (SPEC-006 §6.4).
use crate::backend::fetcher;
use crate::cli::{CliError, fail, ok, resolve_data_dir};

pub fn start() {
    let data_dir = resolve_data_dir();
    match fetcher::start_daemon(&data_dir) {
        Ok(pid) => ok(&serde_json::json!({ "ok": true, "pid": pid })),
        Err(e) if e.starts_with("daemon_already_running") => fail(CliError::Backend, e),
        Err(e) => fail(CliError::Backend, e),
    }
}

pub fn stop() {
    let data_dir = resolve_data_dir();
    match fetcher::stop_daemon(&data_dir) {
        Ok(()) => ok(&serde_json::json!({ "ok": true })),
        Err(e) => fail(CliError::Backend, e),
    }
}
