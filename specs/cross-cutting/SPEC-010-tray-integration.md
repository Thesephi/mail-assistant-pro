# SPEC-010: Tray / Menu-Bar Integration

**Status:** `[WIP]` · v0.7 · 2026-12-26
**Module:** `rust-app/src/platform/` (new), `rust-app/src/app.rs`, `rust-app/Cargo.toml`, `rust-app/tiers.toml`, `rust-app/i18n/`, `Makefile`
**Dependencies:** SPEC-006 (native shell, §6.5 Close semantics, §6.9 build system, §6.13 deep-link), SPEC-004 (supply chain, no secrets), SPEC-008 (tier manifest), SPEC-001 (§1.3 Fetch now)

## Intent

Give the **full GUI** a native presence in the OS status area while it runs: a macOS **menu-bar extra** (`NSStatusItem`), a Windows **notification-area** icon (`Shell_NotifyIcon`), or a Linux/BSD **StatusNotifierItem** over D-Bus. The icon is a launcher for the app's main operations and a sign that the app is running — it is **not** a second settings UI and adds no business logic. All OS-specific code is confined to one module; any failure degrades to today's behavior (no icon; Close quits, with the bounded auto-fetch stop).

## Terminology

| OS | User-facing name | Native API | Where it appears |
|---|---|---|---|
| macOS | Menu-bar extra / status item | `NSStatusItem` (`NSStatusBar`) | Right side of the top menu bar |
| Windows | Notification area ("system tray") | `Shell_NotifyIcon` | Right end of the taskbar; may be collapsed into the `^` overflow |
| Linux / BSD | StatusNotifierItem (SNI) + DBusMenu | D-Bus `org.kde.StatusNotifierItem` | Desktop panel tray area; GNOME requires the AppIndicator extension |

macOS has no "system tray"; the correct term is **menu-bar extra / status item**.

## Requirements

### 10.1 Scope

**In scope (v0.1):**

- Exactly one tray icon per **full-GUI process** (launched with no arguments).
- A **four-action-item menu written in plain user language** — no “daemon”, “PID”, “IMAP”, or configuration jargon: **Configure**, **Fetch mails**, **Start auto-fetch** (or **Stop auto-fetch** while it runs), **Quit** (§10.5). “Auto-fetch” is the user-facing name for the background fetcher. The four actions are introduced by a non-interactive **Mail Assistant Pro** identity header and a divider.
- Window lifecycle change: with a tray icon active, the footer **Close** button is a **pure hide** — it does not stop auto-fetch and does not exit the process; the tray's **Quit** item **stops auto-fetch and then quits the app** (§10.7). Without a tray, Close falls back to Quit (graceful failover, kept in v0.4).

**Out of scope (v0.1), explicitly:**

