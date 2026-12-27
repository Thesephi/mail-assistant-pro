//! Hermetic CLI-lifecycle integration test (SPEC-006 §6.4 / acceptance #4).
//!
//! Drives the *actual* binary (not the library) through the full agent
//! lifecycle against an isolated `data/` dir (via `MAIL_ASSISTANT_DATA`):
//! fresh-install reads (empty state, no config) → config set (lazy
//! creation) → a conversation file → conversations list/show, and verifies
//! the on-disk file modes and JSON error contract. There is no setup/auth
//! step — the front gate was removed (SPEC-001 §1.1, SPEC-006 §6.4).
//! The network fetch cycle (real Gmail) is out of scope here — it needs a
//! live mailbox (acceptance #3).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Output;

fn bin() -> PathBuf {
    // cargo sets CARGO_BIN_EXE_<name> for integration tests; fall back to
    // the debug target dir.
    std::env::var("CARGO_BIN_EXE_mail-assistant-pro")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let mut p = std::env::current_exe().unwrap();
            p.pop(); // deps
            p.pop(); // debug
            p.push("mail-assistant-pro");
            p
        })
}

fn temp_data_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "map-cli-{}-{}-{}",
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

/// Run the binary with an isolated data dir; returns the `Output`.
fn run(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .env("MAIL_ASSISTANT_DATA", data_dir)
        .args(args)
        .output()
        .expect("spawn mail-assistant-pro")
}

