//! Headless fetch daemon lifecycle (SPEC-006 §6.4, SPEC-015): the
//! ownership lock, PID/identity validation, start/stop sequencing, the
//! fetch loop, and per-mailbox exponential backoff.
//!
//! Code-review follow-up (tech-debt T1): extracted verbatim from
//! `fetcher.rs` so the daemon concern is self-contained. `fetcher`
//! re-exports every public item, so existing `fetcher::*` call sites
//! (CLI, GUI, integration tests) keep working unchanged.

use super::config;
use super::fetcher::{
    MAX_CONCURRENT_MAILBOX_CYCLES, interval_duration, load_index, run_bounded_cycles,
    run_cycle_with,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Daemon lifecycle (SPEC-006 §6.4): headless background process, PID file.
// ---------------------------------------------------------------------------

pub fn daemon_pid_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("daemon.pid")
}

pub fn daemon_lock_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("daemon.lock")
}

pub fn daemon_json_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("daemon.json")
}

pub fn daemon_ready_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("daemon.ready")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DaemonIdentity {
    pid: u32,
    started_at: String,
    process_start: String,
    exe: String,
}

fn write_daemon_identity(data_dir: &Path, pid: u32, started_at: &str) -> std::io::Result<()> {
    use std::io::Write;

    let exe = std::env::current_exe()?.display().to_string();
    let process_start = process_start_token(pid).unwrap_or_default();
    let identity = DaemonIdentity {
        pid,
        started_at: started_at.to_owned(),
        process_start,
        exe,
    };
    let json = serde_json::to_string_pretty(&identity).map_err(std::io::Error::other)?;

    // The ownership lock is the authority. Record the owner PID in that same
    // inode (never replace it) before publishing the compatibility artifacts,
    // so a live lock remains recoverable even if `daemon.pid` is deleted.
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut lock_file = opts.open(daemon_lock_path(data_dir))?;
    lock_file.write_all(pid.to_string().as_bytes())?;
    lock_file.sync_all()?;
    drop(lock_file);

    super::write_atomic(&daemon_pid_path(data_dir), &pid.to_string(), 0o600)?;
    super::write_atomic(&daemon_json_path(data_dir), &json, 0o600)?;
    super::write_atomic(&daemon_ready_path(data_dir), &json, 0o600)
}

fn read_daemon_identity_from(path: &Path) -> Option<DaemonIdentity> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn read_daemon_identity(data_dir: &Path) -> Option<DaemonIdentity> {
    read_daemon_identity_from(&daemon_json_path(data_dir))
}

fn read_lock_pid(data_dir: &Path) -> Option<u32> {
    let raw = fs::read_to_string(daemon_lock_path(data_dir)).ok()?;
    let pid = raw.trim().parse::<u32>().ok()?;
    valid_target_pid(pid).then_some(pid)
}

fn is_lock_busy(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            err.raw_os_error(),
            Some(code) if code == libc::EAGAIN || code == libc::EACCES
        )
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
        err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = err;
        false
    }
}

fn valid_target_pid(pid: u32) -> bool {
    // libc::pid_t is signed on supported Unix targets. Reject 0 and values
    // that would wrap negative before any kill/proc_pidinfo/proc_path call:
    // those values can name a process group or an unintended process.
    pid > 0 && pid <= i32::MAX as u32
}

fn clear_daemon_lock_owner(data_dir: &Path) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(daemon_lock_path(data_dir))?;
    file.sync_all()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn process_exe_path(pid: u32) -> Option<std::path::PathBuf> {
    if !valid_target_pid(pid) {
        return None;
    }
    use std::os::unix::ffi::OsStrExt;

    let mut buffer = vec![0_i8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let ret = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buffer.as_mut_ptr().cast::<std::ffi::c_void>(),
            libc::PROC_PIDPATHINFO_MAXSIZE as u32,
        )
    };
    if ret <= 0 {
        return None;
    }
    let bytes: Vec<u8> = buffer.iter().map(|&b| b as u8).collect();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
        &bytes[..end],
    )))
}