- Single-instance coordination. Two GUI launches produce two icons and two windows (today's behavior); no IPC or lock file is added.
- Hiding the Dock icon on macOS (activation policy `Accessory`). The app keeps the default `Regular` policy: Dock icon and Cmd-Tab entry remain. Changing it alters window activation and is a separate spec decision.
- Restoring the window by clicking the macOS Dock icon while hidden (eframe/winit expose no reopen event). The tray's **Configure** item is the supported path.
- Tray icon in `--deep-link`, `--screenshot`, `--daemon`, and every CLI subcommand (§10.8).
- Notifications, badges, auto-update, or a dynamic settings menu.
- Technical status surfaces in the menu (PID, schedule counters, last-error text).

### 10.2 Platform Matrix & Graceful Degradation

- **macOS:** one status item; menu opens on click; template (monochrome) image so it inverts with light/dark menu bars.
- **Windows:** one notification-area icon; right-click menu; double-click opens the window; auto re-registers after Explorer restarts (`TaskbarCreated`, provided by `tray-icon`).
- **Linux/BSD:** one SNI item via the `ksni` backend; menus via DBusMenu. Works on KDE Plasma, XFCE, Cinnamon, MATE, Budgie. **GNOME Shell without the AppIndicator extension has no SNI host** → install fails → app continues without a tray (§10.9).

The tray is an **enhancement, never a requirement**: every platform must run the full app with no tray present.

### 10.3 Dependency & Build Policy

- Exactly **one** direct dependency: `tray-icon`, pinned to an exact version in `rust-app/Cargo.toml` (SPEC-004 §4.1; `=0.28.0` at time of writing). Menus come from its re-export (`tray_icon::menu`, i.e. `muda`); do **not** add `muda`, `ksni`, `objc2-*`, or `windows-sys` as direct dependencies for tray work.
- OS-specific transitive dependencies are declared by `tray-icon` under Cargo `[target.'cfg(...)']` tables. The app crate must not declare target-specific dependencies for the tray.
- Linux/BSD: `tray-icon = { version = "=0.28.0", default-features = false, features = ["ksni"] }`. The default `libappindicator` backend (GTK 3 + `libappindicator3-dev`) must not be enabled — it would add system-library build requirements to `make release`.
- Cargo feature `tray = ["dep:tray-icon"]`, declared in `rust-app/tiers.toml` as `tier = "free"` (available in both profiles; the tray is a free capability, not a paid gate) and listed in `profile-free`. This keeps SPEC-008 §8.3 validator rule 4c satisfied without changing the validator.
- The crate must still compile and pass tests with the `tray` feature disabled, so a platform whose backend is broken can be shipped with one manifest edit.

### 10.4 Module Boundary

New module `rust-app/src/platform/` with a single adapter:

```rust
// src/platform/mod.rs
pub mod tray;

// src/platform/tray.rs
pub enum TrayAction { Configure, FetchMails, StartAutoFetch, StopAutoFetch, Quit }

pub struct Tray { /* opaque: owns the tray icon + menu items */ }

impl Tray {
    /// Best-effort install. `None` = no tray on this system/backend.
    pub fn install(ctx: &egui::Context) -> Option<Tray>;
    /// Non-blocking drain of queued tray/menu events.
    pub fn poll(&mut self) -> Vec<TrayAction>;
    /// Disable “Fetch mails” while a cycle is in flight.
    pub fn set_fetching(&mut self, fetching: bool);
    /// Swap the toggle label between Start/Stop auto-fetch (throttled).
    pub fn set_auto_fetch_running(&mut self, running: bool);
}
```

Rules:

1. `app.rs` knows only `platform::tray::{Tray, TrayAction}` and calls `install` once and `poll` per frame.
2. `AppState`, `backend/`, `cli/`, and `ui/` contain **no** tray imports or types. The tray calls existing public functions (`AppState::start_fetch`, `fetcher::daemon_pid`, `fetcher::start_daemon`, `fetcher::stop_daemon`, plus the `stop_daemon_wait` helper from §10.7).
3. Tray-related `#[cfg(target_os = …)]`, `#[cfg(windows)]`, and `#[cfg(unix)]` appear **only** under `src/platform/`. Existing non-tray cfg sites in `backend/` (file modes, `setsid`) are out of scope.
4. If a tray action cannot be expressed through an existing GUI/CLI operation, the operation is added to the backend/CLI **first**; the tray stays a projection of the CLI surface.

`make all` gains a boundary check that fails if `cfg(target_os`/`cfg(windows)` appears outside `rust-app/src/platform/` in tray-related code (a plain `grep` gate, same style as `fmt-check`).

### 10.5 Menu Model

The menu has **exactly four actionable items**, in this order. It opens with a
non-interactive **Mail Assistant Pro** identity header followed by a divider;
those are identity chrome, not actions, and never emit a command. Every label
is plain user language — no technical identifiers, status codes, PIDs,
addresses, or paths.

| Identity chrome |
|---|
| **Mail Assistant Pro** |
| — divider — |

| Item (en) | Action | Label / enablement rules |
|---|---|---|
| **Configure** | Show + focus the main GUI window | Always enabled; restores a hidden window |
| **Fetch mails** | `AppState::start_fetch(smart = true)` — the smart widened-window cycle (SPEC-011) | Disabled while a fetch is in flight (SPEC-001 §1.3 single-flight) |
| **Start auto-fetch** / **Stop auto-fetch** | `fetcher::start_daemon` / `fetcher::stop_daemon` | **One toggle item** whose label follows `fetcher::daemon_pid`: “Start auto-fetch” when stopped, “Stop auto-fetch” when running; re-read ≤ 1 Hz |
| **Quit** | **Stops auto-fetch, then quits the app** (§10.7) | Always enabled |

- **Fetch mails runs the smart cycle (SPEC-011, v0.5)**: `run_cycle_smart` over the configured mailboxes, widening each mailbox’s retro window one-shot to cover everything since its last successful fetch plus a 30-minute margin. It is **not** the same operation as the footer “Fetch now” button (which stays a plain configured-window `run_cycle`, SPEC-002 §2.2) or CLI `fetch run` — but it shares the single `AppState::start_fetch` code path and the same in-flight guard. The tray renders only the plain fetched/new/errors outcome; the smart cycle’s richer payload is CLI-only.
- **Auto-fetch state is conveyed by the toggle label alone** — there is no separate status line, or PID display in the menu. The static app-name identity header and divider are not status surfaces and are shown while the menu is open.
- **Friendly text only:** labels and any tooltip avoid “daemon”, “PID”, “IMAP”, “schedule”, “interval”, and “configuration file”. The `de`/`vi` catalogs translate the same plain meaning.
- **Close vs. Quit:** the menu exposes no “Close”/“Hide” item. Hiding is done with the footer **Close** button; exiting the app is done only with **Quit** (which stops auto-fetch first). The two are deliberately not interchangeable.
- **Primary activation:** Windows double-click opens the window; macOS and Linux/BSD show the menu on primary click (platform convention), with **Configure** as the explicit way back to the window.
- **Single-flight:** menu actions are queued via `poll()` and applied once per frame; double-clicks cannot start two fetches (the existing `fetching` guard is authoritative), and the auto-fetch toggle cannot race two daemon actions.
- **Localization:** all labels go through the existing `i18n` catalogs (`tray.*` keys) in `en`, `de`, `vi`; a unit test asserts all three catalogs define every `tray.*` key. Missing keys fall back to the key name via `i18n::translate`. When the active locale changes while a tray is installed, all tray labels and tooltips are refreshed to the new locale, not only the auto-fetch toggle.
- **No data in labels:** no mailbox addresses, config values, tokens, or filesystem paths. The only label variation is the auto-fetch toggle wording.
- **Friendly errors:** failures are mapped to plain messages (`tray.err_already_running`, `tray.err_unavailable`, `tray.err_action_failed`) — never raw error codes, PIDs, or paths. They surface as one non-blocking toast/log line.

Canonical English catalog entries (the `de`/`vi` catalogs carry the same plain meaning):

| Key | en |
|---|---|
| `app_name` | Mail Assistant Pro |
| `tray.configure` | Configure |
| `tray.fetch_mails` | Fetch mails |
| `tray.start_auto_fetch` | Start auto-fetch |
| `tray.stop_auto_fetch` | Stop auto-fetch |
| `tray.quit` | Quit |
| `tray.err_already_running` | Auto-fetch is already running. |
| `tray.err_unavailable` | Auto-fetch isn't available on this system. |
| `tray.err_action_failed` | That didn't work. Please try again. |

### 10.6 Event Loop & Threading

- `Tray::install` is called **once**, on the first full-GUI frame (not the creation closure): tray-icon requires the event loop to be *running* on macOS, not merely created. The call is on the main thread (Windows/Linux backends also require a running event loop).
- `tray-icon` delivers events through global handlers. The adapter registers `TrayIconEvent::set_event_handler` and `MenuEvent::set_event_handler` once, forwarding into an `mpsc` channel and calling `egui::Context::request_repaint()` so a hidden/idle window wakes immediately.
- `poll()` drains the channel with `try_recv` (bounded by the number of events in the queue) and performs **no** blocking I/O. Fetch work continues on the existing worker thread (`AppState::start_fetch`); daemon start/stop are process-level calls and must complete in < 50 ms or be moved to a worker thread.
- The `Tray` value is main-thread-only (not `Send`) and lives in `MailApp`; dropping it removes the icon. Installing a second tray in the same process is a programmer error and must be rejected (the global handler makes it unsound).

### 10.7 Window Lifecycle: Close vs. Quit

Decision (pure function, unit-tested):

```rust
fn close_outcome(tray_active: bool) -> CloseOutcome { … } // Hide | Quit
```

- **Tray active:** **Close is a pure hide** (`ViewportCommand::Visible(false)`). This is the footer **Close** in **both views** — Mailboxes Management and Mailbox Configuration share one handler, so their behavior is identical; there is no separate “minimize” action and no GUI “Quit” button. Close performs **no shutdown work**: it sends no signal, does not cancel an in-flight fetch, does not remove `data/daemon.pid`, and does not exit the process. The process, the tray icon, and auto-fetch keep running. **Quit** in the tray menu is the only way to exit from the UI (besides OS/terminal termination); it **stops auto-fetch and then quits the app**.
- **Tray unavailable (`install` returned `None`) — failover (MUST keep):** **Close quits**, using the same shutdown sequence below (stop auto-fetch, then exit). A hidden window with no tray would strand the user; hiding is therefore permitted **only** when `Tray::is_active()` is true. This is the **only** case in which the footer Close button exits the app.
- **Exit path (Quit, and tray-less Close).** Both use one shutdown sequence:
  1. If `fetcher::daemon_pid` is `Some`, ask it to stop (SIGTERM path; `daemon_not_running` is not an error).
  2. Poll `daemon_pid` every ≤ 100 ms for up to 2 s. If the process is still alive, force-terminate that PID (SIGKILL on Unix) and wait ≤ 1 s more.
  3. Close all viewports and exit 0. If the stop failed or timed out, report one friendly line through the existing toast/log channel and **still exit** — Quit must never hang or refuse to quit.
- **Backend contract:** stopping must confirm termination before `data/daemon.pid` is removed, so a subsequent “Start auto-fetch” cannot spawn a second daemon. The tray may call a new `stop_daemon_wait(timeout)` helper; the CLI `daemon stop` contract (SPEC-006 §6.3) is unchanged.
- **Known platform gap:** `is_process_alive` is currently a Unix implementation (non-Unix builds are an MVP stub, `rust-app/src/backend/fetcher.rs`). On such platforms Quit has nothing to stop; “Start auto-fetch” reports the friendly unavailable message. The item stays visible so the menu shape is stable across platforms.
- Quitting therefore stops the background fetcher **even if it was started by the agent/CLI** (`daemon start`); this is intentional: quitting the app ends background mail fetching. CLI `daemon stop` itself is unchanged.
- Hiding must not stop auto-fetch or in-flight fetches; fetch results continue to update `AppState` and are visible when the window is reopened.
- The **Configure** action restores and focuses the window; if the window is already visible it only focuses it.
- The tray icon disappears when the process exits.
- The existing macOS Dock icon and Cmd-Tab entry remain (Regular activation policy, §10.1).

### 10.8 One-Shot and Headless Modes (MUST NOT install a tray)

- **Deep-link mode** (`config --field <field>`) is a **one-off app execution**: no tray icon, no menu, no menu-bar status item, no activation-policy change, no interaction with a tray owned by another running GUI instance. The window stays 300×170, decoration-free, and the process exits 0 after **Confirm & close** (or exits on window close/cancel). Its exit uses the plain close path — it **must not** run the §10.7 auto-fetch shutdown, so closing an agent-opened credential form never stops a daemon the agent started.
  - Rationale: the deep-link window is an agent-triggered credential form, not a long-lived app. A status item would imply background persistence, outlive the user's mental model, and clutter the menu bar for every agent-driven field entry. The deep-link and full-GUI processes are independent (no IPC today), so skipping installation is sufficient and safe.
- **Screenshot mode** (`--screenshot`), **daemon mode** (`--daemon`), and **all CLI subcommands** install no tray and emit no tray log lines. These paths must not even link the tray install call at runtime (call sites are in the GUI-only `app.rs` path).
- A second full-GUI launch installs its **own** tray icon (documented limitation, §10.1); it does not adopt the first instance's icon.

### 10.9 Failure & Degradation (MUST)

`Tray::install` returns `None` — and the app continues normally — when any of these occur:

- No SNI host on the session bus (GNOME without the AppIndicator extension, minimal window managers, headless sessions).
- Status-item/notification-area API error, icon RGBA decode failure, menu construction failure.
- The `tray` cargo feature is disabled.

Requirements:

- **Never panic.** No `unwrap`/`expect` on any tray code path; OS errors are converted to a single `tray unavailable: <reason>` message. `cargo clippy -- -D warnings` stays green.
- **Never block startup.** Installation is attempted once, synchronously, during app creation; a platform call that blocks must not prevent the first frame. On any error the window opens with no tray; the failure is reported through the existing action-log/toast channel (one line, 12 px, no modal, no secrets).
- **Never strand the user.** Close hides only while `Tray::is_active()` is true (§10.7). If installation failed, the window is never hidden.
- **Runtime icon loss:** on Windows the icon re-registers after an Explorer restart (`TaskbarCreated`, handled by `tray-icon`). On other platforms the icon lives as long as the process; there is no separate recovery path in v0.1.

### 10.10 Assets & macOS Menu-Bar Rendering

- New asset `rust-app/assets/tray-template.png`: **monochrome** glyph on a transparent background, sized for the menu bar (18×18 pt; render at 36×36 px for 2× displays), installed with `with_icon_as_template(true)` so macOS tints it for light/dark menu bars.
- `assets/icon.png` remains the Dock/window icon (SPEC-006 §6.5) and must **not** be used as the menu-bar image (full-color art renders poorly at menu-bar size and ignores template tinting).
- The icon is embedded with `include_bytes!` like `ICON_BYTES`; no runtime file lookup, no network fetch.
- Windows/Linux use the same template asset; the backends scale/tint as required.

### 10.11 Security & Supply Chain

- No new runtime data files, no network calls, no elevated privileges, no environment secrets (the tray image is a compiled-in asset).
- Menu labels and tray log lines never contain credentials, mailbox addresses, config values, or absolute paths (SPEC-004 §4.2). Backend errors keep their existing stable codes; user-visible tray text maps them to the friendly messages in §10.5.
- `make audit` must stay free of high/critical advisories; `tray-icon` is MIT/Apache-2.0. The added lockfile surface is the per-target trees only (macOS/Windows transitive versions are already present via `eframe`).

### 10.12 Verification

**Unit tests (no OS APIs):**

- `close_outcome(true) == Hide`, `close_outcome(false) == Quit`.
- Menu-id → `TrayAction` mapping, including unknown ids → ignored.
- Auto-fetch label selection: stopped → `tray.start_auto_fetch`, running → `tray.stop_auto_fetch`.
- Friendly error mapping: `daemon_already_running` → `tray.err_already_running`, unavailable backends → `tray.err_unavailable`, anything else → `tray.err_action_failed` (no raw codes/PIDs leak).
- Every `tray.*` key exists in `en`, `de`, `vi` catalogs.

**Manual per-OS checklist (record results in the PR):**

| Step | macOS | Windows | Linux |
|---|---|---|---|
| Full GUI launch shows one icon | menu bar, right side | notification area | panel tray |
| Icon adapts to light/dark | yes (template) | n/a | depends on theme |
| Configure restores hidden window | yes | yes | yes |
| Close hides, process survives | yes | yes | yes |
| Fetch mails disabled while fetching | yes | yes | yes |
| Auto-fetch label flips Start ↔ Stop | yes | yes | yes |
| Quit stops auto-fetch, then exits; icon disappears | yes | yes | yes |
| Deep-link launch shows **no** icon | yes | yes | yes |
| No-SNI/unsupported session: no icon, Close quits | simulate | simulate | GNOME w/o extension |

**Snapshot gate:** the tray is OS chrome and is invisible to the offscreen `--screenshot` pipeline. `make screenshots` / `make diff` are unaffected and must stay at zero diff. Proof of the icon is a manual screen capture of the menu bar/panel (light and dark) attached to the PR; the zero-diff + approval gate is waived **only** for that tray image with explicit user approval.

**Docs:** SPEC-006 §6.5 is updated to the conditional Close semantics and §6.13.2 to the no-tray, no-shutdown deep-link rule. `RELEASE_AGENTS.md` gains one sentence in the GUI section: the full GUI's **Quit** also stops auto-fetch, while the deep-link form never does — so agents keep using deep-link for credential entry.

## Acceptance Criteria

1. Launching the full GUI (`mail-assistant-pro` with no arguments) installs exactly one tray icon on macOS, Windows, and Linux/BSD with an SNI host; the icon is removed when the process exits.
2. The menu contains **exactly four actionable items** in §10.5 order — **Configure**, **Fetch mails**, **Start/Stop auto-fetch**, **Quit** — after the localized **Mail Assistant Pro** header and divider. Header and divider emit no actions. Labels use plain user language, localized in `en`/`de`/`vi`, with no credentials, addresses, config values, paths, PIDs, or technical jargon.
3. **Fetch mails** runs one smart cycle (SPEC-011) through `AppState::start_fetch(smart = true)` — the same shared path and in-flight guard as the footer “Fetch now” button, but the widened-window backend — and is disabled while a fetch is in flight; repeated clicks cannot start concurrent fetches.
4. **Start auto-fetch / Stop auto-fetch** is a single toggle whose label follows `daemon_pid` within 1 s; it calls the existing daemon functions, and failures surface as one non-blocking log/toast line.
5. With the tray active, **Close hides** the window from **both** views (Mailboxes and Config, same handler) and performs no shutdown work (no daemon signal, no PID removal, no fetch cancellation, no process exit); process, icon, and auto-fetch survive; **Configure** restores and focuses it; **Quit** stops auto-fetch (bounded ≤ 2 s), then exits 0 and removes the icon.
6. With the tray unavailable (install returned `None`), **Close quits** through the same shutdown sequence (stop auto-fetch, bounded wait, exit) — the failover path is a MUST and the only case where footer Close exits; no hidden-with-no-tray state is reachable; `close_outcome` is unit-tested for both branches.
7. Deep-link launch (`config --field email|app-password`) installs **no** tray icon and no menu, changes no activation policy, stops no running auto-fetch, and still saves + exits 0 in the 300×170 one-shot window; a concurrently running full-GUI tray is unaffected.
8. `--screenshot`, `--daemon`, and all CLI subcommands install no tray and log no tray messages.
9. Unsupported environment (no SNI host; forced icon/menu failure) launches the GUI normally, reports one `tray unavailable:` line, and never panics; `cargo test` and `cargo clippy -- -D warnings` pass.
10. macOS uses `assets/tray-template.png` as a **template** image (inverts with light/dark); the Dock icon remains (Regular activation policy, §10.1).
11. Windows icon re-registers after an Explorer restart; double-click opens the window; right-click shows the menu.
12. Linux/BSD builds with `default-features = false, features = ["ksni"]` and requires no GTK/libappindicator system packages; GNOME without the AppIndicator extension degrades to no tray + Close = quit.
13. Exactly one direct dependency is added (`tray-icon`); no target-specific dependencies for the tray appear in `rust-app/Cargo.toml`; the `tray` feature is declared in `tiers.toml` (free) and both profiles build.
14. No tray types or imports exist outside `src/platform/`; a `make all` boundary check fails if tray `cfg(target_os)`/`cfg(windows)` leaks into other modules; `AppState`, `backend/`, `cli/`, `ui/` are unchanged by tray concerns.
15. `make all` passes (fmt-check, clippy, test, audit, boundary check); `make screenshots`/`make diff` stay at zero diff; the manual tray captures (light/dark) are attached and explicitly approved.
