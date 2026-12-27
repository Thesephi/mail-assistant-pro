//! Real-mailbox regression suite (SPEC-013): one live fetch cycle per
//! provider enabled via environment variables, against the actual IMAP
//! servers. This is the gate for logic updates that touch mail setup or
//! fetch logic (AGENTS.md, Acceptance Gate): the suite **passes** when
//! every enabled provider's cycle *returns successfully* — new mail or
//! none, the criterion is a completed cycle, not a message count.
//!
//! Extensibility (SPEC-013 §13.2): enabling another provider is one entry
//! in `PROVIDERS` plus two env vars on the test machine —
//! `MAIL_ASSISTANT_PRO_<SEGMENT>_EMAIL` and
//! `MAIL_ASSISTANT_PRO_<SEGMENT>_APP_PASSWORD`. Providers whose env vars
//! are absent are skipped with a note, so the suite stays green on
//! machines without credentials. Credentials are never printed, logged,
//! or written outside the per-run temp data dir (SPEC-004).

use mail_assistant_pro::backend::{config, fetcher};
use std::path::PathBuf;
use std::time::Duration;

/// Registry of regression-testable providers: `(provider id, env segment)`.
/// The segment uppercases into the env-var prefix
/// `MAIL_ASSISTANT_PRO_<SEGMENT>_{EMAIL,APP_PASSWORD}`. Adding a provider
/// (e.g. `("icloud", "ICLOUD")`) is the only code change needed.
const PROVIDERS: &[(&str, &str)] = &[
    ("gmail", "GMAIL"),
    // The Lark provider id is `lark`; its credential env segment is
    // `LARK_MAIL` (machine convention, not derived from the provider id).
    ("lark", "LARK_MAIL"),
];

/// A healthy cycle completes in seconds; this bound turns a protocol
/// regression (e.g. a stalled read loop) into a test failure instead of a
/// hung suite.
const CYCLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Both credential env vars present and non-empty, or `None`.
fn credentials(segment: &str) -> Option<(String, String)> {
    let email = std::env::var(format!("MAIL_ASSISTANT_PRO_{segment}_EMAIL")).ok()?;
    let password = std::env::var(format!("MAIL_ASSISTANT_PRO_{segment}_APP_PASSWORD")).ok()?;
    if email.trim().is_empty() || password.trim().is_empty() {
        return None;
    }
    Some((email, password))
}

/// Isolated temp data dir (never the real `data/`, which holds live
/// credentials): the cycle writes its fetch index and conversation files
/// here, and everything is removed afterwards.
fn temp_data_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "map-regression-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        tag
    ));
    std::fs::create_dir_all(&dir).expect("create temp data dir");
    dir
}

fn cleanup(dir: &PathBuf) {
    let _ = std::fs::remove_dir_all(dir);
}

/// One cycle per enabled provider. A cycle counts as successful when the
/// fetcher completed the window and stamped `lastSuccessFetch` (SPEC-011
/// §11.4 semantics: per-message errors don't invalidate the cycle;
/// connect/login/select/search failures do).
#[test]
fn regression_fetch_each_enabled_provider() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let mut ran = 0usize;
    for (provider_id, segment) in PROVIDERS {
        let Some((email, app_password)) = credentials(segment) else {
            eprintln!(
                "regression: provider `{provider_id}` not configured \
                 (MAIL_ASSISTANT_PRO_{segment}_EMAIL / _APP_PASSWORD absent) — skipped"
            );
            continue;
        };
        ran += 1;
        let dir = temp_data_dir(provider_id);
        let mb = config::ImapMailboxConfig::new(provider_id, &email, &app_password);
        let cycle = rt.block_on(async {
            tokio::time::timeout(CYCLE_TIMEOUT, fetcher::run_cycle_with(&dir, &mb)).await
        });
        let result = match cycle {
            Ok(result) => result,
            Err(_) => {
                cleanup(&dir);
                panic!(
                    "regression: provider `{provider_id}` fetch cycle did not complete \
                     within {}s (protocol stall?)",
                    CYCLE_TIMEOUT.as_secs()
                );
            }
        };
        // Success signal (SPEC-011 §11.4): the cycle ran to completion.
        let status = fetcher::mailbox_status(&dir, &mb.id);
        let succeeded = status.last_success_fetch.is_some();
        let errors = result.errors.clone();
        cleanup(&dir);
        assert!(
            succeeded,
            "regression: provider `{provider_id}` fetch cycle failed: {errors:?}"
        );
        // New mail or none: both pass. Surface per-message errors for
        // visibility without failing the gate on them.
        eprintln!(
            "regression: provider `{provider_id}` ok \
             (fetched={}, newConversations={}, perMessageErrors={})",
            result.fetched,
            result.new_conversations,
            errors.len()
        );
        if !errors.is_empty() {
            eprintln!("regression: per-message errors: {errors:?}");
        }
    }
    if ran == 0 {
        // No credentials on this machine: every provider skipped (SPEC-013
        // §13.1.5). The suite passes; the skip notes above are the proof.
        eprintln!("regression: no provider configured — all skipped");
    }
}
