//! Regression guard for the macOS GUI launcher data path (SPEC-008 §8.6.2):
//! the bundle shim must receive the app data directory rather than infer a
//! nested `data/` directory from the bundle.

#[cfg(target_os = "macos")]
#[test]
fn gui_launcher_uses_explicit_data_dir() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    let template = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../run.command.tmpl"))
        .expect("run.command template readable");

    // Verify every GUI hand-off passes the data path through LaunchServices.
    // Two call sites cover the initial `open` and its one LaunchServices retry.
    assert_eq!(
        template
            .matches("open -n \"$bundle\" --env \"MAIL_ASSISTANT_DATA=$data_dir\"")
            .count(),
        2
    );

    let marker = "<<'LAUNCH'\n";
    let marker_pos = template.find(marker).expect("LAUNCH heredoc start");
    let launcher_start = marker_pos + marker.len();
    let launcher_end_rel = template[launcher_start..]
        .find("\nLAUNCH\n")
        .expect("LAUNCH heredoc end");
    let launcher_source = &template[launcher_start..launcher_start + launcher_end_rel];
    assert!(launcher_source.contains("MAIL_ASSISTANT_DATA"));
    assert!(
        !launcher_source.contains("data_dir=\"${here:h:h:h}/data\""),
        "launcher must not re-introduce nested-path data inference"
    );

    assert!(template.contains("<key>CFBundleName</key><string>Mail Assistant Pro</string>"));
    assert!(template.contains("<key>CFBundleDisplayName</key><string>Mail Assistant Pro</string>"));
    let root = std::env::temp_dir().join(format!(
        "map-launcher-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let app_dir = root.join("app");
    let data_dir = app_dir.join("data");
    let macos_dir = app_dir
        .join("Mail Assistant Pro.app")
        .join("Contents/MacOS");
    fs::create_dir_all(&macos_dir).expect("bundle directory created");

    let binary = macos_dir.join("test-mail-assistant-pro");
    fs::write(
        &binary,
        "#!/bin/sh\nprintf '%s\\n' \"$MAIL_ASSISTANT_DATA\"\n",
    )
    .expect("stub app written");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("stub mode set");

    let launcher = macos_dir.join("launch");
    fs::write(
        &launcher,
        launcher_source.replace("{{binary}}", "test-mail-assistant-pro"),
    )
    .expect("launcher script written");
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).expect("launcher mode set");

    // Simulate the outer wrapper's explicit LaunchServices environment pass.
    let launched = std::process::Command::new("zsh")
        .arg(&launcher)
        .arg("--help")
        .env("MAIL_ASSISTANT_DATA", &data_dir)
        .output()
        .expect("launcher executed");
    assert!(launched.status.success(), "launcher exited: {launched:?}");
    let log =
        fs::read_to_string(data_dir.join("gui-launch.log")).expect("GUI launcher log created");
    assert!(log.contains(data_dir.to_str().expect("utf-8 path")));

    // The launcher must fail closed instead of creating a guessed data path.
    let missing_env_data = PathBuf::from("/private/tmp/mail-assistant-launcher-must-not-create");
    let _ = fs::remove_dir_all(&missing_env_data);
    let refused = std::process::Command::new("zsh")
        .arg(&launcher)
        .arg("--help")
        .env_remove("MAIL_ASSISTANT_DATA")
        .output()
        .expect("launcher failure executed");
    assert_eq!(refused.status.code(), Some(2));
    assert!(!missing_env_data.exists());

    let _ = fs::remove_dir_all(&root);
}
