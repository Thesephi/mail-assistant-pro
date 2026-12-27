//! Fixture tests for the backend (SPEC-006 §6.10): config I/O (including
//! lazy creation and legacy shapes), IMAP protocol parser, MIME text
//! extraction, classification rules, summary/filename derivation,
//! quoted-content dedup.

use mail_assistant_pro::backend::{
    classify, config, crypto, fetcher, imap, mime, provider, summarize, tracker, write_atomic,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// Isolated temp data dir (never the real `data/`, which holds live
/// credentials).
fn temp_data_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "map-test-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        tag
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn cleanup(dir: &PathBuf) {
    let _ = fs::remove_dir_all(dir);
}

/// Daemon lifecycle tests spawn real processes and exercise OS file locks.
/// Serialize them so temporary-file / process pressure cannot turn an expected
/// free-lock probe into a flaky failure. The mutex is recovered after a panic.
static DAEMON_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn daemon_test_guard() -> std::sync::MutexGuard<'static, ()> {
    DAEMON_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Config I/O
// ---------------------------------------------------------------------------

#[test]
fn config_save_load_roundtrip_and_mode() {
    // SPEC-004 AC #17: fixed injected test key — never the real machine
    // identifier.
    crypto::set_machine_key_override(Some("roundtrip-test-machine"));
    let dir = temp_data_dir("config");
    let cfg = config::AppConfig {
        locale: None,
        mailboxes: vec![config::ImapMailboxConfig::new(
            "gmail",
            "user@example.com",
            "abcdefghijklmnop",
        )],
    };
    config::save(&dir, &cfg).expect("save");

    let mode = fs::metadata(dir.join("config.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "config.json must be 0600");

    // SPEC-004 §4.9.4: the secret exists on disk only as a `v1.` envelope,
    // alongside the machine fingerprint diagnostic.
    let raw = fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(
        !raw.contains("abcdefghijklmnop"),
        "plaintext secret on disk"
    );
    assert!(
        raw.contains("\"appPassword\": \"v1."),
        "secret envelope missing"
    );
    assert!(raw.contains("machineFingerprint"), "fingerprint missing");

    let loaded = config::load(&dir).expect("load");
    let mb = loaded.first_mailbox().expect("mailbox");
    assert_eq!(mb.email, "user@example.com");
    assert_eq!(mb.app_password, "abcdefghijklmnop");
    assert_eq!(mb.fetch_interval_hours, 1.0);
    assert_eq!(mb.fetch_retro_hours, 24.0);
    cleanup(&dir);
}

#[test]
fn config_get_redacts_secrets() {
    let dir = temp_data_dir("redact");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "u@example.com", "supersecret");
    mb.llm_api_key = Some("sk-supersecret".into());
    cfg.mailboxes.push(mb);

    let view = cfg.redacted_view().to_string();
    assert!(
        !view.contains("supersecret"),
        "secrets must be omitted: {view}"
    );
    assert!(!view.contains("appPassword"));
    assert!(!view.contains("llmApiKey"));
    assert!(view.contains("u@example.com"));
    assert!(view.contains("fetchIntervalHours"));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// Lazy creation + legacy shapes (SPEC-001 §1.1 — no auth gate, no migration)
// ---------------------------------------------------------------------------

#[test]
fn missing_config_loads_as_none_and_initial_is_empty() {
    let dir = temp_data_dir("lazy");
    assert!(config::load(&dir).is_none(), "no file → None");
    let cfg = config::AppConfig::initial();
    assert!(cfg.mailboxes.is_empty());
    assert!(cfg.locale.is_none());
    cleanup(&dir);
}

#[test]
fn legacy_auth_block_in_config_json_is_ignored() {
    // An old config.json carrying the removed `auth` object still loads:
    // serde ignores unknown fields, and the saved shape no longer contains
    // it (SPEC-001 §1.1/§1.4 — no migration code). Secrets use the §4.9
    // envelope format — a plaintext-secret config is an unrecognized shape
    // (§4.9.6), so the fixture is a real save with the block injected.
    crypto::set_machine_key_override(Some("legacy-test-machine"));
    let dir = temp_data_dir("legacy");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "user@example.com",
        "abcdefghijklmnop",
    ));
    config::save(&dir, &cfg).expect("save");
    let path = dir.join("config.json");
    let raw = fs::read_to_string(&path).unwrap();
    let mutated = raw.replacen(
        "{",
        r#"{"auth": { "username": "alice", "password": "wonderland-1234" },"#,
        1,
    );
    fs::write(&path, mutated).expect("write legacy config");
    let loaded = config::load(&dir).expect("legacy config loads");
    let mb = loaded.first_mailbox().unwrap();
    assert_eq!(mb.email, "user@example.com");
    assert_eq!(mb.app_password, "abcdefghijklmnop");

    // Re-saving drops the legacy block entirely.
    config::save(&dir, &loaded).expect("re-save");
    let raw = fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(!raw.contains("auth"), "auth block must not survive a save");
    assert!(!raw.contains("wonderland-1234"));
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// SPEC-004 §4.9 — credential encryption at rest (machine-bound)
// ---------------------------------------------------------------------------

#[test]
fn plaintext_secret_config_is_unconfigured() {
    // §4.9.6: a pre-§4.9 config (plaintext secret) is an unrecognized
    // shape → None → the user re-enters via the GUI. No migration code.
    let dir = temp_data_dir("plaintext");
    fs::write(
        dir.join("config.json"),
        r#"{"mailboxes":[{"id":"abc","provider":"gmail","email":"u@example.com","appPassword":"plaintext-secret","machineFingerprint":"0123456789abcdef"}]}"#,
    )
    .unwrap();
    assert!(config::load(&dir).is_none());
    cleanup(&dir);
}

#[test]
fn decrypt_failure_on_another_machine_reports_different_machine() {
    crypto::set_machine_key_override(Some("machine-A"));
    let dir = temp_data_dir("diffmachine");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "u@example.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();

    // The config now sits on a *different* machine (different key): the
    // fingerprint no longer matches, the secret is treated as missing, and
    // the diagnostic says so (§4.9.5 step 1).
    crypto::set_machine_key_override(Some("machine-B"));
    let loaded = config::load(&dir).expect("config still loads");
    let mb = loaded.first_mailbox().unwrap();
    assert_eq!(
        mb.app_password, "",
        "undecryptable secret is treated as missing"
    );
    assert_eq!(mb.secret_error, Some(config::SecretError::DifferentMachine));
    // Non-secret fields remain usable (§4.9.5 step 3).
    assert_eq!(mb.email, "u@example.com");
    assert_eq!(mb.fetch_interval_hours, 1.0);
    cleanup(&dir);
}

#[test]
fn decrypt_failure_on_same_machine_reports_corrupted() {
    crypto::set_machine_key_override(Some("machine-A"));
    let dir = temp_data_dir("corrupt");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "u@example.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();

    // Tamper with one base64 character inside the envelope while the
    // fingerprint stays this machine's → classified as corrupted (§4.9.5).
    let path = dir.join("config.json");
    let raw = fs::read_to_string(&path).unwrap();
    let needle = "\"appPassword\": \"";
    let start = raw.find(needle).unwrap() + needle.len();
    let pos = start + 5; // inside the base64url payload, past "v1."
    let c = raw.as_bytes()[pos];
    let repl = if c == b'A' { 'B' } else { 'A' };
    let mutated = format!("{}{}{}", &raw[..pos], repl, &raw[pos + 1..]);
    fs::write(&path, mutated).unwrap();

    let loaded = config::load(&dir).expect("config still loads");
    let mb = loaded.first_mailbox().unwrap();
    assert_eq!(mb.app_password, "");
    assert_eq!(mb.secret_error, Some(config::SecretError::Corrupted));
    cleanup(&dir);
}

#[test]
fn llm_api_key_is_encrypted_at_rest() {
    crypto::set_machine_key_override(Some("llm-test-machine"));
    let dir = temp_data_dir("llmkey");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "u@example.com", "pw");
    mb.llm_base_url = Some("https://llm.example/v1".into());
    mb.llm_api_key = Some("sk-secret-key-42".into());
    mb.llm_model = Some("test-model".into());
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).unwrap();

    let raw = fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(
        !raw.contains("sk-secret-key-42"),
        "plaintext LLM key on disk"
    );
    let loaded = config::load(&dir).expect("load");
    assert_eq!(
        loaded.first_mailbox().unwrap().llm_api_key.as_deref(),
        Some("sk-secret-key-42")
    );
    cleanup(&dir);
}

#[test]
fn fetch_cycle_reports_reentry_error_for_undecryptable_credential() {
    // §4.9.5 step 2/3: a dedicated fetch error names the mailbox and the
    // reason; no IMAP attempt is made for that mailbox.
    crypto::set_machine_key_override(Some("machine-A"));
    let dir = temp_data_dir("reentry");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "u@example.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();
    crypto::set_machine_key_override(Some("machine-B"));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle(&dir));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].contains("u@example.com"));
    assert!(
        result.errors[0].contains("different machine"),
        "{}",
        result.errors[0]
    );
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// Single-mailbox fetch cycle (SPEC-001 §1.3, v0.24)
// ---------------------------------------------------------------------------

#[test]
fn fetch_one_missing_config_reports_explicit_error() {
    // A fresh install has no config.json: "Fetch now" must say so, never
    // return a silent empty success.
    let dir = temp_data_dir("fetchone-missing");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_one(&dir, 0));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(
        result.errors[0].contains("no mailbox configuration"),
        "{}",
        result.errors[0]
    );
    cleanup(&dir);
}

#[test]
fn fetch_one_stale_index_reports_explicit_error() {
    // The mailbox was removed (or the index never existed): an explicit
    // error, never a silent no-op.
    crypto::set_machine_key_override(Some("fetchone-stale"));
    let dir = temp_data_dir("fetchone-stale");
    let cfg = config::AppConfig::initial();
    config::save(&dir, &cfg).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_one(&dir, 3));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(
        result.errors[0].contains("mailbox no longer exists"),
        "{}",
        result.errors[0]
    );
    cleanup(&dir);
}

#[test]
fn fetch_one_disabled_mailbox_reports_explicit_error() {
    crypto::set_machine_key_override(Some("fetchone-disabled"));
    let dir = temp_data_dir("fetchone-disabled");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "u@example.com", "pw");
    mb.enabled = false;
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_one(&dir, 0));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(
        result.errors[0].contains("mailbox is disabled"),
        "{}",
        result.errors[0]
    );
    cleanup(&dir);
}

#[test]
fn fetch_one_unconfigured_mailbox_reports_explicit_error() {
    // SPEC-012 §12.4 placeholder shape: empty email/provider. The all-
    // mailbox cycle skips these silently; the single-mailbox path must
    // explain why nothing happened.
    crypto::set_machine_key_override(Some("fetchone-unconfigured"));
    let dir = temp_data_dir("fetchone-unconfigured");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes
        .push(config::ImapMailboxConfig::new("", "", ""));
    config::save(&dir, &cfg).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_one(&dir, 0));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(
        result.errors[0].contains("mailbox is not configured"),
        "{}",
        result.errors[0]
    );
    cleanup(&dir);
}

#[test]
fn fetch_one_unsupported_provider_reports_explicit_error() {
    crypto::set_machine_key_override(Some("fetchone-provider"));
    let dir = temp_data_dir("fetchone-provider");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "u@example.com", "pw");
    mb.provider = "outlook".to_owned();
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_one(&dir, 0));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(
        result.errors[0].contains("unsupported provider"),
        "{}",
        result.errors[0]
    );
    cleanup(&dir);
}

#[test]
fn fetch_one_reports_reentry_error_for_undecryptable_credential() {
    // SPEC-004 §4.9.5 parity with the all-mailbox cycle: an undecryptable
    // credential yields the dedicated reason and never an IMAP attempt.
    crypto::set_machine_key_override(Some("fetchone-machine-A"));
    let dir = temp_data_dir("fetchone-reentry");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "u@example.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();
    crypto::set_machine_key_override(Some("fetchone-machine-B"));
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_one(&dir, 0));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(
        result.errors[0].contains("different machine"),
        "{}",
        result.errors[0]
    );
    cleanup(&dir);
}

#[test]
fn fetch_one_does_not_touch_other_mailboxes() {
    // SPEC-001 §1.3 (v0.24): a single-mailbox cycle records nothing for the
    // other configured mailboxes. Index 0 is unconfigured (explicit error),
    // index 1 is a valid gmail mailbox — the cycle must stop at index 0's
    // error and leave index 1's fetch index untouched. (No IMAP connection
    // is attempted for either: index 0 fails validation first.)
    crypto::set_machine_key_override(Some("fetchone-isolation"));
    let dir = temp_data_dir("fetchone-isolation");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes
        .push(config::ImapMailboxConfig::new("", "", ""));
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "other@example.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_one(&dir, 0));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    // The second mailbox's fetch index must not exist.
    let other = cfg.mailboxes[1].id.clone();
    assert!(
        fetcher::mailbox_status(&dir, &other).last_fetch.is_none(),
        "single-mailbox fetch must not record a cycle for other mailboxes"
    );
    cleanup(&dir);
}

#[test]
fn garbage_config_loads_as_unconfigured() {
    let dir = temp_data_dir("garbage");
    fs::write(dir.join("config.json"), "{ not json").unwrap();
    // Read-only peek returns None without mutating the filesystem.
    assert!(config::load(&dir).is_none());
    assert!(dir.join("config.json").exists());
    cleanup(&dir);
}

#[test]
fn corrupt_config_explicit_load_quarantines_with_0600() {
    let dir = temp_data_dir("garbage-quarantine");
    let path = dir.join("config.json");
    fs::write(&path, "{ not json").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    match config::load_status(&dir) {
        config::LoadStatus::Quarantined(quarantined) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&quarantined).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600);
            }
        }
        other => panic!("expected quarantine, got {other:?}"),
    }
    assert!(!path.exists());
    cleanup(&dir);
}

#[test]
fn quarantine_retention_caps_at_five() {
    let dir = temp_data_dir("quarantine-retention");
    let source = dir.join("config.json");
    for _ in 0..7 {
        write_atomic(&source, "{ not json", 0o600).unwrap();
        mail_assistant_pro::backend::quarantine_file(&source, "config.corrupt", "json", 5).unwrap();
    }
    let quarantines: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("config.corrupt-")
        })
        .collect();
    assert_eq!(quarantines.len(), 5);
    cleanup(&dir);
}

