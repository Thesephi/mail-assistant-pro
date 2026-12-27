# SPEC-006: Native Rust App (egui)

**Status:** `[WIP]` · v0.31 · 2026-12-26
**Module:** `rust-app/` (entire system — standalone binary)
**Dependencies:** SPEC-001 (configuration), SPEC-002 (Gmail fetcher), SPEC-003 (conversation tracker), SPEC-004 (security), SPEC-005 (conversation summary), SPEC-008 (tiered build profiles), SPEC-010 (tray/menu-bar integration), SPEC-014, SPEC-015, SPEC-016, SPEC-017

## Intent

Deliver a self-executable app (`mail-assistant-pro`) with two faces: a frameless native egui window for humans, and a CLI for programmatic lifecycle management. The app runs with no toolchain, no browser, and no runtime installation.

**Distribution model.** The end user gets a per-platform folder (`release/darwin`, `release/linux`, `release/win`) containing the binary and a shipped `AGENTS.md`. The user drops that folder into their LLM harness workspace (Claude Code, Codex, OpenCode); the harness agent reads the shipped `AGENTS.md` and manages the app's lifecycle on the user's behalf. The folder is the user's self-contained unit — binary, documentation, and **all app data including credentials** live inside it. The agent is the primary operator of the CLI; the human is the primary viewer of the GUI.

**Agent-guided config entry.** When the agent needs credentials (Gmail App Password, etc.) it must not ask the user to type them as plain text into the chat. Instead, the agent opens the app's GUI at the appropriate config view (§6.13), the user enters the data through the native form, and — once saved — the agent reads it back via `config get` and continues. This keeps secrets out of chat logs.

## Requirements

**Human identity.** The human-facing application name is **Mail Assistant Pro**
(localized through `app_name` where the GUI/adapters render it). Technical
package, CLI, repository, and release-file names remain the infrastructure
identifier `mail-assistant-pro`; macOS-localized bundle keys may use the
human name without changing the executable name (SPEC-008 §8.6.2).

### 6.1 Project Structure

```
rust-app/
  src/app.rs          — egui app: view routing, theme, window sizing
  src/cli/            — CLI subcommands (agent interface, JSON output)
  src/ui/             — egui views: titlebar, mailboxes, config, deep-link
  src/platform/       — OS adapters: tray/menu-bar (SPEC-010)
  src/backend/        — config I/O, IMAP client, fetcher, tracker, summarizer
  src/lib.rs          — library crate (cargo test can import backend modules)
```

### 6.2 Data Directory

All data lives in `data/` **inside the app folder** (the directory containing the binary). Never in the home directory or process cwd.

| Path | Purpose | Mode |
|---|---|---|
| `data/config.json` | Mailbox config | 0600 |
| `data/daemon.pid` | PID of the running fetch daemon | 0600 |
| `data/fetch-index-<mailbox-id>.json` | Per-mailbox seen message-IDs + UID/UIDVALIDITY + routing map | 0600 |
| `data/conversations/` | Conversation markdown files | 0700 |

If the app folder sits inside a git repository, `data/` must be gitignored.

### 6.3 CLI Commands

| Command | Description |
|---|---|
| `config set --email E [--app-password-stdin] [--interval H] [--retro H]` | Updates mailbox config. `--interval`/`--retro` are **floating-point hours** within 0.05..=100000 (SPEC-001 §1.3) — an out-of-range or unparsable value is a usage error. The app password is read from stdin when `--app-password-stdin` is present; a blank/omitted stdin value preserves the stored secret. The legacy `--app-password <P>` argument is **deprecated** for one release cycle: it remains accepted, and successful commands include a structured `warning` field in the stdout JSON. Stderr remains reserved for JSON error payloads, so the warning must not be a plain stderr line. The flag must be removed in the next release (SPEC-004 §4.2, SPEC-007 §7.5). |
| `config get` | Mailbox config as JSON with secrets redacted. |
| `config --field <field-name>` | Opens the GUI deep-linking to a single-field config view (see §6.13). |
| `fetch run` | Run one fetch cycle now. |
| `fetch-smart` | Smart fetch (SPEC-011): one cycle over every usable mailbox with each mailbox's retro window widened **one-shot** to cover everything since its last successful fetch (`lastSuccessFetch` + a 30-minute margin), never below the configured `fetchRetroHours`. `data/config.json` is never written. JSON output adds `mailboxes[]` (`retroHoursUsed`, `widened`, `lastSuccessFetch`) and `touchedConversations[]` (files created/appended this cycle). |
| `daemon start` | Start the background fetch loop. The daemon is **detached** (`setsid` at spawn): its own process group/session, stdout/stderr to /dev/null, so harnesses that kill the command's process group on completion cannot take the daemon down with them. Lifecycle ownership, PID identity validation, and platform support are specified in SPEC-015. Fails if one is already running or the platform is unsupported. |
| `daemon stop` | Stop the background daemon. |
| `status` | Show daemon state, last fetch, next scheduled fetch. |
| `conversations list` | JSON list of all conversation files. |
| `conversations show <name>` | Full markdown content of one conversation file. |
| `--version` | Print version. |
| (no args) | Open the full GUI window. |

