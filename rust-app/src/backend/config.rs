//! Mailbox configuration (SPEC-001 §1.4, SPEC-012 §12.6): one schema for
//! both build profiles, atomic 0600 writes, secret redaction for
//! `config get` (SPEC-006 §6.4). Legacy single-`gmail` configs fail to
//! deserialize; a malformed config is quarantined under SPEC-017 §17.3 rather
//! than silently overwritten.
//!
//! SPEC-004 §4.9: secret fields (`appPassword`, `llmApiKey`) are encrypted
//! at rest under a machine-bound key. [`load`] decrypts in memory, [`save`]
//! encrypts — the two functions are the only secret serialization seam
//! (§4.9.5 step 5).

use serde::{Deserialize, Serialize};

use super::crypto;
use super::lock::FileLock;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

use super::provider;
use super::provider::ProviderError;
use super::write_atomic;

fn default_true() -> bool {
    true
}

/// One configured mailbox (SPEC-001 §1.4, SPEC-012 §12.6). Field names keep
/// the camelCase JSON shape; one generic IMAP umbrella covers every
/// registry provider (all v1 providers share `email` + `appPassword`). The
/// flat shape becomes a serde-tagged union only when a provider requires
/// different fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImapMailboxConfig {
    /// Stable mailbox id: first 16 hex chars of SHA-256(lowercased email).
    /// Immutable once set — it salts conversation filenames (SPEC-003 §3.2)
    /// and keys the fetch index (SPEC-002 §2.3).
    pub id: String,
    /// Provider id, validated against the registry (SPEC-002 §2.1).
    /// `""` is the SPEC-012 §12.4 placeholder (unconfigured mailbox).
    pub provider: String,
    pub email: String,
    pub app_password: String,
    /// Fetch cadence in **fractional** hours (SPEC-001 §1.3, SPEC-002 §2.2).
    /// Integral values serialize without a trailing `.0`, so integer-era
    /// configs round-trip unchanged.
    #[serde(
        default = "default_interval",
        deserialize_with = "hours_floor",
        serialize_with = "hours_json"
    )]
    pub fetch_interval_hours: f64,
    /// Retro window in **fractional** hours (SPEC-001 §1.3). Sub-hour
    /// windows are enforced by the fetcher's exact `Date` cutoff because
    /// IMAP `SINCE` is day-granular (SPEC-002 §2.2).
    #[serde(
        default = "default_retro",
        deserialize_with = "hours_floor",
        serialize_with = "hours_json"
    )]
    pub fetch_retro_hours: f64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_model: Option<String>,
    /// SPEC-004 §4.9.4 — first 16 hex chars of SHA-256 of the machine ID
    /// that encrypted the stored secrets. Diagnostic metadata only (never
    /// key material); rewritten to the current machine on every save.
    #[serde(default)]
    pub machine_fingerprint: String,
    /// SPEC-004 §4.9.5 — set when a stored secret failed to decrypt. Never
    /// serialized: recomputed on every [`load`].
    #[serde(skip)]
    pub secret_error: Option<SecretError>,
}

/// SPEC-004 §4.9.5 — why a stored secret could not be decrypted. GCM alone
/// cannot distinguish these; the `machineFingerprint` comparison does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretError {
    /// The envelope was encrypted under a different machine key: the config
    /// was copied/moved to another machine, or the machine ID changed.
    DifferentMachine,
    /// The envelope is well-formed but the bytes are corrupted or tampered.
    Corrupted,
}

impl SecretError {
    /// Human-readable reason for the §4.9.5 re-entry prompt. Contains no
    /// secret material and no machine identifier — safe for logs, CLI, and
    /// GUI (§4.2).
    pub fn reason(&self) -> &'static str {
        match self {
            SecretError::DifferentMachine => {
                "stored credential was created on a different machine — re-enter it in the app"
            }
            SecretError::Corrupted => {
                "stored credential is malformed or corrupted — re-enter it in the app"
            }
        }
    }
}

fn default_interval() -> f64 {
    DEFAULT_INTERVAL_HOURS
}
fn default_retro() -> f64 {
    DEFAULT_RETRO_HOURS
}