fn run_ok(data_dir: &Path, args: &[&str]) -> serde_json::Value {
    let out = run(data_dir, args);
    assert!(
        out.status.success(),
        "expected success for {:?}: stderr={:?}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    let trimmed = std::str::from_utf8(&out.stdout)
        .expect("utf8 stdout")
        .trim();
    if trimmed.is_empty() {
        return serde_json::json!({});
    }
    serde_json::from_slice(trimmed.as_bytes()).expect("stdout is JSON")
}

/// `conversations show` prints the raw markdown (not JSON).
fn run_ok_text(data_dir: &Path, args: &[&str]) -> String {
    let out = run(data_dir, args);
    assert!(
        out.status.success(),
        "expected success for {:?}: stderr={:?}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

fn run_err_code(data_dir: &Path, args: &[&str]) -> serde_json::Value {
    let out = run(data_dir, args);
    assert!(!out.status.success(), "expected failure for {:?}", args);
    let err: serde_json::Value = serde_json::from_slice(&out.stderr).expect("stderr is JSON");
    assert!(
        err.get("error").is_some(),
        "error JSON must carry a stable code: {err}"
    );
    err
}

#[test]
fn full_agent_lifecycle_via_cli() {
    let data = temp_data_dir("lifecycle");

    // 1) Fresh install: every read command works with NO config.json at
    //    all (SPEC-006 §6.4 — no setup, no session, empty state).
    assert!(!data.join("config.json").exists());
    let fresh_list = run_ok(&data, &["mailbox", "list"]);
    assert_eq!(fresh_list["mailboxes"].as_array().unwrap().len(), 0);
    let fresh_get = run_ok(&data, &["config", "get"]);
    assert_eq!(fresh_get["mailboxes"].as_array().unwrap().len(), 0);
    let fresh_status = run_ok(&data, &["status"]);
    assert_eq!(fresh_status["daemon"], "stopped");
    let fresh_convs = run_ok(&data, &["conversations", "list"]);
    assert_eq!(fresh_convs["conversations"].as_array().unwrap().len(), 0);
    let fresh_fetch = run_ok(&data, &["fetch", "run"]);
    assert_eq!(fresh_fetch["fetched"], 0);
    assert_eq!(fresh_fetch["errors"].as_array().unwrap().len(), 0);
    // `fetch run` on a fresh install must not have created a config file.
    assert!(!data.join("config.json").exists());
    // The removed auth/session commands no longer exist on the CLI surface.
    let gone = run(
        &data,
        &["auth", "login", "--username", "x", "--password", "y"],
    );
    assert!(!gone.status.success());
    let gone_setup = run(&data, &["setup", "--username", "x", "--password", "y"]);
    assert!(!gone_setup.status.success());

    // 2) config set (lazy creation), then config get is redacted (no secret
    //    in the output).
    run_ok(
        &data,
        &[
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password",
            "abcd1234efgh5678",
            "--interval",
            "2",
            "--retro",
            "48",
        ],
    );
    let cfg = run_ok(&data, &["config", "get"]);
    let cfg_text = cfg.to_string();
    assert!(
        !cfg_text.contains("abcd1234efgh5678"),
        "app password leaked in config get: {cfg_text}"
    );
    // SPEC-001 §1.4: the redacted view is a `mailboxes` array.
    assert_eq!(cfg["mailboxes"][0]["email"], "agent@gmail.com");
    assert_eq!(cfg["mailboxes"][0]["fetchIntervalHours"], 2);
    assert_eq!(cfg["mailboxes"][0]["fetchRetroHours"], 48);
    assert_eq!(cfg["mailboxes"][0]["gated"], false);
    let mailbox_id = cfg["mailboxes"][0]["id"].as_str().unwrap().to_owned();

    // 2b) mailbox CLI (SPEC-009 §9.2): the public binary registers the
    //     free policy and therefore rejects a second mailbox without
    //     mutating the config.
    let mlist = run_ok(&data, &["mailbox", "list"]);
    assert_eq!(mlist["mailboxes"].as_array().unwrap().len(), 1);
    let add2 = run_err_code(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "second@gmail.com",
            "--app-password",
            "wxyz9876uvts5432",
        ],
    );
    assert_eq!(add2["error"], "paid_plan_required");
    let mlist2 = run_ok(&data, &["mailbox", "list"]);
    assert_eq!(
        mlist2["mailboxes"].as_array().unwrap().len(),
        1,
        "failed add must not mutate the config"
    );
    // Editing/removing the (only, usable) mailbox is allowed.
    run_ok(&data, &["mailbox", "edit", &mailbox_id, "--interval", "3"]);

    // 3) A conversation file in the SPEC-003/005 markdown format is written
    //    into data/conversations/ (0700 dir, 0644 file). The real IMAP fetch
    //    (acceptance #3) needs a live mailbox, so we seed one through the
    //    public tracker API to prove the on-disk contract end to end.
    let (file_name, created) = mail_assistant_pro::backend::tracker::add_email_to_conversation(
        &data,
        &mail_assistant_pro::backend::tracker::FetchedEmail {
            from_name: "Alice".into(),
            from_addr: "alice@example.com".into(),
            to: vec![("Bob".into(), "bob@example.com".into())],
            cc: vec![],
            bcc: vec![],
            date: "2026-11-24T09:00:00Z".into(),
            subject: "Re: Q4 planning".into(),
            body: "Let's lock the Q4 roadmap by Friday.".into(),
        },
        &mailbox_id,
        "agent@gmail.com",
        &mail_assistant_pro::backend::summarize::heuristic_summarize,
        None,
    )
    .expect("add email to conversation");
    assert!(created);
    let conv_path = data.join("conversations").join(&file_name);
    assert!(conv_path.is_file());
    let content = std::fs::read_to_string(&conv_path).expect("read conversation");
    assert!(
        content.starts_with("# Q4 planning"),
        "summary heading: {content}"
    );
    assert!(
        content.contains("**Participants:**"),
        "participants block: {content}"
    );
    assert!(content.contains("## Email 1"), "email entry: {content}");

    // 4) conversations list / show work over the CLI.
    let list = run_ok(&data, &["conversations", "list"]);
    let convs = list["conversations"]
        .as_array()
        .expect("conversations array");
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0]["file"], file_name);
    assert_eq!(convs[0]["summary"], "Q4 planning");

    let shown = run_ok_text(&data, &["conversations", "show", &file_name]);
    assert!(
        shown.contains("# Q4 planning"),
        "show returns markdown: {shown}"
    );

    // 5) status is well-formed (daemon stopped; no fetch has run in this test).
    let status = run_ok(&data, &["status"]);
    assert_eq!(status["daemon"], "stopped");
    assert!(status.get("lastFetch").is_some());
    // SPEC-009 §9.5: per-mailbox status array (the second add attempt was
    // rejected, so only the original mailbox remains).
    let expected_mailboxes = 1;
    assert_eq!(
        status["mailboxes"].as_array().unwrap().len(),
        expected_mailboxes
    );
    assert_eq!(status["mailboxes"][0]["email"], "agent@gmail.com");

    // 6) On-disk file modes (SPEC-006 §6.2 / acceptance #6). No .auth or
    //    session files exist anymore (SPEC-001 §1.1).
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&data.join("config.json")), 0o600);
    assert!(!data.join(".auth").exists());
    assert!(!data.join("session").exists());
    assert_eq!(mode(&data.join("conversations")), 0o700);
    assert_eq!(mode(&conv_path), 0o600);

    // Cleanup.
    let _ = std::fs::remove_dir_all(&data);
}