### 6.4 Command Gating & Error Contract

- The CLI has **no authentication or session gating**: every command operates directly against `data/`. There is no `setup`, `auth login`, or `auth logout` command, and no `setup_required` / `setup_already_exists` / `invalid_session` / `session_expired` / `auth_failed` error codes.
- On a fresh install (no `data/config.json`) read commands succeed with empty state (`mailbox list` → `[]`, `status`, `conversations list`, `fetch run`, `daemon start`); write commands create the config lazily on first write.
- **JSON contract:** success payloads print as single-line JSON on stdout (exit 0); errors print `{"error": "<stable_code>", "message": "...", "hint": "..."}` on stderr with a non-zero exit. Stable codes: `backend_error`, `paid_plan_required` (SPEC-008 §8.4), `invalid_field` (§6.13.1), `unsupported_provider` and `provider_mismatch` (SPEC-012 §12.5). No secret ever appears in any payload (SPEC-004 §4.2).

### 6.5 GUI Layout

The frameless window uses egui with a fixed 800×800 viewport. There is no auth gate (SPEC-001 §1.1): the app opens at Mailboxes; navigation is Mailboxes → Config.

| View | Shown when | Content |
|---|---|---|
| **Mailboxes** | Always (entry view, SPEC-001 §1.2) | Mailbox list with provider, email, enabled state, per-mailbox fetch status, and gated markers (SPEC-009). Add-mailbox form (provider drop-down, Gmail address, masked App Password, schedule Grid, enabled toggle). |
| **Config** | Mailbox selected (SPEC-001 §1.3) | Gmail address, App Password (masked + show/hide, required), schedule fields ("fetch every X hours", "fetch past Y hours" — int ≥ 1, defaults 1/24, rendered in an aligned `egui::Grid`, one field per row), language drop-down (instant-apply), ← Back to Mailboxes. |

**Layout shell (both views).** A bottom footer panel (`egui::Panel::bottom`, fixed height 60px, non-resizable) is always pinned to the window's bottom edge and split into two equal 50%-width columns: the left column is the **action-log area** (Config: fetch status / last-error text, 12px, wrapped; long messages scroll vertically inside the area, max height 44px), the right column holds the **action buttons**, right-aligned (Config: Fetch now / Save / Close; Mailboxes: Close only). **Close hides the window while a tray icon is active; otherwise it quits the app (failover).** With a tray icon installed, Close is a pure hide — identically in the Mailboxes and Config views, since both footers share one handler — performing no shutdown work: the process keeps running and auto-fetch is untouched (the tray's **Quit** item is the only UI exit; it stops auto-fetch, then quits the app). When the tray is unavailable, Close quits through the same shutdown sequence — stop auto-fetch, then exit (SPEC-010 §10.7). The content area above the footer is a `ScrollArea` — short content sits at the top, content taller than the viewport scrolls. Action buttons never float mid-window and never overlap log text regardless of content length.

### 6.6 Screenshot Mode

The binary supports: `mail-assistant-pro --screenshot <path.png> --view <mailboxes|config> --state <empty|filled|error|saved> [--theme <light|dark>]`. It renders the requested view offscreen at a fixed 800×800 viewport, writes the PNG, and exits 0.

