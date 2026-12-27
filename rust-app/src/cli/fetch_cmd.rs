//! `fetch run` — one fetch cycle now (SPEC-006 §6.4).
use crate::backend::fetcher;
use crate::cli::{ok, resolve_data_dir};

pub fn run() {
    let data_dir = resolve_data_dir();
    let result = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt.block_on(fetcher::run_cycle(&data_dir)),
        Err(e) => fetcher::FetchResult {
            fetched: 0,
            new_conversations: 0,
            errors: vec![e.to_string()],
            touched: Vec::new(),
            mailbox_succeeded: false,
        },
    };
    ok(&serde_json::json!({
        "fetched": result.fetched,
        "newConversations": result.new_conversations,
        "errors": result.errors,
    }));
}

/// `fetch-smart` — one smart fetch cycle now (SPEC-011): every usable
/// mailbox's retro window is widened one-shot to cover everything since its
/// last successful fetch plus the 30-minute margin. `data/config.json` is
/// never written. The JSON output is a superset of `fetch run`: per-mailbox
/// `retroHoursUsed`/`widened` plus `touchedConversations` — the files the
/// agent should read and summarize for the user.
pub fn smart() {
    let data_dir = resolve_data_dir();
    let result = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt.block_on(fetcher::run_cycle_smart(&data_dir)),
        Err(e) => {
            let mut r = fetcher::SmartFetchResult::default();
            r.errors.push(e.to_string());
            r
        }
    };
    // Post-cycle baseline per mailbox: the fresh value after a successful
    // cycle, or the previous one after a mailbox-level failure (SPEC-011
    // §11.4).
    let mailboxes: Vec<serde_json::Value> = result
        .mailboxes
        .iter()
        .map(|mb| {
            let status = fetcher::mailbox_status(&data_dir, &mb.id);
            serde_json::json!({
                "id": mb.id,
                "email": mb.email,
                "lastSuccessFetch": status.last_success_fetch,
                "retroHoursUsed": mb.retro_hours_used,
                "widened": mb.widened,
            })
        })
        .collect();
    let touched: Vec<serde_json::Value> = result
        .touched
        .iter()
        .map(|(file, created)| serde_json::json!({"file": file, "created": created}))
        .collect();
    ok(&serde_json::json!({
        "fetched": result.fetched,
        "newConversations": result.new_conversations,
        "errors": result.errors,
        "mailboxes": mailboxes,
        "touchedConversations": touched,
    }));
}