#[cfg(target_os = "linux")]
fn process_exe_path(pid: u32) -> Option<std::path::PathBuf> {
    if !valid_target_pid(pid) {
        return None;
    }
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_exe_path(_pid: u32) -> Option<std::path::PathBuf> {
    None
}

fn executable_paths_equivalent(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    if let (Ok(l), Ok(r)) = (left.canonicalize(), right.canonicalize())
        && l == r
    {
        return true;
    }

    // A GUI launched through `run.command` may use the generated bundle copy
    // while the CLI uses the release-folder binary. They are the same logical
    // application only when both resolve to the same bundle's app folder.
    #[cfg(target_os = "macos")]
    {
        let left_folder = mac_app_bundle_folder(left);
        let right_folder = mac_app_bundle_folder(right);
        if let Some(folder) = left_folder.as_ref().or(right_folder.as_ref())
            && (left.parent() == Some(folder.as_path()) || right.parent() == Some(folder.as_path()))
        {
            return true;
        }
        if left_folder.is_some() && left_folder == right_folder {
            return true;
        }
    }
    false
}

fn process_exe_matches(pid: u32, expected: &Path) -> bool {
    process_exe_path(pid).is_some_and(|actual| executable_paths_equivalent(&actual, expected))
}

fn recover_lock_pid(data_dir: &Path) -> Option<u32> {
    // The exclusive ownership lock is authoritative. Recover only a process
    // that is still alive and not a zombie; the running daemon rewrites its
    // full metadata on the next loop iteration.
    let pid = read_lock_pid(data_dir)?;
    if is_process_alive(pid) && !is_zombie(pid) {
        Some(pid)
    } else {
        None
    }
}

fn cleanup_daemon_files(data_dir: &Path) {
    // The ownership lock is intentionally retained: it is released by the
    // kernel when the owning daemon exits, and removing its inode would allow
    // a concurrent starter to create a different lock file.
    let _ = fs::remove_file(daemon_pid_path(data_dir));
    let _ = fs::remove_file(daemon_json_path(data_dir));
    let _ = fs::remove_file(daemon_ready_path(data_dir));
}

fn quarantine_daemon_file(path: &std::path::Path, prefix: &str, ext: &str) {
    let _ = super::quarantine_file(path, prefix, ext, 5);
}

#[cfg(target_os = "macos")]
fn process_start_token(pid: u32) -> Option<String> {
    if !valid_target_pid(pid) {
        return None;
    }
    use std::mem::{MaybeUninit, size_of};

    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let ret = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<std::ffi::c_void>(),
            size_of::<libc::proc_bsdinfo>() as libc::c_int,
        )
    };
    if ret != size_of::<libc::proc_bsdinfo>() as libc::c_int {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some(format!(
        "{}.{:06}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(target_os = "linux")]
fn process_start_token(pid: u32) -> Option<String> {
    if !valid_target_pid(pid) {
        return None;
    }
    // `/proc/<pid>/stat` field 22 is the process start time in clock ticks
    // since boot. It is an opaque identity token here: the validator compares
    // it with the token recorded when this PID acquired the daemon lock.
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = raw.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    fields.get(19).map(|field| (*field).to_owned())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_start_token(_pid: u32) -> Option<String> {
    None
}

fn process_start_matches(pid: u32, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    process_start_token(pid).is_some_and(|actual| actual == expected)
}

fn mac_app_bundle_folder(path: &Path) -> Option<std::path::PathBuf> {
    let text = path.to_string_lossy();
    let marker = "/Mail Assistant Pro.app/Contents/MacOS/";
    let idx = text.rfind(marker)?;
    Some(std::path::PathBuf::from(&text[..idx]))
}

fn exe_identity_matches(expected: &str, current_override: Option<&Path>) -> bool {
    let current = match current_override {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe().map_err(|_| ()).unwrap_or_default(),
    };
    if current.as_os_str().is_empty() {
        return false;
    }
    executable_paths_equivalent(std::path::Path::new(expected), &current)
}

/// Live daemon PID, or None. A stale PID file is quarantined; a live PID is
/// accepted only when the daemon ownership lock is held and identity metadata
/// agrees (SPEC-015 §15.2).
#[cfg(unix)]
pub fn daemon_pid(data_dir: &Path) -> Option<u32> {
    let current = std::env::current_exe().ok()?;
    daemon_pid_with_exe(data_dir, &current)
}

/// Validate the daemon against an explicit executable. This is the test seam
/// for launching a separate integration-test binary; production callers use
/// [`daemon_pid`] and the current executable. Non-Unix platforms fail closed
/// because the full lifecycle is not implemented there (SPEC-015 §15.5).
pub fn daemon_pid_with_exe(data_dir: &Path, expected_exe: &Path) -> Option<u32> {
    if !daemon_supported() {
        return None;
    }
    let pid_path = daemon_pid_path(data_dir);
    let mut candidate = match fs::read_to_string(&pid_path) {
        Ok(raw) => match raw.trim().parse::<u32>() {
            Ok(pid) if valid_target_pid(pid) => Some(pid),
            Ok(_) | Err(_) => {
                quarantine_daemon_file(&pid_path, "daemon.pid.corrupt", "pid");
                None
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => None,
    };

    // The ownership lock is the authority. A free lock means no daemon can be
    // running, regardless of what any compatibility artifact claims.
    match super::lock::FileLock::try_acquire(&daemon_lock_path(data_dir)) {
        Ok(_free) => {
            if pid_path.exists() {
                quarantine_daemon_file(&pid_path, "daemon.pid.corrupt", "pid");
            }
            let _ = clear_daemon_lock_owner(data_dir);
            cleanup_daemon_files(data_dir);
            return None;
        }
        Err(err) if is_lock_busy(&err) => {}
        // A transient lock-probe error is not proof that a daemon owns the
        // lock. Fail closed for signaling instead of reporting it as running.
        Err(_) => return None,
    }

    if candidate.is_none() {
        candidate = recover_lock_pid(data_dir);
    }
    let pid = candidate?;
    if !is_process_alive(pid) || is_zombie(pid) {
        cleanup_daemon_files(data_dir);
        return None;
    }

    let json_path = daemon_json_path(data_dir);
    let ready_path = daemon_ready_path(data_dir);
    let json_missing = !json_path.exists();
    let ready_missing = !ready_path.exists();
    let identity = read_daemon_identity(data_dir);
    let ready = read_daemon_identity_from(&ready_path);

    // A completely absent metadata pair is recoverable from the live lock.
    // A partially present or malformed pair is not: reject it rather than
    // signaling a process whose executable identity cannot be established.
    if identity.is_none() || ready.is_none() {
        if json_missing && ready_missing {
            if read_lock_pid(data_dir) == Some(pid) && process_exe_matches(pid, expected_exe) {
                return Some(pid);
            }
            return None;
        }
        if !json_missing && identity.is_none() {
            quarantine_daemon_file(&json_path, "daemon.json.corrupt", "json");
        }
        if !ready_missing && ready.is_none() {
            quarantine_daemon_file(&ready_path, "daemon.ready.corrupt", "ready");
        }
        return None;
    }

    let identity = identity.unwrap();
    let ready = ready.unwrap();
    if read_lock_pid(data_dir) != Some(pid)
        || identity.pid != pid
        || ready.pid != pid
        || identity.started_at != ready.started_at
        || identity.process_start != ready.process_start
        || identity.exe != ready.exe
        || !process_start_matches(pid, &identity.process_start)
        || !process_exe_path(pid)
            .is_some_and(|live| exe_identity_matches(&identity.exe, Some(live.as_path())))
        || !exe_identity_matches(&identity.exe, Some(expected_exe))
    {
        quarantine_daemon_file(&json_path, "daemon.json.corrupt", "json");
        quarantine_daemon_file(&ready_path, "daemon.ready.corrupt", "ready");
        let _ = fs::remove_file(&pid_path);
        return None;
    }
    Some(pid)
}

#[cfg(not(unix))]
pub fn daemon_pid(_data_dir: &Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn is_process_alive(pid: u32) -> bool {
    if !valid_target_pid(pid) {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    // EPERM means the process exists but is owned by another user; it is still
    // not a daemon we may signal, but liveness checks should not report ESRCH.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_process_alive(_pid: u32) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn is_zombie(pid: u32) -> bool {
    if !valid_target_pid(pid) {
        return false;
    }
    let Ok(raw) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((_, rest)) = raw.rsplit_once(')') else {
        return false;
    };
    rest.split_whitespace()
        .next()
        .is_some_and(|state| state == "Z")
}

#[cfg(target_os = "macos")]
fn is_zombie(pid: u32) -> bool {
    if !valid_target_pid(pid) {
        return false;
    }
    // A direct child zombie is reaped here; this preserves the existing test
    // and caller cleanup behavior.
    let mut status = 0;
    let reaped = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
    if reaped == pid as libc::pid_t {
        return true;
    }
    // For processes this process did not spawn, inspect the native BSD state.
    use std::mem::{MaybeUninit, size_of};
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let ret = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<std::ffi::c_void>(),
            size_of::<libc::proc_bsdinfo>() as libc::c_int,
        )
    };
    if ret != size_of::<libc::proc_bsdinfo>() as libc::c_int {
        return false;
    }
    unsafe { info.assume_init() }.pbi_status == libc::SZOMB
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn is_zombie(_pid: u32) -> bool {
    false
}

fn daemon_start_lock_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("daemon.start.lock")
}

#[cfg(all(test, target_os = "macos"))]
mod executable_identity_tests {
    use super::executable_paths_equivalent;
    use std::path::Path;

    #[test]
    fn generated_bundle_and_release_binary_share_app_folder() {
        let app = Path::new("/tmp/mail-assistant-pro app");
        let cli = app.join("mail-assistant-pro");
        let bundled = app.join("Mail Assistant Pro.app/Contents/MacOS/mail-assistant-pro");
        assert!(executable_paths_equivalent(&cli, &bundled));
        assert!(executable_paths_equivalent(&bundled, &cli));
    }

    #[test]
    fn unrelated_bundle_folder_is_not_equivalent() {
        let first =
            Path::new("/tmp/app-one/Mail Assistant Pro.app/Contents/MacOS/mail-assistant-pro");
        let second = Path::new("/tmp/app-two/mail-assistant-pro");
        assert!(!executable_paths_equivalent(first, second));
    }
}

/// Whether this platform implements daemon lifecycle management
/// (SPEC-015 §15.5). Non-Unix builds fail closed.
pub fn daemon_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "linux"))
}

/// Spawn the headless daemon (`mail-assistant-pro --daemon`, no shell).
/// The starter serializes competing starts, probes the ownership lock,
/// releases it, spawns the detached child, and waits for the child to
/// reacquire the lock and write readiness metadata (SPEC-015 §15.3).
pub fn start_daemon(data_dir: &Path) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    start_daemon_with_exe(data_dir, &exe)
}

/// Spawn a specific executable as the daemon. The public `start_daemon` uses
/// the current executable; tests use the integration-test binary target.
pub fn start_daemon_with_exe(data_dir: &Path, exe: &std::path::Path) -> Result<u32, String> {
    if !daemon_supported() {
        return Err("daemon_not_supported".to_owned());
    }

    // Serialize start attempts so two concurrent callers cannot both observe a
    // free ownership lock and spawn separate daemons. This lock is transient;
    // the daemon itself never acquires it.
    let _start_guard = super::lock::FileLock::acquire(&daemon_start_lock_path(data_dir))
        .map_err(|e| format!("daemon_start_lock_failed: {e}"))?;

    if let Some(pid) = daemon_pid_with_exe(data_dir, exe) {
        return Err(format!("daemon_already_running: {pid}"));
    }
    let probe = match super::lock::FileLock::try_acquire(&daemon_lock_path(data_dir)) {
        Ok(probe) => probe,
        Err(err) if is_lock_busy(&err) => return Err("daemon_already_running".to_owned()),
        Err(err) => return Err(format!("daemon_lock_probe_failed: {err}")),
    };
    // Clear any previous owner PID while we hold the lock. A crash before the
    // child publishes metadata must not leave a stale PID for recovery.
    if let Err(e) = clear_daemon_lock_owner(data_dir) {
        return Err(format!("daemon_lock_owner_clear_failed: {e}"));
    }
    drop(probe);

    // The ownership lock is free, so any lifecycle artifacts are stale.
    // Remove them before spawning so a reused PID cannot satisfy the
    // readiness wait with a previous generation's metadata.
    cleanup_daemon_files(data_dir);

    let mut cmd = process::Command::new(exe);
    cmd.arg("--daemon")
        .env("MAIL_ASSISTANT_DATA", data_dir.display().to_string())
        .stdout(process::Stdio::null())
        .stderr(process::Stdio::null());
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("daemon_spawn_failed: {e}"))?;
    let pid = child.id();

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if daemon_json_path(data_dir).exists()
            && daemon_ready_path(data_dir).exists()
            && daemon_pid_with_exe(data_dir, exe) == Some(pid)
        {
            return Ok(pid);
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Readiness failed: never leave an untracked daemon behind. The child is
    // still our direct child here; if it has been reaped, its PID may be reused
    // and must not be signaled. A wait error is not treated as proof that the
    // child is still ours, so the process-start token must still match.
    let child_start = process_start_token(pid);
    let child_signable = |child: &mut process::Child| match child.try_wait() {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(_) => {
            child_start.is_some()
                && process_start_token(pid)
                    .is_some_and(|token| Some(&token) == child_start.as_ref())
        }
    };
    if child_signable(&mut child) {
        let _ = signal_pid(pid, libc::SIGTERM);
        wait_gone(pid, Duration::from_secs(1));
        if is_process_alive(pid) && !is_zombie(pid) && child_signable(&mut child) {
            let _ = signal_pid(pid, libc::SIGKILL);
            wait_gone(pid, Duration::from_secs(1));
        }
    }
    cleanup_daemon_files(data_dir);
    Err("daemon_start_failed".to_owned())
}

/// Stop the daemon and wait for it to exit (SPEC-010 §10.7, SPEC-015 §15.4).
pub fn stop_daemon_wait(data_dir: &Path, grace: Duration) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("daemon_stop_failed: {e}"))?;
    stop_daemon_wait_with_exe(data_dir, grace, &current)
}