Snapshots are stored in the tiered layout defined by SPEC-008 §8.7: `screenshots/<tier>/<theme>/SPEC-006-<view>-<state>-<theme>.png` with `<tier>` ∈ {`free`, `paid`} and `<theme>` ∈ {`light`, `dark`} (e.g. `screenshots/free/light/SPEC-006-config-empty-light.png`). `make screenshots` builds both profiles and renders the full view × state × theme matrix into each tier folder. The `--screenshot` headless mode uses plain egui (not taffy) for reliable text rendering; the GUI uses taffy for all layout (verified visually on a real display).

### 6.7 Multi-Provider Design

Provider-specific logic must not be hardcoded. Use a capability-driven approach with a `provider` flag. Define a `PROVIDER_FLAGS` map so provider-specific signals (labels, threadId) are requested only when the provider declares support. Heuristic rules serve as a fallback for unknown providers.

### 6.8 No Network Server

The app opens no network server. The only outbound traffic is IMAP (`imap.gmail.com:993`) and the optional LLM endpoint — both over TLS. This property means no network security headers, no CORS, no binding concerns, and the app is not reachable from other machines.

### 6.9 Build System

**Makefile is the sole SDLC entry point** (`make all` is the CI entry point):

| Target | Action |
|---|---|
| `make all` | fmt-check, clippy, test, audit, platform-boundary check (SPEC-010 §10.4) |
| `make build` | cargo build (debug) |
| `make run` | build + launch GUI |
| `make test` | cargo test |
| `make fmt` / `make fmt-check` | cargo fmt / --check |
| `make clippy` | cargo clippy -- -D warnings |
| `make audit` | cargo audit (gate on high/critical) |
| `make screenshots` | render all view × state × theme PNGs for both tiers (SPEC-008 §8.7) |
| `make diff` | pixel-diff screenshots against baselines (tiered paths, SPEC-008 §8.7) |
| `make release` | release build + assemble `release/<platform>/{free,paid}/` (SPEC-008 §8.6) |
| `make clean` | cargo clean + remove release/ |

### 6.10 Testing

- **Unit tests:** config I/O (including legacy-shape and lazy-creation handling), IMAP protocol parser (against recorded transcripts), MIME text extraction, classification rules, summary/filename derivation, quoted-content dedup.
- **Integration test:** `cli_lifecycle.rs` drives the actual binary through fresh-install reads (empty state, no config) → config set/get (redacted) → a conversation file (SPEC-003/005 markdown) → conversations list/show; verifies lazy config creation, on-disk file modes, and the JSON error contract.
- Secrets discipline: secrets never appear in `config get` output, error text, or unmasked CLI logs.

### 6.11 AGENTS.md Shipment

- `release/` is fully gitignored. The tracked source is `RELEASE_AGENTS.md` at the repo root.
- `make release` renders `release/<platform>/AGENTS.md` from `RELEASE_AGENTS.md` via `sed` substitution (`{{platform}}`, `{{binary}}`).
- The shipped `AGENTS.md` contains all agent-facing information (lifecycle, error recovery, safety rules, conversation data guide, agent interaction guide) as defined in SPEC-007.
- Every darwin release additionally ships a `run.command` launch wrapper alongside `AGENTS.md` (SPEC-008 §8.6.2) — the standard macOS launch entry point; Linux/Windows releases ship binary + `AGENTS.md` (+ bundled `i18n/`). Folder contents are governed by SPEC-007 §7.1.

### 6.12 Operability

The agent can operate the entire lifecycle through the CLI alone — no GUI window is required for any step. The GUI remains the surface a human uses: whenever the end user must type information, the agent should prefer opening a deep-linked GUI view over collecting input in chat (see SPEC-007 §7.9, v0.5).

### 6.13 Deep-Link Config Views

When the agent needs the user to enter or update a specific configuration value, it opens the GUI with a deep-link to a focused single-field view instead of asking for the value in chat.

#### 6.13.1 CLI Entry Point

The agent invokes:

```
./mail-assistant-pro config --field <field-name>
```

Where `<field-name>` is a supported field identifier (case-sensitive):

| Field name | View shown | Pre-populated source |
|---|---|---|
| `email` | Email input + "Confirm & close" button | Current value from `data/config.json` if present; otherwise empty |
| `app-password` | Masked password input (hidden on render) + show/hide toggle + "Confirm & close" button | The input starts empty; the stored secret is never loaded. Show/hide only unmasks text typed in the current session (§6.13.2, SPEC-004 §4.2). |