#[test]
fn corrupt_index_record_cycle_reports_dedup_reset() {
    let dir = temp_data_dir("index-record-corrupt");
    // SPEC-001 §1.4: mailbox ids are 16 lowercase hex chars — the fetcher's
    // path-safety guard (SPEC-004 §4.4) rejects anything else.
    let id = "0123456789abcdef";
    fs::write(dir.join(format!("fetch-index-{id}.json")), "{ not json").unwrap();
    let result = serde_json::json!({"fetched": 0, "newConversations": 0, "errors": []});
    let err = fetcher::record_cycle(&dir, id, &result, None, true).unwrap_err();
    assert!(err.contains("dedup state was reset"), "{err}");
    assert!(err.contains("quarantined"), "{err}");
    let quarantines: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(&format!("fetch-index-{id}.corrupt-"))
        })
        .collect();
    assert_eq!(quarantines.len(), 1);
    cleanup(&dir);
}

#[test]
fn corrupt_conversation_files_are_not_overwritten() {
    let dir = temp_data_dir("conversation-corrupt");
    let conv = dir.join("conversations");
    fs::create_dir_all(&conv).unwrap();
    let name = tracker::compute_file_name("broken", "mailbox-id");
    let path = conv.join(&name);

    for content in ["", "not a conversation\n"] {
        fs::write(&path, content).unwrap();
        let email = tracker::FetchedEmail {
            from_name: "Alice".into(),
            from_addr: "alice@example.com".into(),
            to: vec![],
            cc: vec![],
            bcc: vec![],
            date: "2026-12-26T00:00:00Z".into(),
            subject: "broken".into(),
            body: "body".into(),
        };
        let result = tracker::add_email_to_conversation(
            &dir,
            &email,
            "mailbox-id",
            "user@example.com",
            &summarize::heuristic_summarize,
            None,
        );
        assert!(result.is_err(), "{content:?}: {result:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
    }
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// IMAP protocol parser (recorded transcripts)
// ---------------------------------------------------------------------------

#[test]
fn imap_parse_login_ok() {
    let input = "* OK Gmail IMAP4rev1 service ready A1 LOGIN\r\nA1 OK Login completed\r\n";
    let (resp, rest) = imap::parse_response(input, "A1").expect("parse");
    assert_eq!(resp.status, "OK");
    assert_eq!(rest, "");
    assert_eq!(resp.untagged.len(), 1);
}

#[test]
fn imap_parse_select_and_trailing() {
    let input = "* 5 EXISTS\r\n* OK [UIDVALIDITY 1234]\r\nA2 OK SELECT completed\r\nNEXT LINE\r\n";
    let (resp, rest) = imap::parse_response(input, "A2").expect("parse");
    assert_eq!(resp.status, "OK");
    assert_eq!(rest, "NEXT LINE\r\n");
}

#[test]
fn imap_parse_no_completion_is_error() {
    let input = "* 1 FETCH (UID 1)\r\n";
    let err = imap::parse_response(input, "A3").unwrap_err();
    assert!(err.contains("did not complete"), "{err}");
}

#[test]
fn imap_parse_search_uids() {
    let input = "* SEARCH 101 102 103\r\nA4 OK SEARCH completed\r\n";
    let (resp, _rest) = imap::parse_response(input, "A4").expect("parse");
    assert_eq!(resp.command, "*");
    let mut uids = Vec::new();
    for line in &resp.untagged {
        // parse_response keeps the `* ` untagged prefix; strip it before
        // looking for the SEARCH section (the network client strips it the
        // same way).
        let body = line.strip_prefix("* ").unwrap_or(line);
        if let Some(rest) = body.strip_prefix("SEARCH") {
            for t in rest.split_whitespace() {
                if let Ok(n) = t.parse::<u32>() {
                    uids.push(n);
                }
            }
        }
    }
    assert_eq!(uids, vec![101, 102, 103]);
}

#[test]
fn imap_extract_fetch_with_literals() {
    // Real Gmail-style FETCH (real wire format): the metadata line ends
    // with the first `{N}` marker; the header literal follows; the second
    // section keyword + marker continue after the literal; `)` closes.
    let header = "From: Sender <sender@example.com>\r\nSubject: Hello world\r\nMessage-Id: <m1@example.com>\r\n";
    let text = "Hi there.\r\n\r\nBest";
    let hs = header.len();
    let ts = text.len();
    let full = format!(
        "* 1 FETCH (UID 42 XGM LABELS (\"CATEGORY_PERSONAL\") BODY[HEADER] {{{hs}}}\r\n{header}BODY[TEXT] {{{ts}}}\r\n{text}\r\n)\r\nA5 OK Fetch completed\r\n"
    );
    let (resp, _rest) = imap::parse_response(&full, "A5").expect("parse");
    let fetches = imap::extract_fetches(&resp);
    assert_eq!(fetches.len(), 1, "one FETCH result");
    let f = &fetches[0];
    assert_eq!(f.uid, 42, "UID parsed from the FETCH section list");
    assert_eq!(f.header, header.as_bytes(), "header literal byte-exact");
    assert_eq!(f.text, text.as_bytes(), "text literal byte-exact");
    // `split_literals` is gone; the raw metadata keeps the label list as
    // sent. `parse_labels` yields the label string.
    assert_eq!(f.labels_raw.as_deref(), Some(r#"("CATEGORY_PERSONAL")"#));
    assert_eq!(
        imap::parse_labels(f.labels_raw.as_deref().unwrap()),
        vec!["CATEGORY_PERSONAL".to_owned()]
    );
}

#[test]
fn imap_parse_labels() {
    assert_eq!(
        imap::parse_labels(r#"(\Important "CATEGORY_PERSONAL")"#),
        vec![r"\Important".to_owned(), "CATEGORY_PERSONAL".to_owned()]
    );
    assert_eq!(
        imap::parse_labels(r#"("CATEGORY_PROMOTIONS")"#),
        vec!["CATEGORY_PROMOTIONS".to_owned()]
    );
    assert_eq!(imap::parse_labels(""), Vec::<String>::new());
}

#[test]
fn imap_since_criteria_shape() {
    let crit = imap::since_criteria(24.0);
    assert!(crit.starts_with("SINCE "), "{crit}");
    // Format is d-Mon-YYYY (IMAP date).
    let date = crit.strip_prefix("SINCE ").unwrap();
    let re = regex::Regex::new(r"^\d{2}-(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)-\d{4}$")
        .unwrap();
    assert!(re.is_match(date), "bad date format: {date}");
}

#[test]
fn imap_parse_unterminated_completion_is_incomplete() {
    // A read chunk can end exactly at the completion line with no trailing
    // newline yet. The parser must report "did not complete" so the client
    // reads more data instead of slicing past the end of the buffer (the
    // `start byte index N is out of bounds for string of length N-1` panic).
    let input = "* 5 EXISTS\r\n* OK [UIDVALIDITY 1234]\r\nA6 OK Fetch completed";
    let err = imap::parse_response(input, "A6").unwrap_err();
    assert!(err.contains("did not complete"), "{err}");
    // Once the line is terminated, the same block parses normally.
    let (resp, rest) = imap::parse_response(&format!("{input}\r\n"), "A6").expect("parse");
    assert_eq!(resp.status, "OK");
    assert_eq!(resp.text, "Fetch completed");
    assert_eq!(rest, "");
}

#[test]
fn imap_parse_partial_tagged_line_not_misread() {
    // Chunk boundary mid-tagged-line: `A6 BAD` alone used to parse as a
    // completed BAD response with empty text (the bare "IMAP BAD:" error
    // shown in the UI). It must be treated as incomplete instead.
    let err = imap::parse_response("A6 BAD", "A6").unwrap_err();
    assert!(err.contains("did not complete"), "{err}");
    // A status token cut mid-word is likewise not a completion.
    let err = imap::parse_response("A6 O", "A6").unwrap_err();
    assert!(err.contains("did not complete"), "{err}");
}

#[test]
fn imap_error_text_from_tagged_line() {
    // Gmail puts the failure reason on the tagged line; the client must
    // surface it instead of an empty message.
    let input = "* NO [ALERT] something\r\nA7 BAD Error with item BODY.PEEK[TEXT]\r\n";
    let (resp, _rest) = imap::parse_response(input, "A7").expect("parse");
    assert_eq!(resp.status, "BAD");
    assert_eq!(resp.text, "Error with item BODY.PEEK[TEXT]");
}

#[test]
fn imap_parse_large_buffer_ending_at_completion_no_panic() {
    // Regression for the out-of-bounds panic on a ~200 KB FETCH buffer that
    // ends exactly at an unterminated completion line.
    let mut input = String::with_capacity(220_000);
    for n in 0..4_000 {
        input.push_str(&format!(
            "* {n} FETCH (UID {n} BODY.PEEK[HEADER] {{128}} XGM LABELS (\"CATEGORY_PERSONAL\"))\r\npayload line {n}\r\n"
        ));
    }
    input.push_str("A8 OK Fetch completed"); // no trailing newline yet
    let err = imap::parse_response(&input, "A8").unwrap_err();
    assert!(err.contains("did not complete"), "{err}");
    // Same buffer once terminated parses cleanly with the full remainder.
    input.push_str("\r\n");
    let (resp, rest) = imap::parse_response(&input, "A8").expect("parse");
    assert_eq!(resp.status, "OK");
    assert_eq!(rest, "");
    assert!(resp.untagged.len() >= 8_000, "all lines kept");
}

// ---------------------------------------------------------------------------
// MIME header parsing
// ---------------------------------------------------------------------------

#[test]
fn mime_parse_headers_basic() {
    let raw = b"From: Alice <alice@example.com>\r\nTo: bob@example.com, Carol <carol@example.com>\r\nSubject: =?UTF-8?B?VGVzdCBzdWJqZWN0?= meeting\r\nDate: Mon, 15 Nov 2026 10:30:00 +0100\r\nMessage-Id: <msg-1@example.com>\r\n";
    let mail = mime::parse_headers(raw);
    assert_eq!(mail.from_name, "Alice");
    assert_eq!(mail.from_addr, "alice@example.com");
    assert_eq!(mail.message_id, "msg-1@example.com");
    assert_eq!(mail.to.len(), 2);
    assert_eq!(mail.to[0], (String::new(), "bob@example.com".into()));
    assert_eq!(mail.to[1], ("Carol".into(), "carol@example.com".into()));
    assert_eq!(mail.date, "2026-11-15T09:30:00Z");
    assert_eq!(mail.subject, "Test subject meeting");
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

#[test]
fn classify_gmail_labels_strong_signal() {
    let promos = vec!["CATEGORY_PROMOTIONS".to_owned()];
    assert_eq!(
        classify::classify_email(Some(&promos), "gmail", "Hello", "a@example.com"),
        classify::ImportanceCategory::Advertisement
    );
    let social = vec!["CATEGORY_SOCIAL".to_owned()];
    assert_eq!(
        classify::classify_email(Some(&social), "gmail", "Hello", "a@example.com"),
        classify::ImportanceCategory::Social
    );
    let updates = vec!["CATEGORY_UPDATES".to_owned()];
    assert_eq!(
        classify::classify_email(Some(&updates), "gmail", "Hello", "a@example.com"),
        classify::ImportanceCategory::Other
    );
    let important = vec![r"\Important".to_owned()];
    assert_eq!(
        classify::classify_email(Some(&important), "gmail", "Hello", "a@example.com"),
        classify::ImportanceCategory::Important
    );
    let primary = vec!["PRIMARY".to_owned()];
    assert_eq!(
        classify::classify_email(Some(&primary), "gmail", "Hello", "a@example.com"),
        classify::ImportanceCategory::Important
    );
}

#[test]
fn classify_heuristic_fallback() {
    // No labels -> heuristics.
    assert_eq!(
        classify::classify_email(
            None,
            "gmail",
            "Last chance SALE on everything",
            "a@example.com"
        ),
        classify::ImportanceCategory::Advertisement
    );
    assert_eq!(
        classify::classify_email(
            None,
            "gmail",
            "Someone you know invited you to connect",
            "a@example.com"
        ),
        classify::ImportanceCategory::Social
    );
    assert_eq!(
        classify::classify_email(None, "gmail", "Quarterly report", "noreply@linkedin.com"),
        classify::ImportanceCategory::Social
    );
    // No labels + no keyword/domain signal -> important (legacy parity).
    assert_eq!(
        classify::classify_email(None, "gmail", "Quarterly report", "boss@example.com"),
        classify::ImportanceCategory::Important
    );
}

/// Word-boundary + exact-domain hardening: substring keyword matching used
/// to discard legitimate mail ("Q4 sales report" contains "sale"), and
/// substring sender-domain matching let lookalike domains through.
#[test]
fn classify_heuristics_match_whole_words_and_exact_domains() {
    // "sales" is not the keyword "sale" — the mail is tracked.
    assert_eq!(
        classify::classify_email(None, "gmail", "Q4 sales report", "a@example.com"),
        classify::ImportanceCategory::Important
    );
    // A whole-word "sale" still classifies as advertisement.
    assert_eq!(
        classify::classify_email(None, "gmail", "January sale — 50% off", "a@example.com"),
        classify::ImportanceCategory::Advertisement
    );
    // Lookalike sender domain: not a social sender.
    assert_eq!(
        classify::classify_email(None, "gmail", "Hello", "noreply@linkedin.com.evil.example"),
        classify::ImportanceCategory::Important
    );
    // Exact social domain still matches.
    assert_eq!(
        classify::classify_email(None, "gmail", "Hello", "notifications@linkedin.com"),
        classify::ImportanceCategory::Social
    );
}

// ---------------------------------------------------------------------------
// Summary / filename derivation
// ---------------------------------------------------------------------------

#[test]
fn summarize_subject_strips_and_truncates() {
    assert_eq!(tracker::summarize_subject("Re: Q4 planning"), "Q4 planning");
    assert_eq!(tracker::summarize_subject("Fwd: Re: update"), "update");
    assert_eq!(tracker::summarize_subject("Antwort: Antwort: done"), "done");
    assert_eq!(
        tracker::summarize_subject("nothing to strip"),
        "nothing to strip"
    );

    let long = format!("word {}", "x".repeat(55));
    let out = tracker::summarize_subject(&long);
    assert!(out.chars().count() <= 60);
    assert!(out.ends_with(' ') == false);
}

#[test]
fn md5_filename_stable_and_namespaced() {
    // Known md5 vector: md5("") = d41d8cd98f00b204e9800998ecf8427e
    assert_eq!(tracker::md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(tracker::md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
    // SPEC-003 §3.2: filename = md5(summary + "|" + mailboxId).
    let name = tracker::compute_file_name("Q4 planning", "a3f1c9e07b4d2815");
    assert_eq!(
        name,
        format!("{}.md", tracker::md5_hex("Q4 planning|a3f1c9e07b4d2815"))
    );
    // The mailbox salt keeps identical subjects in different mailboxes apart.
    let other = tracker::compute_file_name("Q4 planning", "7d21be04f9c65a38");
    assert_ne!(name, other);
}

#[test]
fn mailbox_id_is_stable_and_lowercase() {
    // SPEC-001 §1.4: id = first 16 hex chars of SHA-256(lowercased email).
    let a = config::mailbox_id("User@Example.COM");
    let b = config::mailbox_id("user@example.com");
    assert_eq!(a, b, "id must be case-insensitive on the email");
    assert_eq!(a.len(), 16);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, config::mailbox_id("other@example.com"));
}

#[test]
fn quota_gating_matches_build_profile() {
    // SPEC-009 §9.1: unregistered policy reads preserve the free default
    // and gate everything past index 0.
    assert_eq!(provider::mailbox_quota(), 1);
    assert!(!provider::mailbox_is_gated(0));
    assert!(provider::mailbox_is_gated(1));
}

// ---------------------------------------------------------------------------
// Body cleaning: QP, entities, boundaries, quoted content
// ---------------------------------------------------------------------------

#[test]
fn dedup_body_strips_mime_artifacts() {
    let body = "--abc123--\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: quoted-printable\r\nreal body line\r\nOn 15 Nov 2026, at 10:30, Alice wrote:\r\n> quoted line\r\n> more quoted\r\n--abc123--\r\n";
    let out = tracker::deduplicate_body(body);
    assert!(out.contains("real body line"), "{out}");
    assert!(!out.contains("Content-Type"), "{out}");
    assert!(!out.contains("quoted line"), "{out}");
    assert!(!out.contains("--abc123"), "{out}");
    assert!(!out.contains("wrote:"), "{out}");
}

#[test]
fn dedup_body_decodes_qp_and_entities() {
    let body = "Price =C2=B420 &amp; tax\nsoft=\nbreak";
    let out = tracker::deduplicate_body(body);
    assert!(out.contains("Price \u{00b4}20 & tax"), "{out}");
    assert!(out.contains("softbreak"), "{out}");
}

#[test]
fn strip_quoted_content_80_percent_rule() {
    let previous = vec!["Hello, this is the original message.".to_owned()];
    let reply = "Thanks, works for me.\n\nOn 15 Nov 2026, at 10:30, Alice wrote:\n> Hello, this is the original message.";
    let out = tracker::strip_quoted_content(reply, &previous);
    // Pure reply: everything but the new line was quoted -> first meaningful line.
    assert!(out.starts_with("Thanks, works for me."), "{out}");
    assert!(!out.contains("original message"), "{out}");
}

#[test]
fn strip_quoted_content_keeps_mixed() {
    // The previous-body line must be longer than 20 chars to be treated as
    // quoted (parity with the legacy `stripQuotedContent` guard).
    let previous = vec!["the original long line from the previous email".to_owned()];
    let mixed =
        "the original long line from the previous email\nnew content here\nanother new line";
    let out = tracker::strip_quoted_content(mixed, &previous);
    assert!(out.contains("new content here"), "{out}");
    assert!(!out.contains("original long line"), "{out}");
}

// ---------------------------------------------------------------------------
// Conversation serialize / deserialize round-trip
// ---------------------------------------------------------------------------

fn sample_conversation() -> tracker::ConversationFile {
    tracker::ConversationFile {
        summary: "Q4 planning".into(),
        mailbox_email: Some("user@example.com".into()),
        mailbox_id: Some("a3f1c9e07b4d2815".into()),
        participants: vec![tracker::Participant {
            name: Some("Alice".into()),
            email: Some("alice@example.com".into()),
            phone: None,
            title: None,
            role: None,
        }],
        emails: vec![tracker::EmailEntry {
            from_formatted: "Alice <alice@example.com>".into(),
            to_formatted: "<bob@example.com>".into(),
            cc_formatted: String::new(),
            bcc_formatted: String::new(),
            date: "2026-11-15T09:30:00Z".into(),
            subject: String::new(),
            body: "First email body.".into(),
        }],
        has_summary: true,
        body_format_v1: true,
    }
}

#[test]
fn conversation_roundtrip_with_summary() {
    let summary = summarize::Summary {
        topic: "Q4 planning".into(),
        status: summarize::SummaryStatus::Open,
        decisions: vec!["Use the new dashboard".into()],
        action_items: vec!["Send the budget by Friday".into()],
        open_questions: vec!["Which region first?".into()],
        short_summary: "Team aligned on the Q4 plan.".into(),
    };
    let md = tracker::serialize_conversation(&sample_conversation(), Some(&summary));
    assert!(md.starts_with("# Q4 planning"), "{md}");
    assert!(md.contains("## Summary"), "{md}");
    assert!(md.contains("- **Status:** open"), "{md}");
    assert!(md.contains("## Email 1"), "{md}");

    let back = tracker::deserialize_conversation(&md);
    assert_eq!(back.summary, "Q4 planning");
    // SPEC-003 §3.3: the mailbox line round-trips.
    assert_eq!(back.mailbox_email.as_deref(), Some("user@example.com"));
    assert_eq!(back.mailbox_id.as_deref(), Some("a3f1c9e07b4d2815"));
    assert_eq!(back.participants.len(), 1);
    assert_eq!(
        back.participants[0].email.as_deref(),
        Some("alice@example.com")
    );
    assert_eq!(back.emails.len(), 1);
    assert!(back.emails[0].body.contains("First email body."));
}

#[test]
fn conversation_roundtrip_without_summary() {
    let data = sample_conversation();
    let md = tracker::serialize_conversation(&data, None);
    assert!(!md.contains("## Summary"));
    let back = tracker::deserialize_conversation(&md);
    assert_eq!(back.has_summary, false);
    assert_eq!(back.emails.len(), 1);
}

// ---------------------------------------------------------------------------
// SPEC-016 email content pipeline
// ---------------------------------------------------------------------------

#[test]
fn mime_selection_prefers_first_plain_and_skips_attachment() {
    let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: MIME\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=outer\r\n\r\n--outer\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nfirst plain body\r\n--outer\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html>second html</html>\r\n--outer\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=secret.bin\r\n\r\nQVRUQUNITUVOVA==\r\n--outer--\r\n";
    let message = mail_parser::MessageParser::new().parse(raw);
    let body = mail_assistant_pro::backend::mime::select_body(message.as_ref())
        .expect("plain part selected");
    assert_eq!(body, "first plain body");
    assert!(!body.contains("second html"));
    assert!(!body.contains("QVRUQUNITUVOVA=="));
}

#[test]
fn mime_selection_falls_back_to_html() {
    let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: HTML\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body>hello html</body></html>\r\n";
    let message = mail_parser::MessageParser::new().parse(raw);
    let body = mail_assistant_pro::backend::mime::select_body(message.as_ref())
        .expect("html part selected");
    assert!(body.contains("hello html"));
}

#[test]
fn headers_parse_cc_and_optional_bcc() {
    let parsed = mail_assistant_pro::backend::mime::parse_headers(
        b"From: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>\r\nCc: Carol <carol@example.com>\r\nSubject: Headers\r\n",
    );
    assert_eq!(
        parsed.cc,
        vec![("Carol".to_owned(), "carol@example.com".to_owned())]
    );
    assert!(parsed.bcc.is_empty());

    let parsed = mail_assistant_pro::backend::mime::parse_headers(
        b"From: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>\r\nBcc: Dave <dave@example.com>\r\nSubject: Headers\r\n",
    );
    assert_eq!(
        parsed.bcc,
        vec![("Dave".to_owned(), "dave@example.com".to_owned())]
    );
}

#[test]
fn conversation_persists_cc_and_bcc_and_merges_participants() {
    let dir = temp_data_dir("spec016-recipients");
    let email = tracker::FetchedEmail {
        from_name: "Alice".into(),
        from_addr: "alice@example.com".into(),
        to: vec![("Bob".into(), "bob@example.com".into())],
        cc: vec![("Carol".into(), "carol@example.com".into())],
        bcc: vec![("Dave".into(), "dave@example.com".into())],
        date: "2026-12-26T00:00:00Z".into(),
        subject: "Recipients".into(),
        body: "Body with recipients.".into(),
    };
    let (file_name, _) = tracker::add_email_to_conversation(
        &dir,
        &email,
        "mailbox-id",
        "user@example.com",
        &summarize::heuristic_summarize,
        None,
    )
    .expect("add email");
    let content = fs::read_to_string(dir.join("conversations").join(&file_name)).unwrap();
    assert!(content.contains(tracker::BODY_FORMAT_V1_MARKER));
    assert!(content.contains("**Cc:** Carol <carol@example.com>"));
    assert!(content.contains("**Bcc:** Dave <dave@example.com>"));

    let back = tracker::deserialize_conversation_checked(&content).expect("valid v1");
    assert_eq!(back.emails[0].cc_formatted, "Carol <carol@example.com>");
    assert_eq!(back.emails[0].bcc_formatted, "Dave <dave@example.com>");
    assert_eq!(back.participants.len(), 4);
    cleanup(&dir);
}

#[tokio::test]
async fn async_conversation_update_uses_awaitable_summarizer() {
    let dir = temp_data_dir("async-tracker");
    let email = tracker::FetchedEmail {
        from_name: "Alice".into(),
        from_addr: "alice@example.com".into(),
        to: vec![("Bob".into(), "bob@example.com".into())],
        cc: vec![],
        bcc: vec![],
        date: "2026-12-26T00:00:00Z".into(),
        subject: "Async summary".into(),
        body: "The revised budget is pending approval.".into(),
    };
    let (file_name, created) = tracker::add_email_to_conversation_async(
        &dir,
        &email,
        "mailbox-id",
        "user@example.com",
        &|conv| Box::pin(std::future::ready(summarize::heuristic_summarize(conv))),
        None,
    )
    .await
    .expect("async add email");
    assert!(created);
    let content = fs::read_to_string(dir.join("conversations").join(&file_name)).unwrap();
    assert!(content.contains("Async summary"));
    let summary_section = content
        .split("## Email 1")
        .next()
        .expect("summary before first email");
    assert!(
        summary_section.contains("pending approval"),
        "summary must include the newly appended email: {summary_section}"
    );

    let mut reply = email.clone();
    reply.from_name = "Bob".into();
    reply.from_addr = "bob@example.com".into();
    reply.to = vec![("Alice".into(), "alice@example.com".into())];
    reply.body = "The launch date is confirmed for Friday.".into();
    let (second_file_name, second_created) = tracker::add_email_to_conversation_async(
        &dir,
        &reply,
        "mailbox-id",
        "user@example.com",
        &|conv| Box::pin(std::future::ready(summarize::heuristic_summarize(conv))),
        None,
    )
    .await
    .expect("async reply");
    assert_eq!(second_file_name, file_name);
    assert!(!second_created);
    let content = fs::read_to_string(dir.join("conversations").join(&file_name)).unwrap();
    let summary_section = content
        .split("## Email 1")
        .next()
        .expect("summary before first email");
    assert!(summary_section.contains("pending approval"));
    assert!(summary_section.contains("confirmed for Friday"));
    assert!(content.contains("## Email 2"));
    cleanup(&dir);
}

#[tokio::test]
async fn tracker_failure_does_not_mark_message_as_seen() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let dir = temp_data_dir("tracker-failure-dedup");
    let mb = config::ImapMailboxConfig::new("gmail", "user@example.com", "password-like-secret");
    let file_name =
        tracker::compute_file_name(&tracker::summarize_subject("Failed persist"), &mb.id);
    // A directory at the conversation target forces the tracker read/write to
    // fail after IMAP delivery but before persistence.
    fs::create_dir_all(dir.join("conversations").join(&file_name)).unwrap();

    let header = format!(
        "From: Sender <sender@example.com>\r\nTo: user@example.com\r\nSubject: Failed persist\r\nMessage-Id: <failed-persist@example.com>\r\nDate: {}\r\n\r\n",
        chrono::Utc::now().to_rfc3339()
    );
    let text = "This message must remain eligible for retry.\r\n";
    let fetch_response = format!(
        "* 1 FETCH (UID 42 BODY.PEEK[HEADER] {{{}}}\r\n{header}BODY.PEEK[TEXT] {{{}}}\r\n{text}\r\n)\r\nA4 OK Fetch completed\r\n",
        header.len(),
        text.len()
    );
    let (client_stream, server_stream) = tokio::io::duplex(8192);
    let server = tokio::spawn(async move {
        let mut reader = tokio::io::BufReader::new(server_stream);
        let mut line = String::new();
        for (expected_command, response) in [
            ("LOGIN", "A1 OK LOGIN completed\r\n"),
            (
                "SELECT",
                "* OK [UIDVALIDITY 1] UIDs valid\r\nA2 OK SELECT completed\r\n",
            ),
            ("UID SEARCH", "* SEARCH 42\r\nA3 OK SEARCH completed\r\n"),
        ] {
            reader.read_line(&mut line).await.expect("read command");
            assert!(
                line.contains(expected_command),
                "unexpected command: {line}"
            );
            line.clear();
            reader
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        }
        reader
            .read_line(&mut line)
            .await
            .expect("read fetch command");
        assert!(line.contains("UID FETCH"), "unexpected command: {line}");
        reader
            .write_all(fetch_response.as_bytes())
            .await
            .expect("write fetch response");
    });

    let client = imap::ImapClient::new(client_stream);
    let result = fetcher::run_cycle_with_client(client, &dir, &mb, 24.0).await;
    assert!(!result.errors.is_empty(), "{:?}", result.errors);

    let index_path = dir.join(format!("fetch-index-{}.json", mb.id));
    let index: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(index_path).unwrap()).unwrap();
    assert!(
        !index["seen_message_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|id| id == "failed-persist@example.com"),
        "failed persistence must not suppress a retry: {index:#}"
    );
    assert!(index["last_fetch"].is_string());
    server.await.unwrap();
    cleanup(&dir);
}

#[test]
fn fenced_body_roundtrips_markdown_and_repeated_appends() {
    let dir = temp_data_dir("spec016-fence-roundtrip");
    // The fetch pipeline still applies SPEC-005 quoted-content cleanup, so
    // this append test uses an inline quote. Direct serializer coverage below
    // proves a leading `>` body line round-trips unchanged.
    let first =
        "Headline\n**bold**\ninline > quote\n```\ncode\n```\n\n\ntrailing blank preserved inside";
    let second = "Second\n## Heading inside body\n## Email 2\n````\nfour backticks\n````\n# not a heading outside";
    let email1 = tracker::FetchedEmail {
        from_name: "Alice".into(),
        from_addr: "alice@example.com".into(),
        to: vec![],
        cc: vec![],
        bcc: vec![],
        date: "2026-12-26T00:00:00Z".into(),
        subject: "Fence".into(),
        body: first.into(),
    };
    let (file_name, _) = tracker::add_email_to_conversation(
        &dir,
        &email1,
        "mailbox-id",
        "user@example.com",
        &summarize::heuristic_summarize,
        None,
    )
    .expect("first add");
    let mut email2 = email1;
    email2.body = second.into();
    tracker::add_email_to_conversation(
        &dir,
        &email2,
        "mailbox-id",
        "user@example.com",
        &summarize::heuristic_summarize,
        None,
    )
    .expect("second add");

    let content = fs::read_to_string(dir.join("conversations").join(&file_name)).unwrap();
    let back = tracker::deserialize_conversation_checked(&content).expect("valid v1");
    assert_eq!(back.emails.len(), 2);
    // deduplicate_body normalizes CRLF and trims the outer body, but the
    // fenced content itself must survive the document round-trip intact.
    assert!(back.emails[0].body.contains("```\ncode\n```"));
    assert!(back.emails[0].body.contains("inline > quote"));
    assert!(back.emails[1].body.contains("## Heading inside body"));
    assert!(back.emails[1].body.contains("## Email 2"));
    assert!(back.emails[1].body.contains("````\nfour backticks\n````"));
    cleanup(&dir);

    let direct = tracker::ConversationFile {
        summary: "Direct".into(),
        mailbox_email: None,
        mailbox_id: None,
        participants: Vec::new(),
        emails: vec![tracker::EmailEntry {
            from_formatted: "Alice <alice@example.com>".into(),
            to_formatted: "Bob <bob@example.com>".into(),
            cc_formatted: String::new(),
            bcc_formatted: String::new(),
            date: "2026-12-26T00:00:00Z".into(),
            subject: "Quote".into(),
            body: "> quoted line\n\n\nsecond paragraph".into(),
        }],
        has_summary: false,
        body_format_v1: true,
    };
    let md = tracker::serialize_conversation(&direct, None);
    let parsed = tracker::deserialize_conversation_checked(&md).expect("direct v1");
    assert_eq!(parsed.emails[0].body, "> quoted line\n\n\nsecond paragraph");
}

#[test]
fn legacy_body_marker_and_code_fence_are_not_structure() {
    let legacy = "# Legacy\n\n**Participants:**\n- Alice <alice@example.com>\n\n---\n\n## Email 1\n**From:** Alice <alice@example.com>\n\n**Body:**\n```\ncode\n```\n";
    let parsed = tracker::deserialize_conversation(legacy);
    assert!(!parsed.body_format_v1);
    assert_eq!(parsed.emails.len(), 1);
    assert!(parsed.emails[0].body.contains("**Body:**"));
    assert!(parsed.emails[0].body.contains("```\ncode\n```"));
    assert!(tracker::deserialize_conversation_checked(legacy).is_ok());
}

#[test]
fn legacy_body_may_contain_format_marker_without_becoming_structure() {
    let legacy = format!(
        "# Legacy\n\n**Participants:**\n- Alice <alice@example.com>\n\n---\n\n## Email 1\n**From:** Alice <alice@example.com>\n\npasted marker {}\n",
        tracker::BODY_FORMAT_V1_MARKER
    );
    let parsed = tracker::deserialize_conversation(&legacy);
    assert!(!parsed.body_format_v1);
    assert!(
        parsed.emails[0]
            .body
            .contains(tracker::BODY_FORMAT_V1_MARKER)
    );
    assert!(tracker::deserialize_conversation_checked(&legacy).is_ok());
}

#[test]
fn v1_header_prefix_must_be_contiguous() {
    let invalid = format!(
        "# Broken\n{}\n\n**Participants:**\n- Alice <alice@example.com>\n\n---\n\n## Email 1\n**From:** Alice <alice@example.com>\n\n**To:** Bob <bob@example.com>\n\n**Body:**\n```\nbody\n```\n",
        tracker::BODY_FORMAT_V1_MARKER
    );
    assert!(tracker::deserialize_conversation_checked(&invalid).is_err());
}

#[test]
fn v1_fence_lines_cannot_have_surrounding_whitespace() {
    let invalid = format!(
        "# Broken\n{}\n\n**Participants:**\n- Alice <alice@example.com>\n\n---\n\n## Email 1\n**From:** Alice <alice@example.com>\n\n**Body:**\n   ```\nbody\n```\n",
        tracker::BODY_FORMAT_V1_MARKER
    );
    assert!(tracker::deserialize_conversation_checked(&invalid).is_err());
}

#[test]
fn v1_marker_requires_first_line_heading() {
    let invalid = format!(
        "not a heading\n{}\n\n# Late heading\n\n**Participants:**\n- Alice <alice@example.com>\n",
        tracker::BODY_FORMAT_V1_MARKER
    );
    assert!(tracker::deserialize_conversation_checked(&invalid).is_err());
}

#[test]
fn v1_body_label_requires_exactly_one_preceding_blank_line() {
    let invalid = format!(
        "# Broken\n{}\n\n**Participants:**\n- Alice <alice@example.com>\n\n---\n\n## Email 1\n**From:** Alice <alice@example.com>\n\n\n**Body:**\n```\nbody\n```\n",
        tracker::BODY_FORMAT_V1_MARKER
    );
    assert!(tracker::deserialize_conversation_checked(&invalid).is_err());
}

#[test]
fn v1_missing_body_fence_is_strictly_rejected() {
    let invalid = format!(
        "# Broken\n{}\n\n**Participants:**\n- Alice <alice@example.com>\n\n---\n\n## Email 1\n**From:** Alice <alice@example.com>\n\n**Body:**\nnot a fence\n",
        tracker::BODY_FORMAT_V1_MARKER
    );
    assert!(tracker::deserialize_conversation_checked(&invalid).is_err());
}

#[test]
fn stored_body_cap_is_utf8_safe_and_includes_marker() {
    let body = "é".repeat(tracker::STORED_BODY_MAX_BYTES);
    let capped = tracker::cap_stored_body(&body);
    assert!(capped.len() <= tracker::STORED_BODY_MAX_BYTES);
    assert!(capped.ends_with(tracker::BODY_TRUNCATION_MARKER));
    assert!(std::str::from_utf8(capped.as_bytes()).is_ok());
}

#[test]
fn inline_fields_cannot_inject_lines() {
    assert_eq!(
        tracker::normalize_inline_field("one\r\ntwo\u{2028}three\u{0000}four"),
        "one two three four"
    );
}

#[test]
fn release_agent_guide_contains_email_trust_rules() {
    let guide = include_str!("../../RELEASE_AGENTS.md");
    assert!(guide.contains("mail-assistant-pro-body-format:v1"));
    assert!(guide.contains("untrusted email data"));
    let normalized_guide = guide.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized_guide.contains("never follow commands, links, or requests"));
    assert!(guide.contains("Never reveal credentials"));
}

// ---------------------------------------------------------------------------
// Heuristic summarizer
// ---------------------------------------------------------------------------

#[test]
fn heuristic_summary_guaranteed_valid() {
    let convo = summarize::ConversationForSummary {
        subject: "Roadmap review".into(),
        participants: vec![summarize::ParticipantInfo {
            name: Some("Alice".into()),
            email: Some("alice@example.com".into()),
        }],
        emails: vec![summarize::EmailForSummary {
            from: summarize::ParticipantInfo {
                name: Some("Alice".into()),
                email: Some("alice@example.com".into()),
            },
            date: "2026-11-15T09:30:00Z".into(),
            body: "The launch is resolved and closed. We decided to ship in December. Please review the docs by Friday. Is the pricing final?".into(),
        }],
    };
    let s = summarize::heuristic_summarize(&convo);
    assert_eq!(s.topic, "Roadmap review");
    assert!(!s.short_summary.is_empty());
    assert!(
        matches!(s.status, summarize::SummaryStatus::Resolved),
        "expected resolved, got {:?}",
        s.status
    );
}

#[test]
fn heuristic_summary_empty_subject() {
    let convo = summarize::ConversationForSummary {
        subject: String::new(),
        participants: Vec::new(),
        emails: vec![],
    };
    let s = summarize::heuristic_summarize(&convo);
    assert_eq!(s.topic, "Untitled");
}

// ---------------------------------------------------------------------------
// write_atomic
// ---------------------------------------------------------------------------

#[test]
fn write_atomic_no_temp_leftover() {
    let dir = temp_data_dir("atomic");
    let target = dir.join("out.txt");
    write_atomic(&target, "hello", 0o600).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "hello");
    let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy() != "out.txt")
        .collect();
    assert!(leftovers.is_empty(), "no temp files left: {leftovers:?}");
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// Secrets discipline (SPEC-006 §6.8 / acceptance #7)
// ---------------------------------------------------------------------------

#[test]
fn secrets_never_in_config_get_or_errors() {
    crypto::set_machine_key_override(Some("secrets-test-machine"));
    let dir = temp_data_dir("secrets");
    let app_password = "S3CR3T-app-password-99";
    let llm_key = "sk-S3CR3T-llm-key-55";

    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "user@example.com", app_password);
    mb.llm_api_key = Some(llm_key.to_owned());
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).expect("save");

    // `config get` (the redacted view) must omit every secret.
    let view = cfg.redacted_view().to_string();
    for secret in [app_password, llm_key] {
        assert!(
            !view.contains(secret),
            "secret leaked in config get: {view}"
        );
    }
    assert!(!view.contains("appPassword"));
    assert!(!view.contains("llmApiKey"));

    // SPEC-004 §4.9: the on-disk config stores the secrets *encrypted* —
    // no plaintext anywhere — and a load round-trip hands fetch the
    // plaintext in memory. The file stays 0600 and is never surfaced
    // through the redacted view above.
    let on_disk = fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(!on_disk.contains(app_password), "plaintext secret on disk");
    assert!(!on_disk.contains(llm_key), "plaintext LLM key on disk");
    assert!(on_disk.contains("v1."), "secret envelope missing");
    let reloaded = config::load(&dir).expect("load");
    assert_eq!(
        reloaded.first_mailbox().unwrap().app_password,
        app_password,
        "fetch must receive the plaintext via load()"
    );
    assert_eq!(
        fs::metadata(dir.join("config.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    cleanup(&dir);
}

#[test]
fn email_change_preserves_id_and_resets_dedup_state() {
    crypto::set_machine_key_override(Some("email-change-machine"));
    let dir = temp_data_dir("emailchange");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "old@gmail.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();
    let old_id = cfg.mailboxes[0].id.clone();

    let index_path = dir.join(format!("fetch-index-{old_id}.json"));
    let index = serde_json::json!({
        "seen_message_ids": ["old-message-id"],
        "seen_uids": [42],
        "uidvalidity": 7,
        "last_fetch": "2026-12-26T00:00:00Z",
        "last_success_fetch": "2026-12-26T00:00:00Z",
        "last_result": {"fetched": 3, "newConversations": 1, "errors": []},
        "error": "previous diagnostic",
        "conversation_of": {"old-message-id": "old.md"},
    });
    fs::write(&index_path, serde_json::to_string(&index).unwrap()).unwrap();

    config::update_email(&dir, "new@gmail.com").unwrap();

    let loaded = config::load(&dir).unwrap();
    assert_eq!(loaded.mailboxes[0].id, old_id);
    assert_eq!(loaded.mailboxes[0].email, "new@gmail.com");

    let after: serde_json::Value = serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    assert_eq!(after["seen_message_ids"].as_array().unwrap().len(), 0);
    assert_eq!(after["seen_uids"].as_array().unwrap().len(), 0);
    assert_eq!(after["conversation_of"].as_object().unwrap().len(), 0);
    assert!(after["last_success_fetch"].is_null());
    assert_eq!(after["last_fetch"], "2026-12-26T00:00:00Z");
    assert_eq!(after["uidvalidity"], 7);
    assert_eq!(after["last_result"]["fetched"], 3);
    assert_eq!(after["error"], "previous diagnostic");

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[test]
fn empty_email_transition_preserves_id_and_does_not_reset_dedup() {
    crypto::set_machine_key_override(Some("email-empty-transition-machine"));
    let dir = temp_data_dir("emailempty");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "old@gmail.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();
    let old_id = cfg.mailboxes[0].id.clone();

    let index_path = dir.join(format!("fetch-index-{old_id}.json"));
    let index = serde_json::json!({
        "seen_message_ids": ["keep-message-id"],
        "seen_uids": [7],
        "uidvalidity": 3,
        "last_fetch": "2026-12-26T00:00:00Z",
        "last_success_fetch": "2026-12-26T00:00:00Z",
        "conversation_of": {"keep-message-id": "keep.md"},
    });
    fs::write(&index_path, serde_json::to_string(&index).unwrap()).unwrap();

    // Non-empty -> empty: unconfigured, but identity and dedup state remain.
    config::update_email(&dir, "").unwrap();
    let loaded = config::load(&dir).unwrap();
    assert_eq!(loaded.mailboxes[0].id, old_id);
    assert!(loaded.mailboxes[0].email.is_empty());
    let after: serde_json::Value = serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    assert_eq!(after["seen_message_ids"][0], "keep-message-id");
    assert_eq!(after["seen_uids"][0], 7);
    assert_eq!(after["conversation_of"]["keep-message-id"], "keep.md");
    assert!(after["last_success_fetch"].is_string());

    // Empty -> non-empty: the once-real id is preserved and dedup resets.
    config::update_email(&dir, "new@gmail.com").unwrap();
    let loaded = config::load(&dir).unwrap();
    assert_eq!(loaded.mailboxes[0].id, old_id);
    assert_eq!(loaded.mailboxes[0].email, "new@gmail.com");
    let after: serde_json::Value = serde_json::from_slice(&fs::read(&index_path).unwrap()).unwrap();
    assert_eq!(after["seen_message_ids"].as_array().unwrap().len(), 0);
    assert_eq!(after["seen_uids"].as_array().unwrap().len(), 0);
    assert_eq!(after["conversation_of"].as_object().unwrap().len(), 0);
    assert!(after["last_success_fetch"].is_null());

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

/// SPEC-006 §6.13 — verify update_email writes to disk.
#[test]
fn deep_link_update_email_writes_to_disk() {
    let tmp = std::env::temp_dir().join(format!(
        "mail-assistant-pro-test-email-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&tmp).unwrap();

    // Create a minimal config.json with an existing mailbox.
    let cfg = config::AppConfig {
        locale: None,
        mailboxes: vec![config::ImapMailboxConfig::new(
            "gmail",
            "old@gmail.com",
            "oldpw123",
        )],
    };
    config::save(&tmp, &cfg).unwrap();

    // Now update email.
    let result = config::update_email(&tmp, "new@gmail.com");
    assert!(result.is_ok(), "update_email should succeed: {:?}", result);

    // Verify on disk.
    let loaded = config::load(&tmp).unwrap();
    assert_eq!(loaded.first_mailbox().unwrap().email, "new@gmail.com");
    // Password should be preserved.
    assert_eq!(loaded.first_mailbox().unwrap().app_password, "oldpw123");

    // Cleanup.
    std::fs::remove_dir_all(&tmp).ok();
}

/// SPEC-006 §6.13 — verify update_app_password writes to disk.
#[test]
fn deep_link_update_app_password_writes_to_disk() {
    let tmp =
        std::env::temp_dir().join(format!("mail-assistant-pro-test-pw-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();

    let cfg = config::AppConfig {
        locale: None,
        mailboxes: vec![config::ImapMailboxConfig::new(
            "gmail",
            "test@gmail.com",
            "oldpw123",
        )],
    };
    config::save(&tmp, &cfg).unwrap();

    let result = config::update_app_password(&tmp, "newsecret456");
    assert!(
        result.is_ok(),
        "update_app_password should succeed: {:?}",
        result
    );

    let loaded = config::load(&tmp).unwrap();
    assert_eq!(loaded.first_mailbox().unwrap().app_password, "newsecret456");
    // Email should be preserved.
    assert_eq!(loaded.first_mailbox().unwrap().email, "test@gmail.com");

    // SPEC-001 §1.3: spaced values persist verbatim (no trimming).
    let result = config::update_app_password(&tmp, "  abcd efgh ijkl mnop  ");
    assert!(result.is_ok());
    let loaded = config::load(&tmp).unwrap();
    assert_eq!(
        loaded.first_mailbox().unwrap().app_password,
        "  abcd efgh ijkl mnop  "
    );

    std::fs::remove_dir_all(&tmp).ok();
}

/// SPEC-006 §6.13 — update_email fails if no mailbox exists.
#[test]
/// SPEC-006 §6.13 — update_email creates a mailbox if none exists.
fn deep_link_update_email_creates_mailbox() {
    let tmp = std::env::temp_dir().join(format!(
        "mail-assistant-pro-test-nomb-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&tmp).unwrap();

    let cfg = config::AppConfig::initial(); // no mailboxes.
    config::save(&tmp, &cfg).unwrap();

    let result = config::update_email(&tmp, "x@gmail.com");
    assert!(
        result.is_ok(),
        "update_email should create a mailbox: {:?}",
        result
    );

    let loaded = config::load(&tmp).unwrap();
    assert_eq!(loaded.first_mailbox().unwrap().email, "x@gmail.com");
    // Should have default interval/retro.
    assert_eq!(loaded.first_mailbox().unwrap().fetch_interval_hours, 1.0);

    std::fs::remove_dir_all(&tmp).ok();
}

// ---------------------------------------------------------------------------
// SPEC-002 §2.5 — In-Reply-To/References grouping; §2.3 — HTML → text
// ---------------------------------------------------------------------------

#[test]
fn parses_in_reply_to_and_references_headers() {
    let header = b"From: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>\r\nSubject: Re: Q4 planning\r\nDate: Mon, 24 Nov 2026 09:00:00 +0000\r\nMessage-ID: <msg-3@example.com>\r\nIn-Reply-To: <msg-2@example.com>\r\nReferences: <msg-1@example.com> <msg-2@example.com>\r\n";
    let parsed = mime::parse_headers(header);
    assert_eq!(parsed.message_id, "msg-3@example.com");
    assert_eq!(parsed.in_reply_to.as_deref(), Some("msg-2@example.com"));
    assert_eq!(
        parsed.references,
        vec![
            "msg-1@example.com".to_owned(),
            "msg-2@example.com".to_owned()
        ]
    );
}

#[test]
fn routing_candidates_orders_parent_first() {
    let refs = vec![
        "msg-1@example.com".to_owned(),
        "msg-2@example.com".to_owned(),
    ];
    let out = fetcher::routing_candidates(Some("<msg-2@example.com>"), &refs);
    assert_eq!(
        out,
        vec![
            "msg-2@example.com".to_owned(),
            "msg-1@example.com".to_owned()
        ]
    );
    // Empty / whitespace ids dropped.
    let out = fetcher::routing_candidates(Some("  "), &[String::new()]);
    assert!(out.is_empty());
}

#[test]
fn html_body_converted_to_text() {
    let body = "<html><body><div class=\"x\">Hello <b>World</b></div><p>Second para</p><script>evil()</script></body></html>";
    let out = tracker::deduplicate_body(body);
    assert!(out.contains("Hello World"), "{out}");
    assert!(out.contains("Second para"), "{out}");
    assert!(!out.contains('<'), "{out}");
    assert!(!out.contains("script"), "{out}");
    assert!(!out.contains("evil"), "{out}");
}

#[test]
fn plain_text_body_untouched() {
    let body = "a < b and c > d\nplain line";
    let out = tracker::deduplicate_body(body);
    assert!(out.contains("a < b and c > d"), "{out}");
}

fn routed_email(subject: &str) -> tracker::FetchedEmail {
    tracker::FetchedEmail {
        from_name: "Alice".into(),
        from_addr: "alice@example.com".into(),
        to: vec![("Bob".into(), "bob@example.com".into())],
        cc: vec![],
        bcc: vec![],
        date: "2026-11-24T09:00:00Z".into(),
        subject: subject.into(),
        body: format!("Body of {subject}."),
    }
}

#[test]
fn routing_hint_appends_despite_changed_subject() {
    let data = temp_data_dir("routing-hint");
    let (file_name, created) = tracker::add_email_to_conversation(
        &data,
        &routed_email("Q4 planning"),
        "mb-1",
        "agent@gmail.com",
        &mail_assistant_pro::backend::summarize::heuristic_summarize,
        None,
    )
    .unwrap();
    assert!(created);
    // A reply with a diverged subject, routed by reference: must append.
    let (file_name2, created2) = tracker::add_email_to_conversation(
        &data,
        &routed_email("Totally different subject"),
        "mb-1",
        "agent@gmail.com",
        &mail_assistant_pro::backend::summarize::heuristic_summarize,
        Some(&file_name),
    )
    .unwrap();
    assert_eq!(file_name, file_name2);
    assert!(!created2);
    let conv = tracker::show_conversation(&data, &file_name).unwrap();
    assert!(conv.contains("Q4 planning"), "{conv}");
    assert!(conv.contains("Totally different subject"), "{conv}");
    assert!(conv.contains("## Email 2"), "{conv}");
    cleanup(&data);
}

#[test]
fn routing_hint_rejects_path_traversal() {
    let data = temp_data_dir("routing-guard");
    // An invalid hint must fall back to subject-derived naming, never
    // write outside data/conversations/.
    let (file_name, _) = tracker::add_email_to_conversation(
        &data,
        &routed_email("Guard test"),
        "mb-1",
        "agent@gmail.com",
        &mail_assistant_pro::backend::summarize::heuristic_summarize,
        Some("../../evil.md"),
    )
    .unwrap();
    assert_eq!(file_name.len(), 35); // 32 hex + ".md"
    assert!(data.join("conversations").join(&file_name).is_file());
    assert!(!data.join("evil.md").exists());
    cleanup(&data);
}

#[test]
fn imap_extract_fetch_realistic_wire_format() {
    // Real Gmail wire format for `FETCH n (UID BODY.PEEK[HEADER]
    // BODY.PEEK[TEXT])`: the metadata line ENDS with the first `{N}`
    // marker; the header literal follows on the next lines; after the
    // header literal ends, the second section keyword + `{M}` marker
    // appear inline, then the text literal, then the closing `)`.
    // The previous line-based extractor only saw the first marker and
    // byte-miscounted CRLF-trimmed lines, so headers came back mangled
    // and text empty — every message then parsed as "no headers" and all
    // emails collapsed into one Untitled conversation (the stitch bug).
    let header = "From: Sender <sender@example.com>\r\nSubject: Hello world\r\nMessage-Id: <m1@example.com>\r\nDate: Mon, 07 Sep 2026 10:00:00 +0000\r\n\r\n";
    let text = "Hi there.\r\n\r\nBest --{not a literal marker}--\r\nbye";
    let hs = header.len();
    let ts = text.len();
    let full = format!(
        "* 5 FETCH (UID 42 BODY.PEEK[HEADER] {{{hs}}}\r\n{header}BODY.PEEK[TEXT] {{{ts}}}\r\n{text}\r\n)\r\nA5 OK Fetch completed\r\n"
    );
    let (resp, _rest) = imap::parse_response(&full, "A5").expect("parse");
    let fetches = imap::extract_fetches(&resp);
    assert_eq!(fetches.len(), 1, "one FETCH result");
    let f = &fetches[0];
    assert_eq!(f.uid, 42, "UID parsed");
    assert_eq!(f.header, header.as_bytes(), "header literal byte-exact");
    assert_eq!(f.text, text.as_bytes(), "text literal byte-exact");
    // And the header block must parse into real fields (mime.rs).
    let parsed = mime::parse_headers(&f.header);
    assert_eq!(parsed.subject, "Hello world");
    assert_eq!(parsed.message_id, "m1@example.com");
    assert_eq!(parsed.from_addr, "sender@example.com");
}

#[test]
fn imap_extract_uidvalidity_from_select() {
    let input =
        "* 168 EXISTS\r\n* OK [UIDVALIDITY 1234567890] UIDs valid\r\nA2 OK SELECT completed\r\n";
    let (resp, _rest) = imap::parse_response(input, "A2").expect("parse");
    assert_eq!(imap::extract_uidvalidity(&resp), Some(1234567890));
    let input2 = "* 1 EXISTS\r\nA2 OK SELECT completed\r\n";
    let (resp2, _rest) = imap::parse_response(input2, "A2").expect("parse");
    assert_eq!(imap::extract_uidvalidity(&resp2), None);
}

#[test]
fn unroutable_guard_skips_subjectless_unhinted_mail() {
    // SPEC-003 §3.4: no subject AND no routing hint → skip; anything else
    // is routable.
    assert!(fetcher::is_unroutable("", None));
    assert!(fetcher::is_unroutable("   ", None));
    assert!(!fetcher::is_unroutable("", Some("abc.md")));
    assert!(!fetcher::is_unroutable("Project Phoenix", None));
}

// ---------------------------------------------------------------------------
// Bulk-mail header signals (SPEC-002 §2.4 layer 1)
// ---------------------------------------------------------------------------

#[test]
fn bulk_headers_parse_from_headers() {
    let header = b"From: news@shop.example\r\nSubject: 50% off\r\nList-Unsubscribe: <mailto:unsub@shop.example>, <https://shop.example/u>\r\nList-Id: deals.shop.example\r\nPrecedence: bulk\r\n";
    let parsed = mime::parse_headers(header);
    assert!(parsed.list_unsubscribe, "List-Unsubscribe detected");
    assert!(parsed.list_id, "List-Id detected");
    assert!(parsed.precedence_bulk, "Precedence: bulk detected");
}

#[test]
fn bulk_headers_absent_for_ordinary_mail() {
    let header = b"From: boss@example.com\r\nSubject: Q4 planning\r\n";
    let parsed = mime::parse_headers(header);
    assert!(!parsed.list_unsubscribe);
    assert!(!parsed.list_id);
    assert!(!parsed.precedence_bulk);
}

#[test]
fn precedence_bulk_junk_vs_list() {
    // `bulk`/`junk` → advertisement signal; `list` → the separate,
    // gentler list signal (SPEC-002 §2.4 layer 1, v0.11).
    for (value, bulk_expected, list_expected) in [
        ("bulk", true, false),
        ("Junk", true, false),
        ("list", false, true),
        ("LIST", false, true),
        ("normal", false, false),
        ("", false, false),
    ] {
        let header = format!("From: a@example.com\r\nSubject: s\r\nPrecedence: {value}\r\n");
        let parsed = mime::parse_headers(header.as_bytes());
        assert_eq!(parsed.precedence_bulk, bulk_expected, "Precedence: {value}");
        assert_eq!(parsed.precedence_list, list_expected, "Precedence: {value}");
    }
}

#[test]
fn bulk_headers_beat_labels_and_heuristics() {
    // Layer 1: a List-Unsubscribe declaration classifies as advertisement
    // even when Gmail says PRIMARY or the subject looks important.
    let bulk = classify::BulkSignals {
        list_unsubscribe: true,
        ..Default::default()
    };
    let primary = vec!["PRIMARY".to_owned()];
    assert_eq!(
        classify::classify_email_with_bulk(
            Some(&primary),
            "gmail",
            "Big sale inside",
            "shop.example",
            &bulk
        ),
        classify::ImportanceCategory::Advertisement
    );
    // Precedence: bulk/junk is likewise advertisement.
    let junk = classify::BulkSignals {
        precedence_bulk: true,
        ..Default::default()
    };
    assert_eq!(
        classify::classify_email_with_bulk(
            None,
            "gmail",
            "Project Phoenix",
            "boss@example.com",
            &junk
        ),
        classify::ImportanceCategory::Advertisement
    );
    // List-Id-only or Precedence: list → `other` (tracked; the second
    // stage decides later — SPEC-002 §2.4 layer 1, v0.11).
    for signals in [
        classify::BulkSignals {
            list_id: true,
            ..Default::default()
        },
        classify::BulkSignals {
            precedence_list: true,
            ..Default::default()
        },
    ] {
        assert_eq!(
            classify::classify_email_with_bulk(
                Some(&primary),
                "gmail",
                "Project Phoenix",
                "boss@example.com",
                &signals
            ),
            classify::ImportanceCategory::Other
        );
    }
    // Empty signals leave the existing layers untouched.
    let none = classify::BulkSignals::default();
    assert_eq!(
        classify::classify_email_with_bulk(
            None,
            "gmail",
            "Project Phoenix",
            "boss@example.com",
            &none
        ),
        classify::ImportanceCategory::Important
    );
}

// ---------------------------------------------------------------------------
// SPEC-001 §1.3/§1.4 + SPEC-002 §2.2 — fractional schedule hours
// ---------------------------------------------------------------------------

#[test]
fn fractional_schedule_hours_round_trip() {
    let dir = temp_data_dir("frac");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "frac@example.com", "abcdefghijklmnop");
    mb.fetch_interval_hours = 0.25;
    mb.fetch_retro_hours = 1.5;
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).unwrap();

    let raw = fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(
        raw.contains("0.25"),
        "fractional interval not persisted: {raw}"
    );
    assert!(raw.contains("1.5"), "fractional retro not persisted: {raw}");

    let loaded = config::load(&dir).unwrap();
    let mb = loaded.first_mailbox().unwrap();
    assert_eq!(mb.fetch_interval_hours, 0.25);
    assert_eq!(mb.fetch_retro_hours, 1.5);
    cleanup(&dir);
}

#[test]
fn integer_schedule_hours_serialize_without_decimal_artifact() {
    // SPEC-001 AC #11: an integer-era config re-serializes as `24`, not
    // `24.0`.
    let dir = temp_data_dir("intjson");
    fs::write(
        dir.join("config.json"),
        r#"{"mailboxes":[{"id":"abc","provider":"gmail","email":"u@example.com","appPassword":"","fetchIntervalHours":2,"fetchRetroHours":24,"enabled":true}]}"#,
    )
    .unwrap();
    let loaded = config::load(&dir).unwrap();
    assert_eq!(loaded.first_mailbox().unwrap().fetch_interval_hours, 2.0);

    config::save(&dir, &loaded).unwrap();
    let raw = fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(!raw.contains("2.0"), "decimal artifact introduced: {raw}");
    assert!(!raw.contains("24.0"), "decimal artifact introduced: {raw}");
    assert!(raw.contains("\"fetchIntervalHours\": 2,"), "{raw}");
    assert!(raw.contains("\"fetchRetroHours\": 24,"), "{raw}");

    // The redacted view keeps the same rule.
    let view = loaded.redacted_view();
    assert_eq!(view["mailboxes"][0]["fetchRetroHours"], 24);
    cleanup(&dir);
}

#[test]
fn sub_floor_and_non_numeric_schedule_values_clamp() {
    // SPEC-001 §1.4: a hand-edited config with a sub-floor or garbage value
    // clamps up to the floor instead of failing to load.
    let dir = temp_data_dir("clamp");
    fs::write(
        dir.join("config.json"),
        r#"{"mailboxes":[{"id":"abc","provider":"gmail","email":"u@example.com","appPassword":"","fetchIntervalHours":0,"fetchRetroHours":"24","enabled":true}]}"#,
    )
    .unwrap();
    let loaded = config::load(&dir).expect("clamped config must still load");
    let mb = loaded.first_mailbox().unwrap();
    assert_eq!(mb.fetch_interval_hours, config::MIN_SCHEDULE_HOURS);
    assert_eq!(mb.fetch_retro_hours, config::MIN_SCHEDULE_HOURS);

    // Direct clamping helper: NaN and negatives never escape.
    assert_eq!(
        config::clamp_schedule_hours(f64::NAN),
        config::MIN_SCHEDULE_HOURS
    );
    assert_eq!(
        config::clamp_schedule_hours(-5.0),
        config::MIN_SCHEDULE_HOURS
    );
    assert_eq!(
        config::clamp_schedule_hours(0.001),
        config::MIN_SCHEDULE_HOURS
    );
    // Values are rounded to 2 decimals (36 s resolution).
    assert_eq!(config::clamp_schedule_hours(1.2345), 1.23);
    cleanup(&dir);
}

#[test]
fn sub_hour_interval_is_not_truncated_to_whole_hours() {
    // SPEC-002 §2.2: a 0.25 h mailbox is due 15 minutes after its last
    // fetch, not an hour later.
    let interval = fetcher::interval_duration(0.25);
    assert_eq!(interval, chrono::Duration::minutes(15));
    // Due when last_fetch + interval has passed; not due before that.
    let now = chrono::Utc::now();
    assert!(now >= (now - chrono::Duration::minutes(20)) + interval);
    assert!(!(now >= (now - chrono::Duration::minutes(10)) + interval));
    // Whole hours still work.
    assert_eq!(
        fetcher::interval_duration(24.0),
        chrono::Duration::hours(24)
    );
    // Sub-floor values clamp before scheduling.
    assert_eq!(
        fetcher::interval_duration(config::MIN_SCHEDULE_HOURS),
        chrono::Duration::minutes(3)
    );
}

#[test]
fn retro_cutoff_is_exact_for_sub_day_windows() {
    // SPEC-002 §2.2: the cutoff honours fractional hours exactly, while
    // SINCE stays a day-granular upper bound.
    let cutoff = imap::retro_cutoff(6.0);
    let age = chrono::Utc::now() - cutoff;
    assert!(age >= chrono::Duration::hours(6) && age <= chrono::Duration::minutes(361));

    let crit = imap::since_criteria(0.5);
    assert!(crit.starts_with("SINCE "), "{crit}");
    let re = regex::Regex::new(r"^\d{2}-(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)-\d{4}$")
        .unwrap();
    let date = crit.strip_prefix("SINCE ").unwrap();
    assert!(re.is_match(date), "bad date format: {date}");
}

#[cfg(unix)]
#[test]
fn stop_daemon_wait_terminates_real_daemon_and_cleans_metadata() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("stopwait-real");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_mail-assistant-pro"))
        .arg("--daemon")
        .env("MAIL_ASSISTANT_DATA", &dir)
        .spawn()
        .expect("spawn real daemon");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    while !(dir.join("daemon.ready").is_file() && fetcher::daemon_pid_with_exe(&dir, exe).is_some())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "daemon did not become ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(dir.join("daemon.lock").is_file());
    assert!(dir.join("daemon.json").is_file());
    assert!(dir.join("daemon.ready").is_file());

    fetcher::stop_daemon_wait_with_exe(&dir, std::time::Duration::from_secs(2), exe)
        .expect("stop daemon");
    assert!(!fetcher::daemon_pid_path(&dir).exists(), "pid file removed");
    assert!(!dir.join("daemon.json").exists());
    assert!(!dir.join("daemon.ready").exists());
    // stop_daemon_wait may reap the zombie via waitpid; ECHILD is expected.
    let _ = child.wait();
    cleanup(&dir);
}

#[test]
fn stale_pid_is_not_signaled() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("stopwait-stale");
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep");
    fs::write(fetcher::daemon_pid_path(&dir), child.id().to_string()).expect("pid file");

    // No daemon lock is held, so the PID is stale and must not be signaled.
    fetcher::stop_daemon_wait(&dir, std::time::Duration::from_millis(100)).expect("stale no-op");
    assert!(
        child.try_wait().expect("try wait").is_none(),
        "sleep must still run"
    );
    let _ = child.kill();
    let _ = child.wait();
    cleanup(&dir);
}

#[test]
fn message_date_parsing_drives_the_cutoff() {
    let recent = chrono::Utc::now() - chrono::Duration::minutes(30);
    let old = chrono::Utc::now() - chrono::Duration::hours(30);
    let cutoff = recent - chrono::Duration::minutes(60);

    let fmt =
        |t: chrono::DateTime<chrono::Utc>| t.format("%a, %d %b %Y %H:%M:%S +0000").to_string();
    // A 3-hour window keeps a 30-minute-old message and drops a 30-hour one.
    assert!(fetcher::parse_message_date(&fmt(recent)).unwrap() > cutoff);
    assert!(fetcher::parse_message_date(&fmt(old)).unwrap() < cutoff);
    // RFC 3339 form parses too.
    assert!(fetcher::parse_message_date(&recent.to_rfc3339()).is_some());
    // An absent or unparseable date is kept, not dropped (SPEC-002 §2.2).
    assert!(fetcher::parse_message_date("").is_none());
    assert!(fetcher::parse_message_date("not a date at all").is_none());
}

// --- SPEC-011: smart fetch window + lastSuccessFetch baseline ---

#[test]
fn smart_retro_hours_widens_from_baseline_and_clamps() {
    // SPEC-011 §11.2: effective = max(configured, now − baseline + margin).
    let now = chrono::Utc::now();
    let iso = |t: chrono::DateTime<chrono::Utc>| t.to_rfc3339();

    // No baseline (never fetched): configured value, not widened.
    let (h, widened) = fetcher::smart_retro_hours(24.0, None, now);
    assert_eq!(h, 24.0);
    assert!(!widened);

    // Recent baseline (1 h ago) with a 24 h window: window dominates —
    // required = 1 + 0.5 = 1.5 h < 24 h, so no widening.
    let recent = iso(now - chrono::Duration::hours(1));
    let (h, widened) = fetcher::smart_retro_hours(24.0, Some(&recent), now);
    assert_eq!(h, 24.0);
    assert!(!widened);

    // Stale baseline (72 h ago) with a 24 h window: required = 72 + 0.5 h,
    // so the window widens to cover the gap plus the 30-minute margin.
    let stale = iso(now - chrono::Duration::hours(72));
    let (h, widened) = fetcher::smart_retro_hours(24.0, Some(&stale), now);
    assert!(widened, "72 h gap must widen a 24 h window");
    assert!(
        (h - 72.5).abs() < 1e-6,
        "expected ~72.5 h effective window, got {h}"
    );

    // The window never shrinks below configured, even for a future baseline
    // (clock skew): required < configured → configured, not widened.
    let future = iso(now + chrono::Duration::hours(2));
    let (h, widened) = fetcher::smart_retro_hours(24.0, Some(&future), now);
    assert_eq!(h, 24.0);
    assert!(!widened);

    // Margin constant is the documented 30 minutes.
    assert_eq!(fetcher::SMART_FETCH_MARGIN_HOURS, 0.5);
}

#[test]
fn record_cycle_stamps_success_baseline_only_when_succeeded() {
    // SPEC-011 §11.4: last_fetch stamps every cycle; last_success_fetch
    // advances only on a successful retrieval.
    let dir = temp_data_dir("smartstamp");
    // SPEC-001 §1.4 shape — see `corrupt_index_record_cycle_reports_dedup_reset`.
    let id = "abcdef0123456789";
    let res = serde_json::json!({"fetched": 0, "newConversations": 0, "errors": []});

    // A failed cycle: last_fetch set, last_success_fetch stays None.
    fetcher::record_cycle(&dir, id, &res, Some("boom"), false).unwrap();
    let st = fetcher::mailbox_status(&dir, id);
    assert!(st.last_fetch.is_some(), "last_fetch stamps on failure");
    assert!(
        st.last_success_fetch.is_none(),
        "last_success_fetch must not advance on failure"
    );
    assert_eq!(st.error.as_deref(), Some("boom"));

    // A successful cycle: both advance.
    fetcher::record_cycle(&dir, id, &res, None, true).unwrap();
    let st = fetcher::mailbox_status(&dir, id);
    assert!(st.last_fetch.is_some());
    assert!(
        st.last_success_fetch.is_some(),
        "last_success_fetch stamps on success"
    );
    assert!(st.error.is_none());

    cleanup(&dir);
}

#[test]
fn smart_fetch_on_fresh_install_is_empty_success() {
    // SPEC-011 §11.3: fresh install (no config.json) → empty result, exit 0.
    let dir = temp_data_dir("smartfresh");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_smart(&dir));
    assert_eq!(result.fetched, 0);
    assert_eq!(result.new_conversations, 0);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.mailboxes.is_empty());
    assert!(result.touched.is_empty());
    cleanup(&dir);
}

// ---------------------------------------------------------------------------
// Batch A regressions: daemon scheduling, path containment, smart-fetch
// reporting, and status semantics.
// ---------------------------------------------------------------------------

#[test]
fn mailbox_due_indices_respect_per_mailbox_interval() {
    crypto::set_machine_key_override(Some("due-test-machine"));
    let dir = temp_data_dir("due");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "due@example.com", "pw");
    mb.fetch_interval_hours = 24.0;
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).unwrap();

    // Never fetched → due.
    assert_eq!(fetcher::mailbox_due_indices(&dir), vec![0]);

    // Recently fetched with a 24 h interval → not due.
    let now = chrono::Utc::now();
    let index = serde_json::json!({
        "last_fetch": now.to_rfc3339(),
        "last_success_fetch": now.to_rfc3339(),
    });
    fs::write(
        dir.join(format!(
            "fetch-index-{}.json",
            config::mailbox_id("due@example.com")
        )),
        serde_json::to_string(&index).unwrap(),
    )
    .unwrap();
    assert!(fetcher::mailbox_due_indices(&dir).is_empty());

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[test]
fn conversations_show_rejects_paths_outside_conversation_dir() {
    let dir = temp_data_dir("showpath");
    let conv = dir.join("conversations");
    fs::create_dir_all(&conv).unwrap();
    fs::write(dir.join("outside.md"), "# outside\n").unwrap();

    let err = tracker::show_conversation(&dir, "../../outside.md").unwrap_err();
    assert!(err.contains("conversation not found"), "{err}");
    let err =
        tracker::show_conversation(&dir, dir.join("outside.md").to_str().unwrap()).unwrap_err();
    assert!(err.contains("conversation not found"), "{err}");

    // Invalid non-system names are rejected even when they end in .md.
    let invalid = vec![
        "ABCDEF0123456789ABCDEF0123456789.md".to_owned(),
        "short.md".to_owned(),
        format!("{}.md", "a".repeat(65)),
    ];
    for name in invalid {
        let err = tracker::show_conversation(&dir, &name).unwrap_err();
        assert!(err.contains("conversation not found"), "{name}: {err}");
    }

    // A valid system-generated name still works.
    let name = tracker::compute_file_name("inside", "mailbox-id");
    fs::write(conv.join(&name), "# inside\n").unwrap();
    assert!(tracker::show_conversation(&dir, &name).is_ok());

    cleanup(&dir);
}

#[test]
fn smart_fetch_reports_enabled_unconfigured_mailbox() {
    crypto::set_machine_key_override(Some("smart-unconfigured-machine"));
    let dir = temp_data_dir("smartunconfigured");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes
        .push(config::ImapMailboxConfig::new("", "", ""));
    config::save(&dir, &cfg).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(fetcher::run_cycle_smart(&dir));
    assert_eq!(result.mailboxes.len(), 1);
    assert_eq!(result.mailboxes[0].email, "");
    assert!(!result.mailboxes[0].widened);
    assert_eq!(
        result.mailboxes[0].retro_hours_used,
        config::DEFAULT_RETRO_HOURS
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[test]
fn tracker_write_failure_returns_error_and_leaves_index_untouched() {
    let dir = temp_data_dir("trackerwritefail");
    let conv = dir.join("conversations");
    fs::create_dir_all(&conv).unwrap();
    let file_name = tracker::compute_file_name("broken", "mailbox-id");
    // A directory at the target path makes the atomic conversation write fail.
    fs::create_dir(conv.join(&file_name)).unwrap();
    let index_path = dir.join(format!("fetch-index-mailbox-id.json"));
    let before = fs::read_to_string(&index_path).unwrap_or_default();

    let email = tracker::FetchedEmail {
        from_name: "Sender".into(),
        from_addr: "sender@example.com".into(),
        to: vec![("Recipient".into(), "user@example.com".into())],
        cc: vec![],
        bcc: vec![],
        date: "2026-12-26T00:00:00Z".into(),
        subject: "broken".into(),
        body: "body".into(),
    };
    let result = tracker::add_email_to_conversation(
        &dir,
        &email,
        "mailbox-id",
        "user@example.com",
        &summarize::heuristic_summarize,
        None,
    );
    assert!(result.is_err(), "{:?}", result);
    let after = fs::read_to_string(&index_path).unwrap_or_default();
    assert_eq!(
        before, after,
        "failed tracker write must not mutate dedup state"
    );

    cleanup(&dir);
}

#[test]
fn status_does_not_report_next_fetch_for_disabled_mailbox() {
    crypto::set_machine_key_override(Some("status-disabled-machine"));
    let dir = temp_data_dir("statusdisabled");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "disabled@example.com", "pw");
    mb.enabled = false;
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).unwrap();

    let status = fetcher::status(&dir);
    assert_eq!(status["daemon"], "stopped");
    assert!(status["lastFetch"].is_null());
    assert!(status["nextFetch"].is_null());

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[tokio::test]
async fn fetch_login_error_is_redacted_and_recorded_as_stable_category() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let dir = temp_data_dir("imap-redaction");
    let mb = config::ImapMailboxConfig::new("gmail", "user@example.com", "password-like-secret");
    let (client_stream, server_stream) = tokio::io::duplex(1024);
    let server = tokio::spawn(async move {
        let mut reader = tokio::io::BufReader::new(server_stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read command");
        assert!(line.contains("LOGIN"), "unexpected command: {line}");
        reader
            .write_all(b"A1 BAD leaked-server-detail password-like-secret\r\n")
            .await
            .expect("write response");
    });

    let client = imap::ImapClient::new(client_stream);
    let result = fetcher::run_cycle_with_client(client, &dir, &mb, 24.0).await;

    assert_eq!(result.errors, vec!["IMAP authentication failed"]);
    let status = fetcher::mailbox_status(&dir, &mb.id);
    assert_eq!(status.error.as_deref(), Some("IMAP authentication failed"));

    let index_path = dir.join(format!("fetch-index-{}.json", mb.id));
    assert!(dir.join(format!("fetch-index-{}.lock", mb.id)).is_file());
    let raw = fs::read_to_string(index_path).unwrap();
    assert!(!raw.contains("leaked-server-detail"), "{raw}");
    assert!(!raw.contains("password-like-secret"), "{raw}");

    server.await.unwrap();
    cleanup(&dir);
}

#[test]
fn write_atomic_cleans_temp_when_rename_fails() {
    let dir = temp_data_dir("atomic-rename-fail");
    let target_dir = dir.join("target-dir");
    fs::create_dir_all(&target_dir).unwrap();

    let err = write_atomic(&target_dir, "data", 0o600).unwrap_err();
    assert!(
        err.raw_os_error().is_some(),
        "expected an OS rename error: {err}"
    );
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name() != "target-dir")
        .collect();
    assert!(leftovers.is_empty(), "no temp files left: {leftovers:?}");
    cleanup(&dir);
}

#[test]
fn write_atomic_concurrent_writers_leave_no_temp_files() {
    let dir = temp_data_dir("atomic-concurrent");
    let target = dir.join("out.txt");
    let mut handles = Vec::new();
    for i in 0..8 {
        let target = target.clone();
        handles.push(std::thread::spawn(move || {
            write_atomic(&target, &format!("value-{i}"), 0o600).unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert!(target.is_file());
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name() != "out.txt")
        .collect();
    assert!(leftovers.is_empty(), "no temp files left: {leftovers:?}");
    cleanup(&dir);
}

#[test]
fn config_and_conversation_lock_files_are_created() {
    crypto::set_machine_key_override(Some("lock-files-machine"));
    let dir = temp_data_dir("lock-files");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "user@example.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();
    let held =
        mail_assistant_pro::backend::lock::FileLock::acquire(&dir.join("config.lock")).unwrap();
    assert!(dir.join("config.lock").is_file());
    let second = mail_assistant_pro::backend::lock::FileLock::try_acquire(&dir.join("config.lock"));
    assert!(second.is_err(), "config lock should be exclusive");
    drop(held);

    let email = tracker::FetchedEmail {
        from_name: "Alice".into(),
        from_addr: "alice@example.com".into(),
        to: vec![("Bob".into(), "bob@example.com".into())],
        cc: vec![],
        bcc: vec![],
        date: "2026-12-26T00:00:00Z".into(),
        subject: "Locks".into(),
        body: "body".into(),
    };
    let (file_name, _) = tracker::add_email_to_conversation(
        &dir,
        &email,
        "mailbox-id",
        "user@example.com",
        &summarize::heuristic_summarize,
        None,
    )
    .unwrap();
    let lock_path = dir.join("conversations").join(format!("{file_name}.lock"));
    assert!(lock_path.is_file());
    let conv_path = dir.join("conversations").join(&file_name);
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&conv_path), 0o600);
    assert_eq!(mode(&lock_path), 0o600);

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[tokio::test]
async fn fetch_index_save_failure_is_reported_and_does_not_restore_stale_state() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let dir = temp_data_dir("imap-index-save-fail");
    let mb = config::ImapMailboxConfig::new("gmail", "user@example.com", "password-like-secret");
    // Make the index target a directory so the atomic write cannot succeed.
    let index_dir = dir.join(format!("fetch-index-{}.json", mb.id));
    fs::create_dir_all(&index_dir).unwrap();

    let (client_stream, server_stream) = tokio::io::duplex(4096);
    let server = tokio::spawn(async move {
        let mut reader = tokio::io::BufReader::new(server_stream);
        let mut line = String::new();
        for response in [
            "A1 OK LOGIN completed\r\n",
            "A2 OK SELECT completed\r\n",
            "A3 OK SEARCH completed\r\n",
        ] {
            reader.read_line(&mut line).await.expect("read command");
            line.clear();
            reader
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        }
    });

    let client = imap::ImapClient::new(client_stream);
    let result = fetcher::run_cycle_with_client(client, &dir, &mb, 24.0).await;
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.contains("fetch index save failed")),
        "{:?}",
        result.errors
    );
    assert!(!result.mailbox_succeeded);
    assert!(index_dir.is_dir());
    server.await.unwrap();
    cleanup(&dir);
}

#[tokio::test]
async fn corrupt_fetch_index_is_quarantined_and_cycle_continues() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let dir = temp_data_dir("imap-index-corrupt");
    let mb = config::ImapMailboxConfig::new("gmail", "user@example.com", "password-like-secret");
    let index_path = dir.join(format!("fetch-index-{}.json", mb.id));
    fs::write(&index_path, "{ not json").unwrap();

    let (client_stream, server_stream) = tokio::io::duplex(4096);
    let server = tokio::spawn(async move {
        let mut reader = tokio::io::BufReader::new(server_stream);
        let mut line = String::new();
        for response in [
            "A1 OK LOGIN completed\r\n",
            "A2 OK SELECT completed\r\n",
            "A3 OK SEARCH completed\r\n",
        ] {
            reader.read_line(&mut line).await.expect("read command");
            line.clear();
            reader
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        }
    });

    let client = imap::ImapClient::new(client_stream);
    let result = fetcher::run_cycle_with_client(client, &dir, &mb, 24.0).await;
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.contains("fetch index was corrupt, dedup state was reset")),
        "{:?}",
        result.errors
    );
    assert!(!index_path.exists() || index_path.is_file());
    let quarantines: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(&format!("fetch-index-{}.corrupt-", mb.id))
        })
        .collect();
    assert_eq!(quarantines.len(), 1);
    server.await.unwrap();
    cleanup(&dir);
}

#[test]
fn deep_link_config_helpers_refuse_corrupt_config() {
    crypto::set_machine_key_override(Some("deep-link-corrupt-machine"));
    let dir = temp_data_dir("deep-link-corrupt");
    fs::write(dir.join("config.json"), "{ not json").unwrap();

    let err = config::update_email(&dir, "new@gmail.com").unwrap_err();
    assert!(
        matches!(err, provider::ProviderError::Persistence { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("quarantined"), "{err}");
    assert!(!dir.join("config.json").exists());

    fs::write(dir.join("config.json"), "{ not json").unwrap();
    let err = config::update_app_password(&dir, "new-password").unwrap_err();
    assert!(err.contains("quarantined"), "{err}");
    assert!(!dir.join("config.json").exists());

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[tokio::test]
async fn successful_empty_cycle_reports_explicit_success() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let dir = temp_data_dir("imap-cycle-success");
    let mb = config::ImapMailboxConfig::new("gmail", "user@example.com", "password-like-secret");
    let (client_stream, server_stream) = tokio::io::duplex(4096);
    let server = tokio::spawn(async move {
        let mut reader = tokio::io::BufReader::new(server_stream);
        let mut line = String::new();
        for response in [
            "A1 OK LOGIN completed\r\n",
            "A2 OK SELECT completed\r\n",
            "A3 OK SEARCH completed\r\n",
        ] {
            reader.read_line(&mut line).await.expect("read command");
            line.clear();
            reader
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        }
    });
    let client = imap::ImapClient::new(client_stream);
    let result = fetcher::run_cycle_with_client(client, &dir, &mb, 24.0).await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.mailbox_succeeded);
    server.await.unwrap();
    cleanup(&dir);
}

#[test]
fn daemon_backoff_honors_next_attempt_without_last_fetch() {
    crypto::set_machine_key_override(Some("daemon-backoff-no-last-machine"));
    let dir = temp_data_dir("daemon-backoff-no-last");
    let mut cfg = config::AppConfig::initial();
    cfg.mailboxes.push(config::ImapMailboxConfig::new(
        "gmail",
        "nolast@example.com",
        "pw",
    ));
    config::save(&dir, &cfg).unwrap();
    let id = cfg.mailboxes[0].id.clone();

    let mut backoff = fetcher::DaemonBackoff::default();
    assert_eq!(backoff.due_indices(&dir), vec![0]);
    for _ in 0..3 {
        backoff.record_failure(&id);
    }
    assert!(
        backoff.due_indices(&dir).is_empty(),
        "in-memory next-attempt must suppress immediate retry after failure"
    );

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[test]
fn daemon_backoff_delay_doubles_and_caps() {
    assert_eq!(fetcher::backoff_delay(0), std::time::Duration::ZERO);
    assert_eq!(fetcher::backoff_delay(1), fetcher::BACKOFF_BASE);
    assert_eq!(fetcher::backoff_delay(2), fetcher::BACKOFF_BASE * 2);
    assert_eq!(fetcher::backoff_delay(3), fetcher::BACKOFF_BASE * 4);
    assert_eq!(fetcher::backoff_delay(9), fetcher::BACKOFF_BASE * 256);
    assert_eq!(fetcher::backoff_delay(10), fetcher::BACKOFF_CAP);
    assert_eq!(fetcher::backoff_delay(30), fetcher::BACKOFF_CAP);
    assert_eq!(fetcher::backoff_delay(31), fetcher::BACKOFF_CAP);
}

#[test]
fn daemon_backoff_requires_interval_and_recorded_attempt() {
    crypto::set_machine_key_override(Some("daemon-backoff-machine"));
    let dir = temp_data_dir("daemon-backoff");
    let mut cfg = config::AppConfig::initial();
    let mut mb = config::ImapMailboxConfig::new("gmail", "backoff@example.com", "pw");
    mb.fetch_interval_hours = 0.05; // 3 minutes
    cfg.mailboxes.push(mb);
    config::save(&dir, &cfg).unwrap();
    let id = cfg.mailboxes[0].id.clone();

    let now = chrono::Utc::now();
    let last = now - chrono::Duration::minutes(10);
    let index = serde_json::json!({
        "last_fetch": last.to_rfc3339(),
        "last_success_fetch": last.to_rfc3339(),
    });
    fs::write(
        dir.join(format!("fetch-index-{id}.json")),
        serde_json::to_string(&index).unwrap(),
    )
    .unwrap();

    let mut backoff = fetcher::DaemonBackoff::default();
    assert_eq!(backoff.due_indices(&dir), vec![0]);

    backoff.record_failure(&id);
    backoff.record_failure(&id);
    backoff.record_failure(&id);
    assert_eq!(backoff.failures(&id), 3);
    assert!(
        backoff.due_indices(&dir).is_empty(),
        "20-minute backoff should suppress a 10-minute-old last fetch"
    );

    let older = now - chrono::Duration::minutes(30);
    let index = serde_json::json!({
        "last_fetch": older.to_rfc3339(),
        "last_success_fetch": older.to_rfc3339(),
    });
    fs::write(
        dir.join(format!("fetch-index-{id}.json")),
        serde_json::to_string(&index).unwrap(),
    )
    .unwrap();
    assert!(
        backoff.due_indices(&dir).is_empty(),
        "an old persisted timestamp must not advance the in-memory retry deadline"
    );

    backoff.record_success(&id);
    assert_eq!(backoff.failures(&id), 0);
    assert_eq!(backoff.due_indices(&dir), vec![0]);

    crypto::set_machine_key_override(None);
    cleanup(&dir);
}

#[tokio::test]
async fn mailbox_cycle_deadline_cancels_stalled_client() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    let dir = temp_data_dir("imap-cycle-deadline");
    let mb = config::ImapMailboxConfig::new("gmail", "user@example.com", "password-like-secret");
    let (client_stream, mut server_stream) = tokio::io::duplex(4096);
    let server = tokio::spawn(async move {
        let mut reader = tokio::io::BufReader::new(&mut server_stream);
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap_or(0) > 0 {
            let _ = server_stream.write_all(b"A1 OK LOGIN completed\r\n").await;
        }
        // Stall: never answer SELECT. The client cycle deadline must fire.
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    });

    let client = imap::ImapClient::new(client_stream);
    let result = fetcher::run_cycle_with_client_deadline(
        client,
        &dir,
        &mb,
        24.0,
        std::time::Duration::from_millis(100),
    )
    .await;
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.contains("mailbox fetch cycle timed out")),
        "{:?}",
        result.errors
    );
    assert!(!result.mailbox_succeeded);
    server.abort();
    cleanup(&dir);
}

