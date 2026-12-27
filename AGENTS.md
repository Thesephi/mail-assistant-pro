# mail-assistant-pro — Agent Development Rules

This repo builds **mail-assistant-pro**: a self-executable Rust app (frameless egui GUI + JSON CLI) that fetches Gmail, tracks important conversations, and ships as a per-platform `release/` folder that end users drop into an LLM harness workspace (Claude Code, Codex, OpenCode). The authoritative spec is `specs/cross-cutting/SPEC-006-native-rust-app.md`; build profiles (free/paid tiers) are specified in `specs/cross-cutting/SPEC-008-tiered-build-profiles.md`.

## Workflow

1. **Spec first.** Every feature lives in a `specs/` file. See [Spec Categories](#spec-categories) for naming and placement.
   - Update the spec version bump each time it changes (`v0.1` → `v0.2` etc.).

2. **Implement to the spec.** Code must satisfy every acceptance criterion in the spec.
   - Reference the spec ID in commit messages and commentary (e.g., "implements SPEC-001 §1.3").

3. **Snapshot verification before "done".**
   - Every feature that touches the UI **must** have visual snapshot captures for all user-visible views, rendered offscreen by the app itself (`mail-assistant-pro --screenshot`, driven by `make screenshots`).
   - Snapshot files live in the tiered layout `screenshots/<tier>/<theme>/` (`<tier>` ∈ free|paid, `<theme>` ∈ light|dark) and are named after the spec + view (e.g., `screenshots/free/light/SPEC-001-config-fetching-light.png`). See SPEC-008 §8.7.

## Acceptance Gate

A spec is **not done** until all of these are true:

1. **Zero visual diff.** All UI snapshots are captured and diffed. Every pixel-level difference must be intentional and correct.
2. **User approval.** Present all snapshot diffs to the user. Wait for explicit approval. The feature is only considered "done" when the user approves all diffs or explicitly waives a diff.
3. **Real-mailbox regression suite passes** (SPEC-013) — for any logic update that touches mail setup or fetch logic. The suite (`rust-app/tests/regression_imap.rs`) connects to real IMAP mailboxes and runs one fetch cycle per provider enabled via `MAIL_ASSISTANT_PRO_<SEGMENT>_EMAIL` / `MAIL_ASSISTANT_PRO_<SEGMENT>_APP_PASSWORD` env vars. It passes when each cycle *returns successfully* — with or without new mail. Providers without credentials are skipped; on a machine where credentials are configured, a skip is not a pass.
4. **Release build succeeds.** `make release` and `make release-zip` must both exit 0 before the spec is considered done. They exercise artifact assembly, signing, universal-binary (lipo), and zip-naming paths (SPEC-008 §8.6/§8.6.3) that `make all`, tests, and screenshots never touch — a broken release path is invisible to everything else in this gate.

If a diff is unintentional (regression), fix it before resubmitting.

**OS chrome exception.** Native OS surfaces (tray/menu-bar icons) are invisible to the offscreen `--screenshot` pipeline. Their proof is a manual screen capture (light and dark) plus explicit user approval; the zero-diff gate applies to everything the app renders itself (SPEC-010 §10.12).

## Spec Categories

Specs are organized into two categories. When creating new specs, place them in the appropriate subdirectory:

### `specs/features/` — Business-feature specs

Domain-specific features that implement user-facing functionality. Each gets a new sequential number.

Examples: `SPEC-001-configuration-ui.md`, `SPEC-002-gmail-fetcher.md`, `SPEC-003-conversation-tracker.md`

### `specs/cross-cutting/` — Generic / infrastructure specs

Concerns that span multiple features or the entire system. These are written once and referenced by many feature specs. New ones get a new number.

Examples: `SPEC-004-security.md`

### Naming convention

```
SPEC-NNN-<kebab-case-name>.md
```

- `NNN` is a zero-padded, globally unique sequential number.
- Numbers are **not shared** across categories — each category starts its own sequence, OR use a single global sequence and prefix with the category name.
- The category subdirectory determines the scope; cross-cutting specs should not have feature-specific requirements.

### Spec template

Every spec must include:
- Header block: title, status (`[WIP]` or `✅`), version, date, module scope, dependencies
- Intent section (one paragraph)
- Requirements with numbered subsections (§N.N)
- Acceptance Criteria

## Visual Snapshot Requirements

- **All views** must have snapshots: initial states, every view, every form state (empty, populated, error, saved).
- Capture snapshots in **both light and dark** themes and for **both build profiles** (free, paid) — see SPEC-008 §8.7.
- Name snapshots consistently: `screenshots/<tier>/<theme>/SPEC-NNN-<view-name>-<theme>.png`.
- Renders come from `mail-assistant-pro --screenshot` at a fixed offscreen viewport (SPEC-006 §6.9). `make screenshots` builds both profiles and regenerates everything after a UI change; `make diff` compares against the baselines stored in the same tiered directory.

## Project Structure

```
specs/
  features/           — Business-feature specs (domain logic)
  cross-cutting/      — Generic specs (security, testing, infra)
rust-app/             — Rust crate (package: mail-assistant-pro)
  src/app.rs          — egui app: view routing, theme, window sizing
  src/cli/            — CLI subcommands (agent interface, JSON output)
  src/ui/             — egui views: titlebar, mailboxes, config, deep-link
  src/platform/       — OS adapters (tray/menu-bar, SPEC-010); cfg(target_os) stays here
  src/backend/        — config I/O, IMAP client, fetcher, tracker, summarizer
paid/                 — private submodule/fallback workspace (SPEC-018); two-repo layout, not committed by free work
RELEASE_AGENTS.md     — Source template rendered into release/<platform>/AGENTS.md at build
release/              — Build output: per-platform folders (binary + AGENTS.md + license doc) + per-tier zips, gitignored
screenshots/          — Visual proof artifacts (offscreen PNG renders)
  free/{light,dark}/  — Free-profile baselines (SPEC-008 §8.7)
  paid/{light,dark}/  — Paid-profile baselines (SPEC-008 §8.7)
Makefile              — Sole SDLC entry point (no node/npm anywhere)
```

## Platform Adapters

- OS-specific code lives in `rust-app/src/platform/`. Tray/menu-bar work is SPEC-010.
- The tray is a thin projection of the CLI/GUI operations — no business logic in `platform/`. If a tray action needs new behavior, add it to `backend/` + CLI first.
- No tray-related `cfg(target_os)`/`cfg(windows)` outside `src/platform/`; `make all` enforces this boundary.
- The tray must degrade gracefully: `install` returns `None` on unsupported systems, the window never hides without an icon, and Close falls back to quit.

## Build Commands

```bash
make build        # cargo build (debug, default profile)
make build-free   # debug build, free profile only (SPEC-008)
make build-paid   # delegate to paid/ workspace; if absent run: git submodule update --init
make run          # build + launch the GUI
make test         # cargo test (includes the SPEC-013 real-mailbox regression suite; providers without credential env vars are skipped)
make fmt          # cargo fmt
make fmt-check    # cargo fmt --check
make clippy       # cargo clippy (free profile) -- -D warnings
make audit        # cargo audit (gate on high/critical)
make screenshots  # render all view x state x theme PNGs for both tiers
make diff         # pixel-diff screenshots/ against baselines
make release      # release build + assemble release/<platform>/{free,paid}/ (SPEC-008 §8.6)
make release-zip # make release + per-tier zips at release/mail-assistant-pro-<platform>-<tier>-<version>.zip (SPEC-008 §8.6.3)
make release-free   # assemble free tier only — works without a paid/ checkout
make release-zip-free # zip the free tier only — works without a paid/ checkout
make clean        # cargo clean + remove release/ build output
make all          # fmt-check, clippy, test, audit, platform-check, tier-check — the CI entry point
```

`paid/` is a separate private repository mounted as a submodule (or a fallback
working copy before submodule promotion). Public free work never depends on its
contents; paid targets delegate there. Copying private sources into the public
repository is prohibited (SPEC-018 §18.8).

## Auth & Data

- The app runs **no network server**: the GUI calls the backend in-process and agents drive the CLI. The only outbound network is IMAP (TLS) and the optional LLM endpoint.
- All app data — config, credentials, conversation files, daemon PID — lives in `data/` **inside the app folder** (the directory containing the running binary; on end-user machines, the downloaded `release/<platform>` folder). Never in the home directory or process cwd.
- `data/config.json` is 0600; `data/conversations/` is 0700.
- Sensitive tokens (Gmail App Passwords, LLM keys) are never shown unmasked in the GUI, CLI output, logs, or error text.
- If the app folder sits inside a git repository, `data/` must be gitignored (it contains credentials).

## Multi-Provider (Generic IMAP Umbrella)

- Every supported provider shares one connection contract — **IMAP over TLS on port 993, authenticated with the email address plus an app-specific password** (no OAuth, no vendor SDK). `ImapMailboxConfig` is the single generic config type; its `provider` field selects a compile-time `ProviderSpec` from the registry in `rust-app/src/backend/provider.rs` (SPEC-012).
- When adding a new email provider, do **not** hard-code provider-specific logic in the fetcher. Use the capability-driven registry instead: append one `ProviderSpec` constant to `registry()` (id, label, host, port, flags, domains) — the add-mailbox drop-down, the email-domain detection heuristic, and `mailbox test` pick it up automatically, with zero fetcher-loop changes. The table order is the drop-down and message order.
- Capabilities: a `ProviderFlags` bit is `true` only when the fetcher actually consumes that signal (e.g. Gmail's threadId/labels). Keep heuristic rules as a fallback for missing signals or unknown providers.
- Provider resolution is one shared, pure function (`resolve_provider` in `provider.rs`): every CLI, GUI, and deep-link surface goes through it, so they agree on domain→provider detection, mismatch rejection, and the "currently unsupported provider" outcome. Known non-IMAP domains (e.g. Outlook, Proton) live in the known-unsupported detection map and never enter the registry.
- The mailbox JSON shape stays flat (`email` + `appPassword` shared by all v1 providers). Introduce a serde-tagged union only when a provider requires different credential fields.

---