Saving the `email` field applies SPEC-012 §12.4 provider re-detection (auto-select on a supported domain; reject with `unsupported_provider` on a known-unsupported domain, or on an unresolvable domain when the mailbox has no provider yet — the deep-link window stays open with the inline error). The agent may pass a provider explicitly via the optional `mailbox add`/`config set`/`mailbox edit` `--provider` flag (SPEC-012 §12.5) or pick one in the GUI add form or Config-view drop-down (SPEC-012 §12.3); a dedicated deep-link field for the provider is not needed.

The command does **not** require a CLI session token. Per §6.4 the GUI
operates without a session; gating the deep-link launcher behind the 12 h
session broke the agent's config flow whenever the token expired (observed
in the field: the window never opened, and the only signal was a
`session_expired` JSON line). Launching the deep-link GUI requires local
shell access, i.e. machine ownership — the same trust level as opening the
GUI by double-click.

If the requested `<field-name>` is not a supported field, the CLI returns a JSON error:

```json
{"error": "invalid_field", "message": "supported fields: email, app-password", "hint": "run: mail-assistant-pro config --help"}
```

#### 6.13.2 Deep-Link View Behavior

When launched via `--field`:

1. **Window sizing** — The window is sized to fit the single-field view minimally. Target dimensions: **300×170** pixels (width × height). This gives room for the heading, hint label, input field, optional error text, show/hide toggle (app-password only), and the "Confirm & close" button. The window is **not resizable**.

2. **Overflow guarantee** — The window **must never clip** any UI element. If the fixed window dimension does not have enough space to render all controls without clipping, the layout must either:
   - Use a larger fixed dimension, or
   - If the required size would exceed a reasonable maximum (400×300), **inform the user to specify a new size** and wait for confirmation before proceeding. The window remains hidden until a suitable size is determined.

3. **Pre-population** — For `email`: load the current value from `config.json` (if any) and place it in the text field. For `app-password`: the input starts visually empty and the stored secret is never loaded into the buffer. Show/hide only changes the mask of newly typed input (SPEC-004 §4.2).

4. **Text persistence** — The text input buffer **must survive across frames**. Typed input must persist — it is never re-created from `prefill` on each frame. This prevents the regression where typing characters causes them to vanish on the next render.

5. **Show/hide persistence** — For the `app-password` view, the show/hide toggle state **must survive across frames** — it is not re-initialised each frame. Toggling must never populate the buffer with the stored secret; it only unmasks text the user has typed in this session.

6. **Confirm & close** — A single "Confirm & close" (or "Save & close") button commits the value:
   - For `email`: writes the full config (preserving other fields unchanged).
   - For `app-password`: updates only the app-password field in config (preserving other fields).
   - **Mailbox creation:** If `config.json` has zero mailboxes (e.g., on a fresh install), the save functions must **create a default mailbox** before writing — the same behaviour as `config set`. This prevents the regression where the save silently fails with "no mailbox configured".
   - On success: the GUI exits immediately (window closes, process exits 0).
   - On validation error: show an inline error under the field and keep the window open.
   - On save error: show the error message as inline text so the user can see what went wrong.

7. **No titlebar** — The deep-link mode uses a decoration-free window (no minimize/maximize/close chrome) — just the input area and the confirm button.

8. **Initial input focus** — The single input receives keyboard focus exactly once, on the first frame after the window opens. The app must not re-request it on later frames (see item 9).

9. **Keyboard focus traversal** — The single input starts focused (once, on the first frame, per item 8). `Tab` moves focus forward and `Shift + Tab` backward through the view's controls (input → show/hide toggle → "Confirm & close", wrapping around); the focused widget renders egui's standard focus ring. Once a button has focus, `Enter` (or `Space`) activates it exactly like a mouse click. This is egui's built-in focus system — the app must **not** re-request input focus on every frame, or it would steal focus back from the Tab-navigated button (regression guard in `ui/deep_link.rs` focus tests). Pressing `Enter` while the *input* has focus does not submit; the user must Tab to the button first.

10. **One-shot execution — no tray.** A deep-link launch installs **no** tray/menu-bar icon, menu, or activation-policy change, and its exit does not stop a running auto-fetch (SPEC-010 §10.8). The process remains a transient one-shot: it exits 0 after "Confirm & close" (or exits on window close/cancel).

