//! `mailbox list|add|edit|remove|test` (SPEC-009 §9.2).
//!
//! The command tree exists in both build profiles with identical `--help`
//! output (SPEC-008 §8.4). Gating is a runtime quota check: free builds
//! allow exactly one usable mailbox (SPEC-009 §9.1); mutating a gated
//! mailbox fails with `paid_plan_required` and no partial mutation.

use crate::backend::{config, provider};
use crate::cli::{
    APP_PASSWORD_DEPRECATION_WARNING, CliError, SecretInput, fail, ok,
    provider_cli::{fail_resolution, require_add_args, resolve_for_mutation},
    resolve_data_dir,
};

pub fn list() {
    let data_dir = resolve_data_dir();
    // Fresh install: no config → empty list (SPEC-006 §6.4).
    let cfg = match config::load_status(&data_dir) {
        config::LoadStatus::Loaded(c) => c,
        config::LoadStatus::Missing => config::AppConfig::initial(),
        config::LoadStatus::Quarantined(path) => fail(
            CliError::Backend,
            format!("config was corrupt and quarantined at {}", path.display()),
        ),
        config::LoadStatus::Error(e) => fail(CliError::Backend, e),
    };
    let mailboxes: Vec<serde_json::Value> = cfg
        .mailboxes
        .iter()
        .enumerate()
        .map(|(i, m)| {
            serde_json::json!({
                "id": m.id,
                "provider": m.provider,
                "email": m.email,
                "enabled": m.enabled,
                "gated": cfg.is_gated(i),
                "fetchIntervalHours": config::schedule_json(m.fetch_interval_hours),
                "fetchRetroHours": config::schedule_json(m.fetch_retro_hours),
            })
        })
        .collect();
    ok(&serde_json::json!({ "mailboxes": mailboxes }));
}

pub fn add(
    email: &str,
    secret: SecretInput,
    provider_id: Option<&str>,
    interval: Option<f64>,
    retro: Option<f64>,
) {
    let data_dir = resolve_data_dir();
    let _lock = config::lock(&data_dir).unwrap_or_else(|e| fail(CliError::Backend, e));
    // Lazy creation (SPEC-001 §1.1): a missing config.json starts fresh.
    let mut cfg = match config::load_status(&data_dir) {
        config::LoadStatus::Loaded(c) => c,
        config::LoadStatus::Missing => config::AppConfig::initial(),
        config::LoadStatus::Quarantined(path) => fail(
            CliError::Backend,
            format!("config was corrupt and quarantined at {}", path.display()),
        ),
        config::LoadStatus::Error(e) => fail(CliError::Backend, e),
    };
    // Quota gate (SPEC-009 §9.1/§9.2): free builds allow exactly one mailbox.
    if cfg.mailboxes.len() >= provider::mailbox_quota() {
        fail(
            CliError::PaidPlanRequired,
            format!(
                "Only {} mailbox{} is available in the free plan.",
                provider::mailbox_quota(),
                if provider::mailbox_quota() == 1 {
                    ""
                } else {
                    "es"
                }
            ),
        );
    }
    let email = email.trim().to_owned();
    let app_password = secret.value.as_deref().unwrap_or("");
    require_add_args(&email, app_password);
    let spec = match provider::resolve_provider(&email, provider_id) {
        Ok(spec) => spec,
        Err(e) => fail_resolution(e),
    };
    let mut mb = config::ImapMailboxConfig::new(spec.id, &email, app_password);
    mb.fetch_interval_hours =
        config::clamp_schedule_hours(interval.unwrap_or(mb.fetch_interval_hours));
    mb.fetch_retro_hours = config::clamp_schedule_hours(retro.unwrap_or(mb.fetch_retro_hours));
    cfg.mailboxes.push(mb);
    if let Err(e) = config::save(&data_dir, &cfg) {
        fail(CliError::Backend, e);
    }
    let mut payload = serde_json::json!({
        "ok": true,
        "note": "a running daemon picks up the new mailbox on its next cycle",
    });
    if secret.legacy_flag_used {
        payload["warning"] = serde_json::json!(APP_PASSWORD_DEPRECATION_WARNING);
    }
    ok(&payload);
}