/// Smallest accepted schedule window/cadence in hours (SPEC-001 §1.3):
/// 0.05 h = 3 minutes. The daemon loop polls every 60 s, so anything finer
/// has no effect.
pub const MIN_SCHEDULE_HOURS: f64 = 0.05;
pub const DEFAULT_INTERVAL_HOURS: f64 = 1.0;
pub const DEFAULT_RETRO_HOURS: f64 = 24.0;

/// Clamp a schedule value into the accepted range (SPEC-001 §1.3): NaN or
/// anything below the floor becomes the floor. Used on deserialize so a
/// hand-edited config is never an error, and on every write path.
pub fn clamp_schedule_hours(v: f64) -> f64 {
    let rounded = (v * 100.0).round() / 100.0;
    if !rounded.is_finite() || rounded < MIN_SCHEDULE_HOURS {
        MIN_SCHEDULE_HOURS
    } else {
        rounded
    }
}

/// Deserialize a schedule field, clamping sub-floor / non-finite values
/// (SPEC-001 §1.4 "Float fields"). Legacy integer JSON (`24`) is accepted.
fn hours_floor<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(|v| {
        // A non-numeric value (null, string) is not a number of hours: it
        // clamps to the floor rather than failing the whole config.
        clamp_schedule_hours(v.as_f64().unwrap_or(f64::NAN))
    })
}

/// Number for a schedule field in ad-hoc JSON output (redacted view,
/// `mailbox list`): integral values stay integral.
pub fn schedule_json(v: f64) -> serde_json::Value {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        serde_json::json!(v as i64)
    } else {
        serde_json::json!(v)
    }
}

/// Serialize integral values as integers (`24`, not `24.0`) so re-saving an
/// integer-era config produces a byte-identical file (SPEC-001 AC #11).
fn hours_json<S>(v: &f64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    if v.fract() == 0.0 && v.abs() < 1e15 {
        serializer.serialize_i64(*v as i64)
    } else {
        serializer.serialize_f64(*v)
    }
}