11. **Extensibility** — New fields are added by:
   - Adding a new variant to the `DeepLinkField` enum.
   - Adding a corresponding `ui/` module or rendering branch in `app.rs`.
   - The window size adapts based on the number of visible controls (auto-sized to content + padding).

#### 6.13.3 Agent Workflow

The agent's interaction pattern for config entry:

1. Detects that a credential or config value is needed (e.g., the user hasn't provided an App Password yet).
2. Runs `./mail-assistant-pro config --field app-password`.
3. The GUI opens with a masked password field, "Confirm & close" button.
4. The user types the App Password into the form and clicks the button.
5. The window closes; the agent then runs `config get` to confirm the saved state and continues the lifecycle.

The agent **never echoes** the raw App Password into chat logs. The value travels through the native form only.

## Acceptance Criteria

1. No `package.json`, `node_modules`, or `npm` invocation anywhere; `make all` passes (fmt-check, clippy, test, audit).
2. `make release` on macOS produces `release/darwin/mail-assistant-pro` + `release/darwin/AGENTS.md` rendered from `RELEASE_AGENTS.md`; `release/` is gitignored.
3. The shipped `release/darwin` folder dropped into an empty agent workspace allows the harness agent — following only the shipped `AGENTS.md` — to complete the full lifecycle unaided: `config set` with real Gmail → `daemon start` → an observed fetch cycle → at least one conversation markdown under `data/conversations/` (SPEC-003/005 format) → `conversations list`/`show` works. All app data lives inside the app folder's `data/` directory.
4. The app is fully operable through the CLI alone — no GUI window is required for the item 3 lifecycle.
5. Running the binary with no arguments opens a frameless, content-sized window (no browser, no address bar). The GUI flow mailbox management → config works and matches §6.5.
6. File modes verified on disk: `data/config.json` 0600, `data/conversations/` 0700.
7. No secret ever appears unmasked in the GUI, CLI output, logs, or error text.
8. `cargo clippy -- -D warnings` and `cargo test` pass; `cargo audit` is free of high/critical advisories.
9. All `--screenshot` states are captured for both build profiles (free, paid) in light and dark, under the tiered `screenshots/<tier>/<theme>/` layout (SPEC-008 §8.7); every diff against baseline is intentional; the user has explicitly approved all snapshots.
10. `config --field email` opens a ~300×170 window with an email input (pre-populated from config), "Confirm & close" button, and inline error messages; on save the window closes and exits 0.
11. `config --field app-password` opens a ~300×170 window with a masked password input (hidden on first render), show/hide toggle that persists state, inline error messages, and "Confirm & close"; on save the window closes and exits 0.
12. `config --field <unknown>` returns a JSON error with `error: "invalid_field"` and lists the supported fields.
13. The deep-link views use a decoration-free, non-resizable window (no titlebar chrome).
14. **No element is clipped** by the deep-link window — all controls (heading, hint, input, button) are fully visible within the window bounds at all times.
15. **Typed input persists across frames** — the text buffer is not recreated from `prefill` on each render cycle; characters typed by the user remain visible.
16. **Show/hide toggle persists** — the password visibility state survives across egui frames for the app-password view.
17. **Save works when `mailboxes` is empty** — `config --field` succeeds even on a fresh install (no `data/config.json`); a default mailbox is created automatically.
18. **Save errors are visible** — when the save fails, the error text is rendered inline under the input field (not silently swallowed).
19. **Keyboard traversal works** — in both deep-link views, `Tab`/`Shift + Tab` move focus between the input and the buttons (with a visible focus ring), and `Enter` on a focused button saves exactly like a mouse click; focus is granted to the input only on the first frame (§6.13.2 items 8–9).
20. **Close/Quit follows tray availability** — with a tray icon active, the footer Close button in **both** views (Mailboxes and Config) hides the window and the app keeps running (Quit from the tray); without a tray, Close quits the process. Both quit paths stop auto-fetch before exiting, bounded (SPEC-010 §10.7).
21. **Deep-link remains one-shot** — `config --field …` installs no tray icon, menu, or activation-policy change, stops no running auto-fetch, and exits 0 after save (SPEC-010 §10.8).