/// Resolve a mailbox index by id; gated mailboxes fail with
/// `paid_plan_required` on mutating commands (SPEC-009 §9.2).
fn resolve_mutatable(cfg: &config::AppConfig, id: &str) -> usize {
    let Some(idx) = cfg.mailbox_by_id(id) else {
        fail(CliError::Backend, format!("mailbox not found: {id}"));
    };
    if cfg.is_gated(idx) {
        fail(
            CliError::PaidPlanRequired,
            "This mailbox is gated in the free plan (only 1 mailbox is usable).".to_owned(),
        );
    }
    idx
}

pub fn edit(
    id: &str,
    email: Option<&str>,
    secret: SecretInput,
    interval: Option<f64>,
    retro: Option<f64>,
    enabled: Option<bool>,
    provider_id: Option<&str>,
) {
    let data_dir = resolve_data_dir();
    let _lock = config::lock(&data_dir).unwrap_or_else(|e| fail(CliError::Backend, e));
    let mut cfg = match config::load_status(&data_dir) {
        config::LoadStatus::Loaded(c) => c,
        config::LoadStatus::Missing => config::AppConfig::initial(),
        config::LoadStatus::Quarantined(path) => fail(
            CliError::Backend,
            format!("config was corrupt and quarantined at {}", path.display()),
        ),
        config::LoadStatus::Error(e) => fail(CliError::Backend, e),
    };
    let idx = resolve_mutatable(&cfg, id);
    let (current_email, current_provider) = {
        let mb = &cfg.mailboxes[idx];
        (mb.email.clone(), mb.provider.clone())
    };
    let mut next_provider = provider::provider_spec(&current_provider);
    if email.is_some() || provider_id.is_some() {
        let email_to_resolve = email
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or(&current_email);
        next_provider = Some(
            match resolve_for_mutation(
                email_to_resolve,
                provider_id,
                (provider_id.is_none() && !current_provider.is_empty())
                    .then_some(current_provider.as_str()),
            ) {
                Ok(spec) => spec,
                Err(e) => fail_resolution(e),
            },
        );
    }
    let mb = &mut cfg.mailboxes[idx];
    let mut email_changed = false;
    if let Some(new_email) = email.map(|e| e.trim()).filter(|e| !e.is_empty()) {
        email_changed = config::set_email_preserving_id(mb, new_email);
    }
    if let Some(p) = secret.value.as_deref().filter(|p| !p.trim().is_empty()) {
        mb.app_password = p.to_owned();
    }
    if let Some(n) = interval {
        mb.fetch_interval_hours = config::clamp_schedule_hours(n);
    }
    if let Some(n) = retro {
        mb.fetch_retro_hours = config::clamp_schedule_hours(n);
    }
    if let Some(on) = enabled {
        mb.enabled = on;
    }
    if let Some(spec) = next_provider {
        mb.provider = spec.id.to_owned();
    }
    if let Err(e) = config::save(&data_dir, &cfg) {
        fail(CliError::Backend, e);
    }
    if email_changed
        && let Err(e) =
            crate::backend::fetcher::reset_dedup_for_email_change(&data_dir, &cfg.mailboxes[idx].id)
    {
        fail(CliError::Backend, e);
    }
    let mut payload = serde_json::json!({
        "ok": true,
        "note": "a running daemon picks up the change on its next cycle",
    });
    if secret.legacy_flag_used {
        payload["warning"] = serde_json::json!(APP_PASSWORD_DEPRECATION_WARNING);
    }
    ok(&payload);
}

pub fn remove(id: &str) {
    let data_dir = resolve_data_dir();
    let _lock = config::lock(&data_dir).unwrap_or_else(|e| fail(CliError::Backend, e));
    let mut cfg = match config::load_status(&data_dir) {
        config::LoadStatus::Loaded(c) => c,
        config::LoadStatus::Missing => config::AppConfig::initial(),
        config::LoadStatus::Quarantined(path) => fail(
            CliError::Backend,
            format!("config was corrupt and quarantined at {}", path.display()),
        ),
        config::LoadStatus::Error(e) => fail(CliError::Backend, e),
    };
    let idx = resolve_mutatable(&cfg, id);
    cfg.mailboxes.remove(idx);
    // Conversation files and fetch indexes are left in place (SPEC-009 §9.1:
    // removal never deletes data; the user cleans up manually).
    if let Err(e) = config::save(&data_dir, &cfg) {
        fail(CliError::Backend, e);
    }
    ok(&serde_json::json!({ "ok": true }));
}