/// SPEC-011 §11.3: `fetch-smart` on a fresh install (no config) is a graceful
/// empty success — exit 0, empty arrays, and no config file created.
#[test]
fn fetch_smart_fresh_install_is_empty_success() {
    let data = temp_data_dir("fetch-smart-fresh");
    assert!(!data.join("config.json").exists());

    let out = run(&data, &["fetch-smart"]);
    assert!(
        out.status.success(),
        "fetch-smart must exit 0 on a fresh install: stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let payload: serde_json::Value =
        serde_json::from_slice(std::str::from_utf8(&out.stdout).unwrap().trim().as_bytes())
            .expect("stdout is JSON");
    assert_eq!(payload["fetched"], 0);
    assert_eq!(payload["newConversations"], 0);
    assert_eq!(payload["errors"].as_array().unwrap().len(), 0);
    assert_eq!(payload["mailboxes"].as_array().unwrap().len(), 0);
    assert_eq!(payload["touchedConversations"].as_array().unwrap().len(), 0);

    // A smart fetch must never create or write the config (one-shot window).
    assert!(
        !data.join("config.json").exists(),
        "config must not be written"
    );

    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn config_set_reads_app_password_from_stdin_and_reports_structured_legacy_warning() {
    let data = temp_data_dir("stdin-secret");

    // Preferred stdin channel: no secret appears in argv and no deprecation
    // warning is emitted.
    let mut child = Command::new(bin())
        .env("MAIL_ASSISTANT_DATA", &data)
        .args([
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password-stdin",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn for stdin");
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(b"stdin-test-secret\n")
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait");
    assert!(
        out.status.success(),
        "stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.trim().is_empty(), "unexpected stderr: {stderr}");
    let cfg: serde_json::Value =
        serde_json::from_slice(std::str::from_utf8(&out.stdout).unwrap().trim().as_bytes())
            .expect("stdout JSON");
    assert_eq!(cfg["ok"], true);
    assert!(cfg.get("warning").is_none());

    let raw = std::fs::read_to_string(data.join("config.json")).unwrap();
    assert!(
        !raw.contains("stdin-test-secret"),
        "plaintext secret on disk"
    );

    // Legacy flag still works during the one-release window, but warns.
    let legacy = run(
        &data,
        &[
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password",
            "legacy-test-secret",
        ],
    );
    assert!(legacy.status.success());
    let stderr = String::from_utf8_lossy(&legacy.stderr);
    assert!(
        stderr.trim().is_empty(),
        "stderr must stay JSON-error-only: {stderr}"
    );
    let payload: serde_json::Value = serde_json::from_slice(
        std::str::from_utf8(&legacy.stdout)
            .unwrap()
            .trim()
            .as_bytes(),
    )
    .expect("stdout JSON");
    assert!(
        payload["warning"]
            .as_str()
            .unwrap()
            .contains("--app-password-stdin")
    );

    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn mailbox_add_reads_app_password_from_stdin() {
    let data = temp_data_dir("stdin-mailbox-add");
    let mut child = Command::new(bin())
        .env("MAIL_ASSISTANT_DATA", &data)
        .args([
            "mailbox",
            "add",
            "--email",
            "agent@gmail.com",
            "--app-password-stdin",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn mailbox add");
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(b"added-test-secret")
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait");
    assert!(
        out.status.success(),
        "stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.trim().is_empty(), "unexpected stderr: {stderr}");
    let payload: serde_json::Value =
        serde_json::from_slice(std::str::from_utf8(&out.stdout).unwrap().trim().as_bytes())
            .expect("stdout JSON");
    assert_eq!(payload["ok"], true);
    assert!(payload["warning"].is_null());

    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn mailbox_edit_reads_app_password_from_stdin() {
    let data = temp_data_dir("stdin-mailbox");
    run_ok(
        &data,
        &[
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password",
            "initial-test-secret",
        ],
    );
    let id = run_ok(&data, &["mailbox", "list"])["mailboxes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut child = Command::new(bin())
        .env("MAIL_ASSISTANT_DATA", &data)
        .args(["mailbox", "edit", &id, "--app-password-stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn mailbox edit");
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(b"edited-test-secret")
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait");
    assert!(
        out.status.success(),
        "stderr={:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.trim().is_empty(), "unexpected stderr: {stderr}");
    let payload: serde_json::Value =
        serde_json::from_slice(std::str::from_utf8(&out.stdout).unwrap().trim().as_bytes())
            .expect("stdout JSON");
    assert!(payload["warning"].is_null());

    let _ = std::fs::remove_dir_all(&data);
}

fn run_with_stdin(data_dir: &Path, args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(bin())
        .env("MAIL_ASSISTANT_DATA", data_dir)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn with stdin");
    {
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(stdin)
            .expect("write stdin");
    }
    child.wait_with_output().expect("wait with stdin")
}

fn stored_password(data_dir: &Path) -> String {
    let cfg = mail_assistant_pro::backend::config::load(data_dir).expect("config loads");
    cfg.first_mailbox()
        .expect("mailbox exists")
        .app_password
        .clone()
}

#[test]
fn stdin_takes_precedence_over_legacy_secret_flag() {
    let data = temp_data_dir("stdin-precedence");
    let first = run_with_stdin(
        &data,
        &[
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password-stdin",
        ],
        b"stdin-wins-secret\n",
    );
    assert!(first.status.success());

    let both = run_with_stdin(
        &data,
        &[
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password-stdin",
            "--app-password",
            "ignored-legacy-secret",
        ],
        b"preferred-stdin-secret\n",
    );
    assert!(both.status.success());
    let payload: serde_json::Value =
        serde_json::from_slice(std::str::from_utf8(&both.stdout).unwrap().trim().as_bytes())
            .expect("stdout JSON");
    assert!(
        payload["warning"]
            .as_str()
            .unwrap()
            .contains("--app-password-stdin")
    );
    assert_eq!(stored_password(&data), "preferred-stdin-secret");

    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn blank_stdin_preserves_existing_secret() {
    let data = temp_data_dir("stdin-preserve");
    let first = run_with_stdin(
        &data,
        &[
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password-stdin",
        ],
        b"preserve-secret\n",
    );
    assert!(first.status.success());

    let blank = run_with_stdin(
        &data,
        &[
            "config",
            "set",
            "--email",
            "agent@gmail.com",
            "--app-password-stdin",
        ],
        b"",
    );
    assert!(blank.status.success());
    assert_eq!(stored_password(&data), "preserve-secret");

    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn mailbox_add_and_edit_report_structured_legacy_warning() {
    let data = temp_data_dir("mailbox-legacy-warning");
    let add = run(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "agent@gmail.com",
            "--app-password",
            "add-legacy-secret",
        ],
    );
    assert!(add.status.success());
    let stderr = String::from_utf8_lossy(&add.stderr);
    assert!(
        stderr.trim().is_empty(),
        "stderr must stay JSON-only: {stderr}"
    );
    let payload: serde_json::Value =
        serde_json::from_slice(std::str::from_utf8(&add.stdout).unwrap().trim().as_bytes())
            .expect("stdout JSON");
    assert!(
        payload["warning"]
            .as_str()
            .unwrap()
            .contains("--app-password-stdin")
    );

    let id = run_ok(&data, &["mailbox", "list"])["mailboxes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let edit = run(
        &data,
        &[
            "mailbox",
            "edit",
            &id,
            "--app-password",
            "edit-legacy-secret",
        ],
    );
    assert!(edit.status.success());
    let stderr = String::from_utf8_lossy(&edit.stderr);
    assert!(
        stderr.trim().is_empty(),
        "stderr must stay JSON-only: {stderr}"
    );
    let payload: serde_json::Value =
        serde_json::from_slice(std::str::from_utf8(&edit.stdout).unwrap().trim().as_bytes())
            .expect("stdout JSON");
    assert!(
        payload["warning"]
            .as_str()
            .unwrap()
            .contains("--app-password-stdin")
    );

    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn cli_email_changes_preserve_mailbox_id() {
    let data = temp_data_dir("cli-id-stable");
    run_with_stdin(
        &data,
        &[
            "config",
            "set",
            "--email",
            "old@gmail.com",
            "--app-password-stdin",
        ],
        b"cli-id-test-secret\n",
    );
    let id = run_ok(&data, &["mailbox", "list"])["mailboxes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let index_path = data.join(format!("fetch-index-{id}.json"));
    let index = serde_json::json!({
        "seen_message_ids": ["cli-old-message"],
        "seen_uids": [11],
        "last_success_fetch": "2026-12-26T00:00:00Z",
        "conversation_of": {"cli-old-message": "old.md"},
    });
    std::fs::write(&index_path, serde_json::to_string(&index).unwrap()).unwrap();

    run_ok(&data, &["mailbox", "edit", &id, "--email", "new@gmail.com"]);
    let listed = run_ok(&data, &["mailbox", "list"]);
    assert_eq!(listed["mailboxes"][0]["id"], id);
    assert_eq!(listed["mailboxes"][0]["email"], "new@gmail.com");
    let after: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
    assert_eq!(after["seen_message_ids"].as_array().unwrap().len(), 0);
    assert_eq!(after["seen_uids"].as_array().unwrap().len(), 0);
    assert_eq!(after["conversation_of"].as_object().unwrap().len(), 0);
    assert!(after["last_success_fetch"].is_null());

    run_ok(&data, &["config", "set", "--email", "newer@gmail.com"]);
    let listed = run_ok(&data, &["mailbox", "list"]);
    assert_eq!(listed["mailboxes"][0]["id"], id);
    assert_eq!(listed["mailboxes"][0]["email"], "newer@gmail.com");

    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn config_get_surfaces_corrupt_config_quarantine() {
    let data = temp_data_dir("corrupt-config-cli");
    std::fs::write(data.join("config.json"), "{ not json").unwrap();

    let out = run(&data, &["config", "get"]);
    assert!(!out.status.success());
    let err: serde_json::Value = serde_json::from_slice(&out.stderr).expect("stderr is JSON");
    assert_eq!(err["error"], "backend_error");
    assert!(err["message"].as_str().unwrap().contains("quarantined"));
    assert!(!data.join("config.json").exists());
    let quarantines: Vec<_> = std::fs::read_dir(&data)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("config.corrupt-")
        })
        .collect();
    assert_eq!(quarantines.len(), 1);

    let _ = std::fs::remove_dir_all(&data);
}
