//! CLI provider-resolution lifecycle (SPEC-012 §12.5, AC #6–#7).

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> PathBuf {
    std::env::var("CARGO_BIN_EXE_mail-assistant-pro")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let mut p = std::env::current_exe().unwrap();
            p.pop();
            p.pop();
            p.push("mail-assistant-pro");
            p
        })
}

fn temp_data_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "map-spec012-cli-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(data_dir: &Path, args: &[&str]) -> std::process::Output {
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
    serde_json::from_slice(std::str::from_utf8(&out.stdout).unwrap().trim().as_bytes()).unwrap()
}

fn run_err(data_dir: &Path, args: &[&str], expected: &str) -> serde_json::Value {
    let out = run(data_dir, args);
    assert!(!out.status.success(), "expected failure for {:?}", args);
    let payload: serde_json::Value = serde_json::from_slice(&out.stderr).expect("stderr is JSON");
    assert_eq!(payload["error"], expected);
    payload
}

fn provider(json: &serde_json::Value) -> &serde_json::Value {
    &json["mailboxes"][0]["provider"]
}

#[test]
fn provider_resolution_rules_on_mutating_cli_commands() {
    let add = [
        "mailbox",
        "add",
        "--email",
        "u@icloud.com",
        "--app-password",
        "pw",
    ];
    let data = temp_data_dir("icloud-add");
    run_ok(&data, &add);
    assert_eq!(provider(&run_ok(&data, &["mailbox", "list"])), "icloud");

    let data = temp_data_dir("outlook-add");
    run_err(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "u@outlook.com",
            "--app-password",
            "pw",
        ],
        "unsupported_provider",
    );
    assert!(!data.join("config.json").exists());

    let data = temp_data_dir("custom-add");
    run_ok(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "u@mycompany.com",
            "--app-password",
            "pw",
            "--provider",
            "fastmail",
        ],
    );
    assert_eq!(provider(&run_ok(&data, &["mailbox", "list"])), "fastmail");

    let data = temp_data_dir("domain-mismatch");
    let err = run_err(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "u@gmail.com",
            "--app-password",
            "pw",
            "--provider",
            "yahoo",
        ],
        "provider_mismatch",
    );
    assert_eq!(
        err["hint"],
        "use the provider that matches the email domain"
    );

    let data = temp_data_dir("unknown-id");
    let err = run_err(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "u@mycompany.com",
            "--app-password",
            "pw",
            "--provider",
            "banana",
        ],
        "unsupported_provider",
    );
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("unsupported provider 'banana'")
    );

    let data = temp_data_dir("invalid-email");
    let err = run_err(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "not-an-email",
            "--app-password",
            "pw",
        ],
        "backend_error",
    );
    assert_eq!(
        err["message"].as_str().unwrap(),
        "not a valid email address: not-an-email"
    );

    let data = temp_data_dir("zoho-set");
    run_ok(
        &data,
        &[
            "config",
            "set",
            "--email",
            "u@zoho.com",
            "--app-password",
            "pw",
        ],
    );
    assert_eq!(provider(&run_ok(&data, &["config", "get"])), "zoho");

    let data = temp_data_dir("custom-set-fresh");
    run_err(
        &data,
        &[
            "config",
            "set",
            "--email",
            "u@mycompany.com",
            "--app-password",
            "pw",
        ],
        "unsupported_provider",
    );
    assert!(!data.join("config.json").exists());

    let data = temp_data_dir("email-edit");
    run_ok(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "u@yahoo.com",
            "--app-password",
            "pw",
        ],
    );
    let id = run_ok(&data, &["mailbox", "list"])["mailboxes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run_ok(&data, &["mailbox", "edit", &id, "--email", "u@gmail.com"]);
    assert_eq!(provider(&run_ok(&data, &["mailbox", "list"])), "gmail");

    let data = temp_data_dir("provider-only-edit");
    run_ok(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "u@mycompany.com",
            "--app-password",
            "pw",
            "--provider",
            "fastmail",
        ],
    );
    let id = run_ok(&data, &["mailbox", "list"])["mailboxes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run_ok(&data, &["mailbox", "edit", &id, "--provider", "zoho"]);
    assert_eq!(provider(&run_ok(&data, &["mailbox", "list"])), "zoho");

    let data = temp_data_dir("provider-edit-mismatch");
    run_ok(
        &data,
        &[
            "mailbox",
            "add",
            "--email",
            "u@gmail.com",
            "--app-password",
            "pw",
        ],
    );
    let id = run_ok(&data, &["mailbox", "list"])["mailboxes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    run_err(
        &data,
        &["mailbox", "edit", &id, "--provider", "yahoo"],
        "provider_mismatch",
    );
    assert_eq!(provider(&run_ok(&data, &["mailbox", "list"])), "gmail");
}

#[test]
fn gated_mailbox_edit_is_quota_gate_before_redetection() {
    let data = temp_data_dir("gated-redetection");
    std::fs::create_dir_all(&data).unwrap();
    let config = r#"{
  "mailboxes": [
    {"id":"agent","provider":"gmail","email":"agent@gmail.com","appPassword":"","fetchIntervalHours":1,"fetchRetroHours":24},
    {"id":"gated","provider":"gmail","email":"gated@example.com","appPassword":"","fetchIntervalHours":1,"fetchRetroHours":24}
  ]
}"#;
    let path = data.join("config.json");
    std::fs::write(&path, config).unwrap();
    let before = std::fs::read(&path).unwrap();

    let err = run_err(
        &data,
        &["mailbox", "edit", "gated", "--email", "u@gmail.com"],
        "paid_plan_required",
    );
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("This mailbox is gated")
    );
    let after = std::fs::read(&path).unwrap();
    assert_eq!(before, after);
    let _ = std::fs::remove_dir_all(&data);
}