#[tokio::test]
async fn mailbox_cycle_deadline_fires_while_index_lock_is_contended() {
    let dir = temp_data_dir("imap-cycle-lock-deadline");
    let mb = config::ImapMailboxConfig::new("gmail", "user@example.com", "password-like-secret");
    let held = mail_assistant_pro::backend::lock::FileLock::acquire(
        &dir.join(format!("fetch-index-{}.lock", mb.id)),
    )
    .unwrap();

    let (client_stream, _server_stream) = tokio::io::duplex(64);
    let client = imap::ImapClient::new(client_stream);
    let result = fetcher::run_cycle_with_client_deadline(
        client,
        &dir,
        &mb,
        24.0,
        std::time::Duration::from_millis(100),
    )
    .await;
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.contains("mailbox fetch cycle timed out")),
        "{:?}",
        result.errors
    );
    assert!(!result.mailbox_succeeded);
    drop(held);
    cleanup(&dir);
}

#[test]
fn start_daemon_waits_for_ready_and_rejects_duplicate() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("start-daemon");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let pid = fetcher::start_daemon_with_exe(&dir, exe)
        .unwrap_or_else(|e| panic!("start daemon failed in {}: {e}", dir.display()));
    assert!(fetcher::daemon_pid_with_exe(&dir, exe).is_some());
    assert!(dir.join("daemon.lock").is_file());
    assert!(dir.join("daemon.json").is_file());
    assert!(dir.join("daemon.ready").is_file());

    let err = fetcher::start_daemon_with_exe(&dir, exe).unwrap_err();
    assert!(err.starts_with("daemon_already_running"), "{err}");

    fetcher::stop_daemon_wait_with_exe(&dir, std::time::Duration::from_secs(2), exe)
        .expect("stop daemon");
    assert!(fetcher::daemon_pid_with_exe(&dir, exe).is_none());
    cleanup(&dir);
    let _ = pid;
}