/// Bounded stop sequence for an explicitly supplied executable (test seam).
#[cfg(unix)]
pub fn stop_daemon_wait_with_exe(
    data_dir: &Path,
    grace: Duration,
    expected_exe: &Path,
) -> Result<(), String> {
    let Some(pid) = daemon_pid_with_exe(data_dir, expected_exe) else {
        return Ok(());
    };
    let _ = signal_pid(pid, libc::SIGTERM);
    wait_gone(pid, grace);
    if is_process_alive(pid) && !is_zombie(pid) {
        // The original process may have exited and its PID reused while we
        // waited. Re-run the full identity check before escalating to SIGKILL.
        if daemon_pid_with_exe(data_dir, expected_exe) == Some(pid) {
            let _ = signal_pid(pid, libc::SIGKILL);
            wait_gone(pid, Duration::from_secs(1));
        }
    }
    if is_process_alive(pid) && !is_zombie(pid) {
        return Err("daemon_stop_failed".to_owned());
    }
    // A replacement daemon may already own the lock. Only clean lifecycle
    // artifacts while the ownership lock is still unowned.
    if let Ok(_free) = super::lock::FileLock::try_acquire(&daemon_lock_path(data_dir)) {
        let _ = clear_daemon_lock_owner(data_dir);
        cleanup_daemon_files(data_dir);
    }
    Ok(())
}

