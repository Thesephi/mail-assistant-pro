//! `config get` / `config set` (SPEC-006 §6.4).
//!
//! `set` operates on the first (usable) mailbox — the multi-mailbox CLI is
//! `mailbox edit` (SPEC-009 §9.2).

use crate::backend::config;
use crate::cli::{
    APP_PASSWORD_DEPRECATION_WARNING, CliError, SecretInput, fail, ok,
    provider_cli::{fail_resolution, resolve_for_mutation},
    resolve_data_dir,
};

pub fn get() {
    let data_dir = resolve_data_dir();
    // Fresh install: the redacted view of a missing config is an empty
    // mailboxes array, not an error (SPEC-006 §6.4).
    let c = match config::load_status(&data_dir) {
        config::LoadStatus::Loaded(c) => c,
        config::LoadStatus::Missing => config::AppConfig::initial(),
        config::LoadStatus::Quarantined(path) => fail(
            CliError::Backend,
            format!("config was corrupt and quarantined at {}", path.display()),
        ),
        config::LoadStatus::Error(e) => fail(CliError::Backend, e),
    };
    ok(&c.redacted_view());
}

pub fn set(
    email: &str,
    secret: SecretInput,
    interval: Option<f64>,
    retro: Option<f64>,
    provider_id: Option<&str>,
) {
    let data_dir = resolve_data_dir();
    let _lock = config::lock(&data_dir).unwrap_or_else(|e| fail(CliError::Backend, e));
    // Lazy creation (SPEC-001 §1.1): a missing config.json starts fresh.
    // SPEC-017 §17.3: a corrupt config is quarantined and surfaced, not overwritten.
    let mut cfg = match config::load_status(&data_dir) {
        config::LoadStatus::Loaded(c) => c,
        config::LoadStatus::Missing => config::AppConfig::initial(),
        config::LoadStatus::Quarantined(path) => fail(
            CliError::Backend,
            format!("config was corrupt and quarantined at {}", path.display()),
        ),
        config::LoadStatus::Error(e) => fail(CliError::Backend, e),
    };
    // SPEC-012 §12.4: a fresh placeholder starts without a provider. The
    // email address is resolved before any in-memory mutation or the first
    // config write, so a rejected fresh-install command leaves no config.json.
    if cfg.mailboxes.is_empty() {
        cfg.mailboxes
            .push(config::ImapMailboxConfig::new("", "", ""));
    }
    let email = email.trim().to_owned();
    let existing_provider = cfg
        .first_mailbox()
        .map(|m| m.provider.clone())
        .unwrap_or_default();
    // SPEC-012 §12.4 permits `config set --email ""` as the unconfigured
    // placeholder; that blank is not a resolvable address.
    let next_provider = if email.is_empty() {
        String::new()
    } else {
        match resolve_for_mutation(
            &email,
            provider_id,
            (!existing_provider.is_empty()).then_some(existing_provider.as_str()),
        ) {
            Ok(spec) => spec.id.to_owned(),
            Err(e) => fail_resolution(e),
        }
    };
    // Blank / omitted app password preserves the stored secret (SPEC-006 §6.4).
    let new_app_password = match secret.value.as_deref() {
        Some(p) if !p.trim().is_empty() => Some(p.to_owned()),
        _ => None,
    };
    let mb = cfg.first_mailbox_mut().unwrap();
    let email_changed = config::set_email_preserving_id(mb, &email);
    mb.provider = next_provider;
    if let Some(p) = new_app_password {
        mb.app_password = p;
    }
    if let Some(n) = interval {
        mb.fetch_interval_hours = config::clamp_schedule_hours(n);
    }
    if let Some(n) = retro {
        mb.fetch_retro_hours = config::clamp_schedule_hours(n);
    }
    if let Err(e) = config::save(&data_dir, &cfg) {
        fail(CliError::Backend, e);
    }
    if email_changed
        && !cfg.mailboxes[0].email.is_empty()
        && let Err(e) =
            crate::backend::fetcher::reset_dedup_for_email_change(&data_dir, &cfg.mailboxes[0].id)
    {
        fail(CliError::Backend, e);
    }
    let mut payload = serde_json::json!({
        "ok": true,
        "note": "a running daemon picks up the new schedule on its next cycle",
    });
    if secret.legacy_flag_used {
        payload["warning"] = serde_json::json!(APP_PASSWORD_DEPRECATION_WARNING);
    }
    ok(&payload);
}