/// `mailbox test <id>` — connectivity diagnostic (SPEC-009 §9.2): TLS
/// connect + authenticate + SELECT, no fetching, no state changes. Free for
/// all mailboxes, including gated ones. Never leaks the password (SPEC-004).
pub fn test(id: &str) {
    let data_dir = resolve_data_dir();
    let cfg = match config::load_status(&data_dir) {
        config::LoadStatus::Loaded(c) => c,
        config::LoadStatus::Missing => config::AppConfig::initial(),
        config::LoadStatus::Quarantined(path) => fail(
            CliError::Backend,
            format!("config was corrupt and quarantined at {}", path.display()),
        ),
        config::LoadStatus::Error(e) => fail(CliError::Backend, e),
    };
    let Some(idx) = cfg.mailbox_by_id(id) else {
        fail(CliError::Backend, format!("mailbox not found: {id}"));
    };
    let mb = cfg.mailboxes[idx].clone();
    let Some(spec) = provider::provider_spec(&mb.provider) else {
        test_fail(id, "mailbox_not_found", "unsupported provider");
    };
    // SPEC-004 §4.9.5: an undecryptable credential gets a distinct error
    // code naming the mailbox and the reason (different machine vs
    // corrupted) — checked before the generic incomplete-credentials guard.
    if let Some(err) = mb.secret_error.filter(|_| mb.app_password.is_empty()) {
        test_fail(
            id,
            CliError::CredentialReentry.code(),
            &format!("mailbox {id}: {}", err.reason()),
        );
    }
    if mb.email.is_empty() || mb.app_password.is_empty() {
        test_fail(
            id,
            "mailbox_not_found",
            "mailbox has incomplete credentials",
        );
    }

    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => test_fail(id, "imap_unreachable", &e.to_string()),
    };
    let started = std::time::Instant::now();
    let outcome = rt.block_on(async {
        use crate::backend::imap::{self, ImapClient};
        type Tls = ImapClient<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;
        let mut client = match Tls::connect(spec.host, spec.port).await {
            Ok(c) => c,
            Err(_) => return Err(("imap_unreachable", "could not connect to the IMAP server")),
        };
        if let Err(e) = client.login(&mb.email, &mb.app_password).await {
            // Classified code only — never echo raw server auth payloads
            // (SPEC-004). The logged detail stays server-side.
            let _ = e;
            return Err((
                "imap_auth_failed",
                "authentication rejected the stored app password",
            ));
        }
        // SELECT INBOX, falling back to LIST when INBOX is renamed/absent
        // (SPEC-009 §9.2). Raw server errors are not surfaced.
        if client.select("INBOX").await.is_err() {
            let listed = client.list("", "*").await;
            let inbox_listed = listed.is_ok_and(|r| imap::list_response_has_inbox(&r));
            if !inbox_listed {
                return Err(("mailbox_not_found", "INBOX could not be selected"));
            }
        }
        let _ = client.logout().await;
        Ok(())
    });
    let latency_ms = started.elapsed().as_millis() as u64;
    match outcome {
        Ok(()) => ok(&serde_json::json!({
            "mailbox": mb.id,
            "email": mb.email,
            "status": "ok",
            "latencyMs": latency_ms,
        })),
        Err((code, message)) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "mailbox": mb.id,
                    "status": "error",
                    "error": code,
                    "message": message,
                })
            );
            std::process::exit(1);
        }
    }
}

/// Emit the `mailbox test` error contract (SPEC-009 §9.2) and exit non-zero.
fn test_fail(id: &str, code: &str, message: &str) -> ! {
    eprintln!(
        "{}",
        serde_json::json!({
            "mailbox": id,
            "status": "error",
            "error": code,
            "message": message,
        })
    );
    std::process::exit(1);
}