fn wait_gone(pid: u32, grace: Duration) {
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if !is_process_alive(pid) || is_zombie(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
fn signal_pid(pid: u32, sig: libc::c_int) -> Result<(), String> {
    if !valid_target_pid(pid) {
        return Err("daemon_stop_failed".to_owned());
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err("daemon_stop_failed".to_owned())
    }
}

#[cfg(not(unix))]
fn signal_pid(_pid: u32, _sig: i32) -> Result<(), String> {
    Err("daemon_not_supported".to_owned())
}

/// Stop the daemon (SIGTERM). CLI `daemon stop` contract (SPEC-006 §6.3):
/// returns without waiting for termination. Lifecycle metadata is cleaned by
/// the next validated status/start or by `stop_daemon_wait`.
pub fn stop_daemon(data_dir: &Path) -> Result<(), String> {
    if !daemon_supported() {
        return Err("daemon_not_supported".to_owned());
    }
    let Some(pid) = daemon_pid(data_dir) else {
        return Err("daemon_not_running".to_owned());
    };
    signal_pid(pid, libc::SIGTERM)?;
    Ok(())
}

/// The headless daemon loop (run by `--daemon`): per-mailbox schedule
/// (SPEC-002 §2.2) — each usable, enabled mailbox with complete credentials
/// is fetched when `last_fetch + fetchIntervalHours` has elapsed. The loop
/// wakes at most every 60 s, reloads config in place each wake, and runs a
/// cycle when any mailbox is due (or immediately on first sight).
pub async fn run_daemon(data_dir: &Path) -> ! {
    if !daemon_supported() {
        eprintln!("daemon_not_supported");
        std::process::exit(1);
    }
    // The daemon holds the exclusive ownership lock for its lifetime
    // (SPEC-015 §15.1). The starter releases its probe lock before spawning.
    let _ownership = match super::lock::FileLock::acquire(&daemon_lock_path(data_dir)) {
        Ok(lock) => lock,
        Err(e) => {
            eprintln!("daemon lock failed: {e}");
            std::process::exit(1);
        }
    };
    let pid = std::process::id();
    let started_at = chrono::Utc::now().to_rfc3339();
    if let Err(e) = clear_daemon_lock_owner(data_dir) {
        eprintln!("daemon lock owner clear failed: {e}");
        std::process::exit(1);
    }
    if let Err(e) = write_daemon_identity(data_dir, pid, &started_at) {
        eprintln!("daemon identity write failed: {e}");
        std::process::exit(1);
    }
    // Detach from any terminal; keep running. Backoff state is intentionally
    // in memory only (SPEC-014 §14.3): a daemon restart resets to baseline.
    let mut backoff = DaemonBackoff::default();
    loop {
        // SPEC-017 §17.3: recovery-aware loader — a corrupt config is
        // quarantined and surfaced, never silently skipped wake after wake
        // (the read-only peek `config::load` masked it forever). Quarantine
        // moves the file aside, so later wakes see the fresh-install state.
        // No config lock is taken here: `load_status` only renames the file
        // when it is unreadable/unparseable, and `write_atomic` never exposes
        // a partial file to a concurrent reader.
        let config = match config::load_status(data_dir) {
            config::LoadStatus::Loaded(c) => Some(c),
            config::LoadStatus::Missing => None,
            config::LoadStatus::Quarantined(path) => {
                eprintln!("config was corrupt and quarantined at {}", path.display());
                None
            }
            config::LoadStatus::Error(e) => {
                eprintln!("config read failed: {e}");
                None
            }
        };
        if let Some(config) = config {
            let due = backoff.due_indices_from(&config, data_dir);
            let mut cycles = Vec::new();
            for idx in due {
                let Some(mb) = config.mailboxes.get(idx) else {
                    continue;
                };
                let mb = mb.clone();
                let data_dir = data_dir.to_path_buf();
                cycles.push((
                    idx,
                    Box::pin(async move { run_cycle_with(&data_dir, &mb).await }),
                ));
            }
            for (idx, outcome) in run_bounded_cycles(cycles, MAX_CONCURRENT_MAILBOX_CYCLES).await {
                let Some(mb) = config.mailboxes.get(idx) else {
                    continue;
                };
                if outcome.mailbox_succeeded {
                    backoff.record_success(&mb.id);
                } else {
                    backoff.record_failure(&mb.id);
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
        // Refresh identity metadata after the first cycle so a running daemon
        // can recover deleted or malformed artifacts without racing the
        // starter's readiness observation (SPEC-015 §15.6).
        let _ = write_daemon_identity(data_dir, std::process::id(), &started_at);
    }
}

/// In-memory per-mailbox exponential backoff for the daemon
/// (SPEC-014 §14.3). It is never persisted and resets on daemon restart.
#[derive(Debug, Default)]
pub struct DaemonBackoff {
    failures: HashMap<String, u32>,
    next_attempt: HashMap<String, std::time::Instant>,
}

pub const BACKOFF_BASE: Duration = Duration::from_secs(5 * 60);
pub const BACKOFF_CAP: Duration = Duration::from_secs(24 * 60 * 60);

impl DaemonBackoff {
    pub fn failures(&self, mailbox_id: &str) -> u32 {
        self.failures.get(mailbox_id).copied().unwrap_or(0)
    }

    pub fn record_success(&mut self, mailbox_id: &str) {
        self.failures.remove(mailbox_id);
        self.next_attempt.remove(mailbox_id);
    }

    pub fn record_failure(&mut self, mailbox_id: &str) {
        let entry = self.failures.entry(mailbox_id.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
        self.next_attempt.insert(
            mailbox_id.to_owned(),
            std::time::Instant::now() + backoff_delay(*entry),
        );
    }

    /// Indices due under both their configured interval and current backoff.
    pub fn due_indices(&self, data_dir: &Path) -> Vec<usize> {
        let Some(config) = config::load(data_dir) else {
            return Vec::new();
        };
        self.due_indices_from(&config, data_dir)
    }

    /// Due indices from one config snapshot, avoiding a daemon TOCTOU when
    /// CLI/GUI mutations reorder or shorten the mailbox array.
    pub fn due_indices_from(&self, config: &config::AppConfig, data_dir: &Path) -> Vec<usize> {
        let now = chrono::Utc::now();
        let instant_now = std::time::Instant::now();
        let mut due = Vec::new();
        for idx in config.usable_indices() {
            let mb = &config.mailboxes[idx];
            if !mb.enabled
                || mb.email.is_empty()
                || mb.provider.is_empty()
                || mb.app_password.is_empty()
            {
                continue;
            }
            let index = load_index(data_dir, &mb.id);
            let interval = interval_duration(mb.fetch_interval_hours)
                .to_std()
                .unwrap_or_default();
            let delay = interval.max(backoff_delay(self.failures(&mb.id)));
            let interval_due = match index.last_fetch.as_deref() {
                Some(last) => match chrono::DateTime::parse_from_rfc3339(last) {
                    Ok(t) => match chrono::Duration::from_std(delay) {
                        Ok(delta) => now >= t + delta,
                        Err(_) => true,
                    },
                    Err(_) => true,
                },
                None => true,
            };
            // A persisted last-fetch timestamp can lag an in-memory failure
            // record by a few milliseconds. Require both the interval and the
            // explicit backoff deadline so a recorded retry is never advanced.
            let backoff_due = self
                .next_attempt
                .get(&mb.id)
                .map(|next| instant_now >= *next)
                .unwrap_or(true);
            if interval_due && backoff_due {
                due.push(idx);
            }
        }
        due
    }
}

/// Exponential backoff delay: 5m, 10m, 20m, ... capped at 24h.
pub fn backoff_delay(consecutive_failures: u32) -> Duration {
    if consecutive_failures == 0 {
        return Duration::ZERO;
    }
    let exponent = consecutive_failures.saturating_sub(1).min(30);
    let mut delay = BACKOFF_BASE;
    for _ in 0..exponent {
        delay = delay.saturating_mul(2);
        if delay >= BACKOFF_CAP {
            break;
        }
    }
    delay.min(BACKOFF_CAP).max(BACKOFF_BASE)
}