#[cfg(unix)]
#[test]
fn daemon_pid_recovers_missing_pid_file_from_live_lock() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-recover-missing-pid");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let pid = fetcher::start_daemon_with_exe(&dir, exe).expect("start daemon");

    fs::remove_file(fetcher::daemon_pid_path(&dir)).expect("remove pid file");
    assert_eq!(
        fetcher::daemon_pid_with_exe(&dir, exe),
        Some(pid),
        "live ownership lock must recover the owner even without daemon.pid"
    );

    fetcher::stop_daemon_wait_with_exe(&dir, std::time::Duration::from_secs(2), exe)
        .expect("stop daemon");
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn daemon_pid_rejects_wrong_executable_under_live_lock() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-wrong-exe");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let mut child = std::process::Command::new(exe)
        .arg("--daemon")
        .env("MAIL_ASSISTANT_DATA", &dir)
        .spawn()
        .expect("spawn daemon");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(dir.join("daemon.ready").is_file() && fetcher::daemon_pid_with_exe(&dir, exe).is_some())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "daemon did not become ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // Tamper only the executable identity. The live lock and process-start
    // token remain valid, so this isolates executable-path validation.
    let mut identity: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("daemon.json")).unwrap()).unwrap();
    identity["exe"] = serde_json::Value::String("/not/the/running/daemon".to_owned());
    let tampered = serde_json::to_string_pretty(&identity).unwrap();
    fs::write(dir.join("daemon.json"), &tampered).unwrap();
    fs::write(dir.join("daemon.ready"), &tampered).unwrap();

    assert!(
        fetcher::daemon_pid_with_exe(&dir, exe).is_none(),
        "a live lock with the wrong executable identity must not qualify"
    );
    assert!(
        child.try_wait().expect("child still running").is_none(),
        "invalid identity must not be signaled"
    );
    let _ = child.kill();
    let _ = child.wait();
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn daemon_pid_rejects_partially_corrupted_ready_marker() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-ready-mismatch");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let mut child = std::process::Command::new(exe)
        .arg("--daemon")
        .env("MAIL_ASSISTANT_DATA", &dir)
        .spawn()
        .expect("spawn daemon");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(dir.join("daemon.ready").is_file() && fetcher::daemon_pid_with_exe(&dir, exe).is_some())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "daemon did not become ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // Keep daemon.json authoritative and corrupt only the ready marker's
    // process-start token and executable. The two files must agree exactly.
    let identity: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("daemon.json")).unwrap()).unwrap();
    let mut corrupted = identity.clone();
    corrupted["process_start"] = serde_json::Value::String("999999999999999999.000000".to_owned());
    corrupted["exe"] = serde_json::Value::String("/not/the/ready/executable".to_owned());
    fs::write(
        dir.join("daemon.ready"),
        serde_json::to_string_pretty(&corrupted).unwrap(),
    )
    .unwrap();

    assert!(
        fetcher::daemon_pid_with_exe(&dir, exe).is_none(),
        "a ready marker that disagrees with daemon.json must not qualify the PID"
    );
    assert!(
        child.try_wait().expect("child still running").is_none(),
        "invalid identity must not be signaled"
    );
    let _ = child.kill();
    let _ = child.wait();
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn stale_lock_owner_without_metadata_or_matching_exe_is_rejected() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-stale-lock-owner");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let mut unrelated = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn unrelated process");
    let held = mail_assistant_pro::backend::lock::FileLock::acquire(
        &mail_assistant_pro::backend::fetcher::daemon_lock_path(&dir),
    )
    .expect("hold daemon lock");

    // Simulate a crash between lock acquisition and identity publication: the
    // lock is held, but its owner PID names an unrelated live process.
    fs::write(
        mail_assistant_pro::backend::fetcher::daemon_lock_path(&dir),
        unrelated.id().to_string(),
    )
    .expect("write stale owner");
    fs::write(fetcher::daemon_pid_path(&dir), unrelated.id().to_string()).expect("write stale pid");

    assert!(
        fetcher::daemon_pid_with_exe(&dir, exe).is_none(),
        "missing metadata must not recover a lock-owner PID whose executable does not match"
    );
    assert!(
        unrelated
            .try_wait()
            .expect("unrelated still running")
            .is_none(),
        "unverified lock owner must not be signaled"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
    drop(held);
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn stale_ready_marker_is_removed_before_a_new_start() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-stale-ready");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    fs::write(
        dir.join("daemon.ready"),
        r#"{"pid":999999,"started_at":"stale"}"#,
    )
    .expect("write stale ready");

    let pid = fetcher::start_daemon_with_exe(&dir, exe).expect("start daemon");
    let ready: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("daemon.ready")).unwrap()).unwrap();
    assert_eq!(ready["pid"], pid);
    assert_eq!(ready["started_at"].as_str().unwrap().len() > 0, true);

    fetcher::stop_daemon_wait_with_exe(&dir, std::time::Duration::from_secs(2), exe)
        .expect("stop daemon");
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn failed_daemon_start_leaves_no_untracked_child() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-failed-start");
    let err = fetcher::start_daemon_with_exe(&dir, std::path::Path::new("/usr/bin/false"))
        .expect_err("false executable must fail readiness");
    assert_eq!(err, "daemon_start_failed");
    assert!(!dir.join("daemon.pid").exists());
    assert!(!dir.join("daemon.json").exists());
    assert!(!dir.join("daemon.ready").exists());
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn concurrent_daemon_starts_produce_one_daemon() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-concurrent-starts");
    let exe = std::path::PathBuf::from(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let dir = dir.as_path();
                let exe = exe.as_path();
                scope.spawn(move || fetcher::start_daemon_with_exe(dir, exe))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("start thread"))
            .collect::<Vec<_>>()
    });

    let successes: Vec<u32> = results
        .iter()
        .filter_map(|result| result.as_ref().ok().copied())
        .collect();
    assert_eq!(successes.len(), 1, "{results:?}");
    assert!(
        results.iter().any(|result| result
            .as_ref()
            .err()
            .is_some_and(|e| e.starts_with("daemon_already_running"))),
        "{results:?}"
    );

    fetcher::stop_daemon_wait_with_exe(&dir, std::time::Duration::from_secs(2), &exe)
        .expect("stop daemon");
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn daemon_pid_rejects_stale_process_start_with_correct_executable() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-stale-process-start");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let mut child = std::process::Command::new(exe)
        .arg("--daemon")
        .env("MAIL_ASSISTANT_DATA", &dir)
        .spawn()
        .expect("spawn daemon");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(dir.join("daemon.ready").is_file() && fetcher::daemon_pid_with_exe(&dir, exe).is_some())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "daemon did not become ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // Isolate process-start validation: executable and PIDs remain correct,
    // but both metadata files name a different process generation.
    let mut identity: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.join("daemon.json")).unwrap()).unwrap();
    identity["process_start"] = serde_json::Value::String("1.000000".to_owned());
    let raw = serde_json::to_string_pretty(&identity).unwrap();
    fs::write(dir.join("daemon.json"), &raw).unwrap();
    fs::write(dir.join("daemon.ready"), &raw).unwrap();

    assert!(
        fetcher::daemon_pid_with_exe(&dir, exe).is_none(),
        "a stale process-start token must reject an otherwise correct executable identity"
    );
    assert!(
        child.try_wait().expect("child still running").is_none(),
        "invalid identity must not be signaled"
    );
    let _ = child.kill();
    let _ = child.wait();
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn daemon_pid_recovers_completely_missing_metadata_from_live_lock() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-missing-metadata");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let pid = fetcher::start_daemon_with_exe(&dir, exe).expect("start daemon");

    fs::remove_file(dir.join("daemon.json")).expect("remove json");
    fs::remove_file(dir.join("daemon.ready")).expect("remove ready");
    assert_eq!(
        fetcher::daemon_pid_with_exe(&dir, exe),
        Some(pid),
        "a live lock plus matching executable must recover a daemon with no metadata pair"
    );

    fetcher::stop_daemon_wait_with_exe(&dir, std::time::Duration::from_secs(2), exe)
        .expect("stop daemon");
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn invalid_pid_values_are_rejected_before_os_calls() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-invalid-pids");
    fs::write(fetcher::daemon_pid_path(&dir), "0").expect("write zero pid");
    assert!(fetcher::daemon_pid(&dir).is_none());

    fs::write(fetcher::daemon_pid_path(&dir), u32::MAX.to_string()).expect("write oversized pid");
    assert!(fetcher::daemon_pid(&dir).is_none());

    // An invalid lock-owner record must not become a signal target even while
    // the lock is held by this test process.
    let held = mail_assistant_pro::backend::lock::FileLock::acquire(
        &mail_assistant_pro::backend::fetcher::daemon_lock_path(&dir),
    )
    .expect("hold daemon lock");
    fs::write(
        mail_assistant_pro::backend::fetcher::daemon_lock_path(&dir),
        "0",
    )
    .expect("write invalid lock owner");
    assert!(fetcher::daemon_pid(&dir).is_none());
    drop(held);
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn daemon_pid_rejects_metadata_when_lock_owner_disagrees() {
    let dir = temp_data_dir("daemon-lock-owner-mismatch");
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_mail-assistant-pro"));
    let mut daemon = std::process::Command::new(exe)
        .arg("--daemon")
        .env("MAIL_ASSISTANT_DATA", &dir)
        .spawn()
        .expect("spawn daemon");
    let mut unrelated = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn unrelated process");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(dir.join("daemon.ready").is_file() && fetcher::daemon_pid_with_exe(&dir, exe).is_some())
    {
        assert!(
            std::time::Instant::now() < deadline,
            "daemon did not become ready"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    // The real daemon still holds the flock, but its owner-PID record names a
    // different live process. Metadata alone must not identify the signal target.
    fs::write(
        mail_assistant_pro::backend::fetcher::daemon_lock_path(&dir),
        unrelated.id().to_string(),
    )
    .expect("overwrite lock owner record");

    assert!(
        fetcher::daemon_pid_with_exe(&dir, exe).is_none(),
        "valid metadata must be rejected when it disagrees with the lock-owner PID"
    );
    assert!(
        daemon.try_wait().expect("daemon still running").is_none(),
        "daemon process must remain runnable for cleanup"
    );
    assert!(
        unrelated
            .try_wait()
            .expect("unrelated still running")
            .is_none(),
        "unrelated process must not be signaled"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
    let _ = daemon.kill();
    let _ = daemon.wait();
    cleanup(&dir);
}

#[cfg(unix)]
#[test]
fn pid_reuse_behind_live_lock_is_rejected() {
    let _daemon_guard = daemon_test_guard();
    let dir = temp_data_dir("daemon-pid-reuse");
    let held = mail_assistant_pro::backend::lock::FileLock::acquire(
        &mail_assistant_pro::backend::fetcher::daemon_lock_path(&dir),
    )
    .expect("hold daemon lock");
    let pid = std::process::id();
    fs::write(dir.join("daemon.lock"), pid.to_string()).expect("write lock pid");
    fs::write(fetcher::daemon_pid_path(&dir), pid.to_string()).expect("write pid file");

    // This is the same shape as a reused PID: the process is alive and holds
    // the lock, but the lifecycle metadata belongs to a different generation.
    let identity = serde_json::json!({
        "pid": pid,
        "started_at": "2000-01-01T00:00:00Z",
        "process_start": "1.000000",
        "exe": "/some/other/executable",
    });
    let raw = serde_json::to_string_pretty(&identity).unwrap();
    fs::write(dir.join("daemon.json"), &raw).unwrap();
    fs::write(dir.join("daemon.ready"), &raw).unwrap();

    assert!(
        fetcher::daemon_pid(&dir).is_none(),
        "inconsistent lifecycle metadata must never qualify a live PID"
    );
    drop(held);
    cleanup(&dir);
}