/// Stable mailbox id (SPEC-001 §1.4): first 16 lowercase hex chars of the
/// SHA-256 of the lowercased, trimmed email address.
pub fn mailbox_id(email: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(email.trim().to_lowercase().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// SPEC-001 §1.4: a mailbox id is the first 16 lowercase hex chars of the
/// SHA-256 of the lowercased email. Ids are interpolated into filesystem
/// paths (`data/fetch-index-<id>.json`, its `.lock`, quarantine names), so
/// every path sink validates the shape before use — a hand-edited config
/// can never redirect reads/writes outside `data/` (SPEC-004 §4.4 boundary,
/// mirroring the conversation-name guard in `tracker::is_valid_conversation_name`).
pub fn is_valid_mailbox_id(id: &str) -> bool {
    id.len() == 16
        && id
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Assign an email while preserving the immutable mailbox id (SPEC-001 §1.4).
///
/// A placeholder whose id is still the hash of the empty address receives its
/// initial real-email id. Once a mailbox has a real id, later email changes —
/// including a transition through an empty/unconfigured address — preserve it.
/// Returns whether the email value changed.
pub fn set_email_preserving_id(mb: &mut ImapMailboxConfig, email: &str) -> bool {
    let changed = mb.email != email;
    if !email.is_empty() && mb.id == mailbox_id("") {
        mb.id = mailbox_id(email);
    }
    mb.email = email.to_owned();
    changed
}

impl ImapMailboxConfig {
    /// Build a mailbox for `provider_id` (SPEC-012 §12.6). The provider id is
    /// stored verbatim; `""` is the unconfigured placeholder (§12.4).
    pub fn new(provider_id: &str, email: &str, app_password: &str) -> Self {
        let email = email.trim().to_owned();
        Self {
            id: mailbox_id(&email),
            provider: provider_id.to_owned(),
            email,
            app_password: app_password.into(),
            fetch_interval_hours: DEFAULT_INTERVAL_HOURS,
            fetch_retro_hours: DEFAULT_RETRO_HOURS,
            enabled: true,
            llm_base_url: None,
            llm_api_key: None,
            llm_model: None,
            // SPEC-004 §4.9.4: filled in by save() from the current machine.
            machine_fingerprint: String::new(),
            secret_error: None,
        }
    }

    /// Whether this mailbox's provider is registered (SPEC-002 §2.1).
    pub fn provider_supported(&self) -> bool {
        provider::provider_spec(&self.provider).is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default)]
    pub mailboxes: Vec<ImapMailboxConfig>,
}

impl AppConfig {
    /// Fresh-install shape: no mailboxes (SPEC-001 §1.1 — lazy creation).
    pub fn initial() -> Self {
        Self {
            locale: None,
            mailboxes: Vec::new(),
        }
    }

    pub fn first_mailbox(&self) -> Option<&ImapMailboxConfig> {
        self.mailboxes.first()
    }

    pub fn first_mailbox_mut(&mut self) -> Option<&mut ImapMailboxConfig> {
        self.mailboxes.first_mut()
    }

    pub fn mailbox_by_id(&self, id: &str) -> Option<usize> {
        self.mailboxes.iter().position(|m| m.id == id)
    }

    /// Indices of mailboxes this build may *use* (SPEC-009 §9.1): the first
    /// `mailbox_quota()` entries. Everything past the quota is `gated`.
    pub fn usable_indices(&self) -> Vec<usize> {
        (0..self.mailboxes.len().min(provider::mailbox_quota())).collect()
    }

    /// Whether the mailbox at `index` is gated in this build (SPEC-009 §9.1).
    pub fn is_gated(&self, index: usize) -> bool {
        provider::mailbox_is_gated(index)
    }

    /// Redacted view for `config get` — the `mailboxes` array with secrets
    /// (`appPassword`, `llmApiKey`) omitted entirely, never masked.
    pub fn redacted_view(&self) -> serde_json::Value {
        let mailboxes: Vec<serde_json::Value> = self
            .mailboxes
            .iter()
            .enumerate()
            .map(|(i, m)| {
                serde_json::json!({
                    "id": m.id,
                    "provider": m.provider,
                    "email": m.email,
                    // Integral values stay integers in JSON (SPEC-001 §1.4
                    // "Float fields") — same rule as the serialized config.
                    "fetchIntervalHours": schedule_json(m.fetch_interval_hours),
                    "fetchRetroHours": schedule_json(m.fetch_retro_hours),
                    "enabled": m.enabled,
                    "llmBaseUrl": m.llm_base_url,
                    "llmModel": m.llm_model,
                    "gated": self.is_gated(i),
                })
            })
            .collect();
        serde_json::json!({
            "mailboxes": mailboxes,
        })
    }
}

pub fn config_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("config.json")
}

/// Exclusive lock for config read-modify-write cycles (SPEC-017 §17.1).
pub fn lock(data_dir: &Path) -> Result<FileLock, String> {
    FileLock::acquire(&data_dir.join("config.lock")).map_err(|e| e.to_string())
}

/// Outcome of loading `config.json` (SPEC-017 §17.3).
#[derive(Debug)]
pub enum LoadStatus {
    Loaded(AppConfig),
    Missing,
    Quarantined(std::path::PathBuf),
    Error(String),
}

/// Read-only config peek for startup, scheduling, and status paths.
///
/// This function never quarantines or mutates the filesystem. Callers that
/// must surface corrupt-file recovery should use [`load_status`].
pub fn load(data_dir: &Path) -> Option<AppConfig> {
    let raw = fs::read_to_string(config_path(data_dir)).ok()?;
    let mut cfg: AppConfig = serde_json::from_str(&raw).ok()?;
    let current_fp = crypto::machine_fingerprint();
    for mb in &mut cfg.mailboxes {
        let stored_pw = std::mem::take(&mut mb.app_password);
        // Read-only peek does not mutate or quarantine; an explicit
        // load_status caller handles recovery and re-entry state.
        match decrypt_stored(&stored_pw, "appPassword", &mb.id) {
            Decrypted::Plain(p) => mb.app_password = p,
            Decrypted::Unset => mb.app_password = stored_pw,
            Decrypted::Plaintext => return None,
            Decrypted::Failed => {
                mb.secret_error = Some(classify_secret_error(
                    &mb.machine_fingerprint,
                    current_fp.as_deref(),
                ));
                mb.app_password = String::new();
            }
        }
        if let Some(stored_key) = mb.llm_api_key.take() {
            mb.llm_api_key = match decrypt_stored(&stored_key, "llmApiKey", &mb.id) {
                Decrypted::Plain(p) => Some(p),
                Decrypted::Unset => Some(stored_key),
                Decrypted::Plaintext => return None,
                Decrypted::Failed => None,
            };
        }
    }
    Some(cfg)
}

/// Load config with explicit corrupt-file recovery (SPEC-017 §17.3).
///
/// A malformed config is quarantined rather than silently treated as a fresh
/// install. Callers that need to surface the error should use this function;
/// [`load`] keeps the historical `Option` shape for read-only/internal paths.
pub fn load_status(data_dir: &Path) -> LoadStatus {
    let path = config_path(data_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LoadStatus::Missing,
        Err(e) => {
            return LoadStatus::Error(format!("config read failed: {e}"));
        }
    };
    // SPEC-004 §4.9: secrets on disk are `v1.` envelopes. A non-empty secret
    // field that is not an envelope makes the config an unrecognized shape.
    // SPEC-017 §17.3: that file is quarantined, not silently overwritten.
    let mut cfg: AppConfig = match serde_json::from_str(&raw) {
        Ok(cfg) => cfg,
        Err(e) => {
            return match super::quarantine_file(&path, "config.corrupt", "json", 5) {
                Ok(quarantined) => LoadStatus::Quarantined(quarantined),
                Err(qe) => LoadStatus::Error(format!(
                    "config is invalid ({e}); quarantine also failed: {qe}"
                )),
            };
        }
    };

    let current_fp = crypto::machine_fingerprint();
    for mb in &mut cfg.mailboxes {
        let stored_pw = std::mem::take(&mut mb.app_password);
        match decrypt_stored(&stored_pw, "appPassword", &mb.id) {
            Decrypted::Plain(p) => mb.app_password = p,
            Decrypted::Unset => mb.app_password = stored_pw,
            Decrypted::Plaintext => {
                return match super::quarantine_file(&path, "config.corrupt", "json", 5) {
                    Ok(quarantined) => LoadStatus::Quarantined(quarantined),
                    Err(qe) => LoadStatus::Error(format!(
                        "config contains a legacy plaintext secret; quarantine also failed: {qe}"
                    )),
                };
            }
            Decrypted::Failed => {
                mb.secret_error = Some(classify_secret_error(
                    &mb.machine_fingerprint,
                    current_fp.as_deref(),
                ));
                mb.app_password = String::new();
            }
        }
        if let Some(stored_key) = mb.llm_api_key.take() {
            mb.llm_api_key = match decrypt_stored(&stored_key, "llmApiKey", &mb.id) {
                Decrypted::Plain(p) => Some(p),
                Decrypted::Unset => Some(stored_key),
                Decrypted::Plaintext => {
                    return match super::quarantine_file(&path, "config.corrupt", "json", 5) {
                        Ok(quarantined) => LoadStatus::Quarantined(quarantined),
                        Err(qe) => LoadStatus::Error(format!(
                            "config contains a legacy plaintext secret; quarantine also failed: {qe}"
                        )),
                    };
                }
                Decrypted::Failed => None,
            };
        }
    }
    LoadStatus::Loaded(cfg)
}

/// Outcome of decrypting one stored secret field (§4.9.4/§4.9.6).
enum Decrypted {
    /// Envelope decrypted to plaintext.
    Plain(String),
    /// Unset (empty) secret — stored as the empty string, unencrypted.
    Unset,
    /// Non-empty value without the envelope prefix: a pre-§4.9 plaintext
    /// secret → the config is an unrecognized shape (§4.9.6).
    Plaintext,
    /// Well-formed envelope that failed to decrypt (§4.9.5).
    Failed,
}

fn decrypt_stored(stored: &str, field: &str, mailbox_id: &str) -> Decrypted {
    if stored.is_empty() {
        return Decrypted::Unset;
    }
    if !crypto::is_envelope(stored) {
        return Decrypted::Plaintext;
    }
    match crypto::decrypt(stored, field, mailbox_id) {
        Ok(p) => Decrypted::Plain(p),
        Err(_) => Decrypted::Failed,
    }
}

/// §4.9.5 step 1: fingerprint mismatch → "created on a different machine";
/// match → "malformed or corrupted". An unverifiable current fingerprint
/// (machine ID unavailable) classifies as a different machine — the only
/// actionable outcome is re-entry either way.
fn classify_secret_error(stored_fp: &str, current_fp: Option<&str>) -> SecretError {
    match current_fp {
        Some(cur) if cur == stored_fp => SecretError::Corrupted,
        _ => SecretError::DifferentMachine,
    }
}

/// Save with 0600 and an atomic rename (SPEC-006 §6.8).
///
/// SPEC-004 §4.9.5 step 5: re-encryption is centralized here — every write
/// path (`config set`, `mailbox add/edit`, GUI forms, deep links) goes
/// through [`save`]/[`load`], so no path can write a decrypted secret back
/// to disk. Non-empty secrets are encrypted into `v1.` envelopes under the
/// current machine key; unset (empty) secrets stay empty (§4.9.4).
pub fn save(data_dir: &Path, config: &AppConfig) -> Result<(), String> {
    // Every write path clamps schedule fields (SPEC-001 §1.3): a GUI or CLI
    // caller can never persist a sub-floor or NaN cadence.
    let mut config = config.clone();
    for mb in &mut config.mailboxes {
        mb.fetch_interval_hours = clamp_schedule_hours(mb.fetch_interval_hours);
        mb.fetch_retro_hours = clamp_schedule_hours(mb.fetch_retro_hours);
        let has_secret =
            !mb.app_password.is_empty() || mb.llm_api_key.as_deref().is_some_and(|k| !k.is_empty());
        if has_secret {
            mb.machine_fingerprint = crypto::machine_fingerprint()
                .ok_or("machine identifier unavailable — cannot encrypt secrets")?;
            if !mb.app_password.is_empty() {
                mb.app_password = crypto::encrypt(&mb.app_password, "appPassword", &mb.id)?;
            }
            if let Some(key) = mb.llm_api_key.clone().filter(|k| !k.is_empty()) {
                mb.llm_api_key = Some(crypto::encrypt(&key, "llmApiKey", &mb.id)?);
            }
        }
    }
    let json = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    let _ = fs::create_dir_all(data_dir);
    write_atomic(&config_path(data_dir), &json, 0o600).map_err(|e| e.to_string())
}

pub fn exists(data_dir: &Path) -> bool {
    config_path(data_dir).exists()
}

/// Update the email in the first mailbox, creating one if it doesn't exist.
/// This mirrors `config set` behaviour (SPEC-006 §6.4 + §6.13). The mailbox
/// id is immutable once a real address has been assigned (SPEC-001 §1.4).
///
/// SPEC-012 §12.4: the new address is re-detected first (no explicit
/// provider on this path); a detected provider replaces the stored one, a
/// known-unsupported domain is rejected without writing anything, and an
/// unknown domain keeps the stored provider (custom domains). Detection runs
/// **before** any in-memory mutation, and a rejected change never creates
/// `config.json`. An empty address is not an address change: it persists the
/// unconfigured mailbox (provider stays as stored), which the fetcher skips.
pub fn update_email(data_dir: &Path, email: &str) -> Result<AppConfig, ProviderError> {
    let _lock = lock(data_dir).map_err(|message| ProviderError::Persistence { message })?;
    let mut cfg = match load_status(data_dir) {
        LoadStatus::Loaded(c) => c,
        LoadStatus::Missing => AppConfig::initial(),
        LoadStatus::Quarantined(path) => {
            return Err(ProviderError::Persistence {
                message: format!("config was corrupt and quarantined at {}", path.display()),
            });
        }
        LoadStatus::Error(e) => return Err(ProviderError::Persistence { message: e }),
    };
    // Detection runs before any in-memory mutation (§12.4); an empty address
    // never enters detection — it stores the unconfigured mailbox.
    let email = email.trim().to_owned();
    let provider = if email.is_empty() {
        None
    } else {
        match provider::detect_provider(&email) {
            provider::DomainMatch::Supported(spec) => Some(spec.id.to_owned()),
            provider::DomainMatch::KnownUnsupported(domain) => {
                return Err(ProviderError::Unsupported {
                    domain: domain.to_owned(),
                });
            }
            provider::DomainMatch::Unknown => {
                let existing = cfg
                    .first_mailbox()
                    .map(|m| m.provider.clone())
                    .unwrap_or_default();
                if existing.is_empty() {
                    // Unconfigured mailbox + no explicit provider → rejected.
                    let domain = email.rsplit_once('@').map_or("", |(_, d)| d);
                    let domain = domain.strip_suffix('.').unwrap_or(domain);
                    return Err(ProviderError::Unsupported {
                        domain: domain.to_ascii_lowercase(),
                    });
                }
                None
            }
        }
    };
    if cfg.mailboxes.is_empty() {
        cfg.mailboxes.push(ImapMailboxConfig::new("", "", ""));
    }
    let mb = cfg.first_mailbox_mut().unwrap();
    let email_changed = set_email_preserving_id(mb, &email);
    if let Some(provider) = provider {
        mb.provider = provider;
    }
    save(data_dir, &cfg).map_err(|message| ProviderError::Persistence { message })?;
    if email_changed && !cfg.mailboxes[0].email.is_empty() {
        super::fetcher::reset_dedup_for_email_change(data_dir, &cfg.mailboxes[0].id)
            .map_err(|message| ProviderError::Persistence { message })?;
    }
    Ok(cfg)
}

/// Update the app-password in the first mailbox, creating one if it doesn't exist.
/// This mirrors `config set` behaviour (SPEC-006 §6.4 + §6.13).
pub fn update_app_password(data_dir: &Path, app_password: &str) -> Result<AppConfig, String> {
    let _lock = lock(data_dir)?;
    let mut cfg = match load_status(data_dir) {
        LoadStatus::Loaded(c) => c,
        LoadStatus::Missing => AppConfig::initial(),
        LoadStatus::Quarantined(path) => {
            return Err(format!(
                "config was corrupt and quarantined at {}",
                path.display()
            ));
        }
        LoadStatus::Error(e) => return Err(e),
    };
    if cfg.mailboxes.is_empty() {
        cfg.mailboxes.push(ImapMailboxConfig::new("", "", ""));
    }
    let mb = cfg.first_mailbox_mut().unwrap();
    // Persist verbatim, including spaces (SPEC-001 §1.3); LOGIN quoting in
    // the IMAP client (SPEC-002 §2.1) keeps spaced tokens a single argument.
    mb.app_password = app_password.to_owned();
    save(data_dir, &cfg)?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("map-spec012-config-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fresh(dir: &std::path::Path) {
        std::fs::remove_dir_all(dir).ok();
        std::fs::create_dir_all(dir).unwrap();
    }

    // SPEC-012 §12.6 / AC #10: the JSON shape is unchanged by the rename.
    #[test]
    fn mailbox_json_key_set_is_unchanged() {
        crate::backend::crypto::set_machine_key_override(Some("spec012-config-test"));
        let mb = ImapMailboxConfig::new("gmail", "u@gmail.com", "pw");
        let value = serde_json::to_value(&mb).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "appPassword",
                "email",
                "enabled",
                "fetchIntervalHours",
                "fetchRetroHours",
                "id",
                "machineFingerprint",
                "provider",
            ]
        );
        crate::backend::crypto::set_machine_key_override(None);
    }

    #[test]
    fn new_stores_provider_verbatim() {
        let mb = ImapMailboxConfig::new("lark", "  u@larkoffice.com ", "pw");
        assert_eq!(mb.provider, "lark");
        assert_eq!(mb.email, "u@larkoffice.com");
        assert_eq!(mb.id, mailbox_id("u@larkoffice.com"));
        let placeholder = ImapMailboxConfig::new("", "", "");
        assert_eq!(placeholder.provider, "");
        assert!(!placeholder.provider_supported());
    }

    // SPEC-012 §12.4: a supported new address switches the provider.
    #[test]
    fn update_email_switches_provider_for_detected_domain() {
        crate::backend::crypto::set_machine_key_override(Some("spec012-config-test"));
        let dir = temp_dir("switch");
        let mut cfg = AppConfig::initial();
        cfg.mailboxes
            .push(ImapMailboxConfig::new("yahoo", "old@yahoo.com", "pw"));
        save(&dir, &cfg).unwrap();

        let old_id = cfg.first_mailbox().unwrap().id.clone();
        let cfg = update_email(&dir, "new@gmail.com").unwrap();
        assert_eq!(cfg.first_mailbox().unwrap().provider, "gmail");
        let loaded = load(&dir).unwrap();
        assert_eq!(loaded.first_mailbox().unwrap().provider, "gmail");
        assert_eq!(loaded.first_mailbox().unwrap().email, "new@gmail.com");
        assert_eq!(loaded.first_mailbox().unwrap().id, old_id);
        assert_eq!(loaded.first_mailbox().unwrap().app_password, "pw");
        fresh(&dir);
        crate::backend::crypto::set_machine_key_override(None);
    }

    // SPEC-012 §12.4: a known-unsupported domain is rejected without a write.
    #[test]
    fn update_email_rejects_known_unsupported_without_writing() {
        crate::backend::crypto::set_machine_key_override(Some("spec012-config-test"));
        let dir = temp_dir("unsupported");
        let mut cfg = AppConfig::initial();
        cfg.mailboxes
            .push(ImapMailboxConfig::new("gmail", "old@gmail.com", "pw"));
        save(&dir, &cfg).unwrap();
        let before = std::fs::read(config_path(&dir)).unwrap();

        let err = update_email(&dir, "user@outlook.com").unwrap_err();
        assert_eq!(
            err,
            ProviderError::Unsupported {
                domain: "outlook.com".into()
            }
        );
        let after = std::fs::read(config_path(&dir)).unwrap();
        assert_eq!(before, after, "rejected change must not touch config.json");

        // The in-memory state was never mutated either (a reload shows gmail).
        assert_eq!(
            load(&dir).unwrap().first_mailbox().unwrap().provider,
            "gmail"
        );
        fresh(&dir);
        crate::backend::crypto::set_machine_key_override(None);
    }

    // SPEC-012 §12.4: an unknown domain keeps the explicitly bound provider.
    #[test]
    fn update_email_unknown_domain_keeps_provider() {
        crate::backend::crypto::set_machine_key_override(Some("spec012-config-test"));
        let dir = temp_dir("custom");
        let mut cfg = AppConfig::initial();
        cfg.mailboxes.push(ImapMailboxConfig::new(
            "fastmail",
            "old@mycompany.com",
            "pw",
        ));
        save(&dir, &cfg).unwrap();

        let cfg = update_email(&dir, "new@mycompany.com").unwrap();
        assert_eq!(cfg.first_mailbox().unwrap().provider, "fastmail");
        assert_eq!(
            load(&dir).unwrap().first_mailbox().unwrap().provider,
            "fastmail"
        );
        fresh(&dir);
        crate::backend::crypto::set_machine_key_override(None);
    }

    // SPEC-012 §12.4/§12.5: fresh install + unknown domain + no explicit
    // provider is rejected and config.json is never created.
    #[test]
    fn update_email_fresh_install_unknown_domain_creates_nothing() {
        crate::backend::crypto::set_machine_key_override(Some("spec012-config-test"));
        let dir = temp_dir("fresh-unknown");
        assert!(!exists(&dir));

        let err = update_email(&dir, "someone@mycompany.com").unwrap_err();
        assert_eq!(
            err,
            ProviderError::Unsupported {
                domain: "mycompany.com".into()
            }
        );
        assert!(!exists(&dir), "rejection must not create config.json");
        fresh(&dir);
        crate::backend::crypto::set_machine_key_override(None);
    }

    // SPEC-012 §12.4: fresh install + supported domain works (placeholder
    // provider "" is replaced by detection).
    #[test]
    fn update_email_fresh_install_supported_domain() {
        crate::backend::crypto::set_machine_key_override(Some("spec012-config-test"));
        let dir = temp_dir("fresh-supported");
        let cfg = update_email(&dir, "x@icloud.com").unwrap();
        assert_eq!(cfg.first_mailbox().unwrap().provider, "icloud");
        assert_eq!(
            load(&dir).unwrap().first_mailbox().unwrap().provider,
            "icloud"
        );
        fresh(&dir);
        crate::backend::crypto::set_machine_key_override(None);
    }
}
