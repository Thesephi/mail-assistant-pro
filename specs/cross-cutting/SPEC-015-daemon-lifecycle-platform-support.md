# SPEC-015: Daemon Lifecycle & Platform Support

**Status:** `[WIP]` · v0.6 · 2026-12-26
**Module:** `rust-app/` (daemon lifecycle, PID handling, platform adapters)
**Dependencies:** SPEC-004 (Security), SPEC-006 (Native Rust App), SPEC-010 (Tray Integration)

## Intent

Make background-fetch lifecycle decisions explicit, prevent a stale or reused PID from affecting an unrelated process, and define supported behavior on every shipped platform. This spec supersedes the daemon portions of SPEC-006 §6.3 and SPEC-010 §10.7 where they conflict.

## Requirements

### 15.1 Single-Instance Ownership

- The daemon must hold an exclusive OS-level lock for its data directory for the lifetime of the process.
- `data/daemon.pid` remains a human-readable compatibility artifact, but it is not by itself proof of ownership.
- `data/daemon.lock` is the exclusive ownership lock. On Unix it is held as an advisory `flock`-style lock; on Windows it is held as an exclusive file lock. The lock file is mode 0600 on Unix and contains the owner PID in its existing inode; the PID is written without replacing the lock file.
- `data/daemon.json` records lifecycle metadata needed for identity validation: PID, lifecycle `started_at` timestamp, an OS process-start identity token, and executable path. It is mode 0600 on Unix. `data/daemon.ready` contains the same metadata and is the readiness marker.
- The process-start token is platform-specific and opaque to JSON consumers: macOS uses the BSD process start timestamp; Linux uses the `/proc/<pid>/stat` start-time field. It detects PID reuse behind an otherwise plausible lock.
- Parsed PID values must be in the positive signed `pid_t` range before any liveness, executable-path, process-start, or signal call. Zero and oversized values are malformed and are never passed to OS process APIs.
- A second daemon cannot start while the lock is held, even if `daemon.pid` or `daemon.json` is missing, malformed, or stale.
- Start attempts are serialized by a transient `data/daemon.start.lock`. This lock is held only across the probe, spawn, and readiness wait; the daemon itself never acquires it.
- After acquiring `daemon.lock`, the owner clears any previous PID text from the same inode before publishing metadata. This prevents a crash between lock acquisition and metadata publication from leaving a reusable owner PID.

### 15.2 Process Identity

Before treating a PID as the app daemon, the implementation must verify all available identity signals:

- the process exists;
- the process is not a zombie;
- the executable path in `daemon.json` and `daemon.ready` matches the app executable used for the lifecycle operation when the platform exposes it, and the live PID’s OS-reported executable path matches the recorded executable when that OS interface is available;
- the OS process-start token recorded for the PID still matches the live process, rejecting PID reuse;
- `daemon.pid` contains only the PID and must match the owner PID recorded in `daemon.lock` and the metadata PID; `started_at` consistency applies to `daemon.json` and `daemon.ready`;
- a completely missing metadata pair while the lock is held is recoverable from the lock-file PID only when that PID is alive, non-zombie, and its live OS executable path matches the expected application executable under the same canonical/bundle equivalence rules used for recorded metadata; a partially present or malformed pair is rejected and quarantined rather than signaling an unverified process.

On macOS, a daemon launched through `run.command` / the generated `.app` bundle may run from a bundle path different from the CLI executable. Identity acceptance compares canonicalized executable paths when available, or accepts the documented bundle prefix `<app folder>/Mail Assistant Pro.app/Contents/MacOS/` as the same logical application. A path outside both forms is stale.

If any identity check fails, the PID file is stale and must be quarantined or removed before a new daemon starts. No signal may be sent to a process that fails identity validation.

### 15.3 Start

