//! Backend modules: data locations, config I/O, IMAP, fetcher,
//! classification, MIME, conversation tracker, summarization, LLM client.

pub mod classify;
pub mod config;
pub mod crypto;
pub mod daemon;
pub mod fetcher;
pub mod imap;
pub mod llm;
pub mod lock;
pub mod mime;
pub mod provider;
pub mod summarize;
pub mod tracker;

use std::fs;
use std::path::{Path, PathBuf};

/// The "app folder": the directory containing the running binary.
///
/// SPEC-006 §6.2 — resolved from the executable location, never from the
/// process cwd or the home directory.
pub fn app_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe
        .parent()
        .ok_or_else(|| "cannot resolve app directory from executable path".to_owned())?;
    dir.canonicalize()
        .map_err(|e| format!("cannot resolve app directory: {e}"))
}

/// `data/` inside the app folder (SPEC-006 §6.2).
pub fn data_dir() -> Result<PathBuf, String> {
    Ok(app_dir()?.join("data"))
}

/// Create `data/` if missing; unix mode 0700 (it holds credentials).
pub fn ensure_data_dir() -> Result<PathBuf, String> {
    let dir = data_dir()?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(dir)
}

/// Atomic file write (temp file + rename) with an explicit unix mode.
///
/// SPEC-006 §6.8 — no partial reads, secrets written 0600.
/// SPEC-017 §17.2 — unique exclusive temporary files, cleanup on failure,
/// and best-effort parent-directory sync after rename.
pub fn write_atomic(path: &Path, bytes: &str, mode: u32) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp = parent.join(format!(
        ".{file_name}.tmp-{}-{nanos}-{seq}",
        std::process::id()
    ));

    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    // A collision means another writer owns that path; never delete it.
    // Retry with a fresh unique name a bounded number of times.
    let mut f = {
        let mut last_err = None;
        let mut opened = None;
        for _ in 0..3 {
            match opts.open(&tmp) {
                Ok(file) => {
                    opened = Some(file);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let nanos = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or_default();
                    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
                    tmp = parent.join(format!(
                        ".{file_name}.tmp-{}-{nanos}-{seq}",
                        std::process::id()
                    ));
                    last_err = Some(e);
                }
                Err(e) => {
                    last_err = Some(e);
                    break;
                }
            }
        }
        match opened {
            Some(file) => file,
            None => {
                return Err(last_err
                    .unwrap_or_else(|| std::io::Error::other("temporary file creation failed")));
            }
        }
    };
    use std::io::Write;
    if let Err(e) = f.write_all(bytes.as_bytes()).and_then(|_| f.sync_all()) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    // Best-effort durability: a directory-sync failure after a successful
    // rename must not turn an atomic write into a reported error.
    #[cfg(unix)]
    {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// Quarantine a corrupt file under the same parent directory.
///
/// The target is exclusively reserved with mode 0600 before the source is
/// renamed over it. This prevents same-second collisions from overwriting an
/// earlier quarantine and enforces the restrictive mode even when the source
/// was externally edited to a broader mode. Older quarantines with the same
/// prefix are pruned best-effort after the newest is safely written.
pub fn quarantine_file(
    path: &Path,
    prefix: &str,
    extension: &str,
    keep: usize,
) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static QUARANTINE_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let seq = QUARANTINE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let target = parent.join(format!("{prefix}-{stamp}-{nanos}-{seq}.{extension}"));

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let reserved = opts
        .open(&target)
        .map_err(|e| std::io::Error::other(format!("failed to reserve quarantine target: {e}")))?;
    drop(reserved);
    if let Err(e) = std::fs::rename(path, &target) {
        let _ = std::fs::remove_file(&target);
        return Err(e);
    }
    // Rename replaces the reserved inode with the source inode, so re-apply
    // the restrictive mode after the move.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
            std::io::Error::other(format!(
                "quarantine target {} kept a broader mode: {e}",
                target.display()
            ))
        })?;
    }
    prune_quarantines_best_effort(parent, prefix, keep);
    Ok(target)
}

fn prune_quarantines_best_effort(parent: &Path, prefix: &str, keep: usize) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let mut quarantines: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
        .collect();
    if quarantines.len() <= keep {
        return;
    }
    quarantines.sort();
    for path in quarantines.iter().take(quarantines.len() - keep) {
        let _ = std::fs::remove_file(path);
    }
}

/// Current UTC time, seconds since epoch.
pub fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}