- `daemon start` first acquires the transient start-serialization lock, then performs a brief try-lock probe on `data/daemon.lock`. If acquisition fails, it reports `daemon_already_running` without signaling or spawning over the live owner.
- If acquisition succeeds, the starter releases the lock immediately before spawning the detached child, then waits for the child to reacquire the lock and create its readiness marker. The starter must not hold the lock while waiting, because the child must acquire and hold it for its lifetime.
- The daemon writes the owner PID into `daemon.lock`, then writes `daemon.pid`, `daemon.json`, and `data/daemon.ready` only after it has acquired the lock. `started_at` is fixed when the daemon acquires ownership. The daemon does not refresh metadata again until after its first scheduling cycle, avoiding a race with the starter’s readiness observation; later refreshes reuse the fixed timestamp so deleted or malformed artifacts are recoverable without changing the lifecycle start time.
- Before spawning, the starter clears the ownership lock’s previous owner PID and removes stale `daemon.pid`, `daemon.json`, and `daemon.ready` files. This prevents a reused PID from satisfying a readiness wait with old metadata.
- The starter’s readiness wait uses the same full ownership and identity validator as status/stop; it must not accept a ready file whose PID, metadata pair, process-start token, executable, or lock-owner record is incomplete or inconsistent.
- If readiness or metadata write fails, the starter terminates the child only while that direct child has not been reaped; when `try_wait` is inconclusive, the recorded process-start token must still match. It then reports failure without leaving an untracked daemon or signaling a reused PID.
- The starter must not depend on a shell or external `kill` executable. Signaling uses native OS APIs.

### 15.4 Stop

- `daemon stop` validates PID identity before signaling.
- SIGTERM (or platform equivalent) is sent first; SIGKILL escalation is used only after the configured grace period and only if the full identity validator still resolves to the same PID. This narrows the PID-reuse race before the destructive signal.
- `daemon.pid`, `daemon.json`, and `daemon.ready` are removed only after the process is confirmed gone or reaped and the ownership lock is still unowned; if a replacement daemon has acquired the lock, its metadata is left intact. The `daemon.lock` inode is retained; its kernel lock is released when the owner exits, and removing the inode would allow a concurrent starter to create a different lock file.
- GUI quit uses the same bounded stop sequence as SPEC-010 §10.7, but must not signal an unverified PID.

### 15.5 Platform Support Matrix

| Platform | Daemon support | Requirement |
|---|---|---|
| macOS | Yes | Full lifecycle support. |
| Linux | Yes | Full lifecycle support. |
| Windows | Yes if implemented; otherwise fail closed | `daemon start`, tray auto-fetch, and status must report `daemon_not_supported` rather than spawn an unmanageable process. |
| Other Unix | No until implemented | Fail closed with `daemon_not_supported`; process identity cannot be established without a platform-specific implementation. |

A platform may move from unsupported to supported only after lifecycle tests pass on that platform.

### 15.6 Stale Files

- Malformed PID or metadata files are quarantined as `daemon.pid.corrupt-<timestamp>` / `daemon.json.corrupt-<timestamp>` / `daemon.ready.corrupt-<timestamp>` and do not block startup.
- A live lock with no matching or complete PID metadata is treated as authoritative only when the lock-file PID names a live, non-zombie process; the running daemon repairs its metadata on the next loop iteration.
- Stale readiness and metadata files are removed after identity validation.
- Retain at most the 5 most recent quarantines per lifecycle filename pattern; older quarantines may be removed only after the newest is safely written. Release packaging must not ship quarantined lifecycle files.

## Acceptance Criteria

1. Two concurrent `daemon start` attempts cannot both succeed.
2. A stale PID reused by an unrelated process is detected and never signaled, including the case where the unrelated process holds the ownership lock but fails executable or process-start identity checks.
3. A missing or malformed PID file does not prevent recovery when no daemon holds the lock; a missing metadata pair under a live lock is recovered from the lock-file PID.
4. A failed daemon start does not leave an untracked child process and removes stale readiness/metadata before spawning.
5. Stop confirms termination before removing lifecycle artifacts, but never removes the ownership-lock inode.
6. Windows either implements the full lifecycle or fails closed with a classified error; it never spawns an unmanageable daemon.
7. No daemon lifecycle action requires a shell or external `kill` binary.
8. `daemon.json` and `daemon.ready` agree on PID, `started_at`, process-start token, and executable path, and that PID matches the owner PID recorded in `daemon.lock`, before a PID may be signaled.
9. PID `0` and values outside the positive signed `pid_t` range are quarantined or ignored without invoking liveness or signal APIs.
10. A metadata refresh does not change the daemon lifecycle’s `started_at`.
11. SIGKILL escalation revalidates the same PID and executable identity after the grace period.
12. Missing-metadata recovery applies the same executable canonical/bundle equivalence rules as full metadata validation, and stop cleanup does not remove a replacement daemon’s metadata.
