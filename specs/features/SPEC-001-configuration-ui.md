# SPEC-001: Configuration UI

**Status:** `[WIP]` · v0.24 · 2026-12-26
**Module:** `rust-app/` (UI + config storage)
**Dependencies:** SPEC-006 (native shell), SPEC-010 (§10.7 Close/Quit semantics), SPEC-017 (data integrity & recovery)

## Intent

Allow the user to manage mailbox connections and system behavior via native egui views (SPEC-006). The data model supports **multiple mailboxes** with identical structure in both build profiles (free and paid); only the *quota* is tier-gated (SPEC-009). Configuration is persisted to `data/config.json` and consumed by the backend at startup and at runtime.

> **Note (v0.16, 2026-12-07):** The in-app auth gate was removed entirely (§1.1): no Setup/Login views, no `data/.auth` sidecar, no `data/session` token, no `setup`/`auth` CLI commands, no session TTL. The Mailbox Management view is now the unconditional entry point; the config file is created lazily on first write. Rationale: the app runs no network server, so the gate only ever faced a local single-user desktop where OS file modes already are the boundary.

> **Note (v0.21, 2026-12-10):** Mailbox rows are read from `data/config.json` during `AppState::new`, before the first frame. Startup must not rely on a later mutation or CLI command to populate the Mailbox Management list.

## Requirements

### 1.1 No Local Auth Gate

- The app has **no in-app authentication**: no Setup view, no Login view, no session token. The Mailbox Management view (§1.2) opens on every launch. The app opens no network server (SPEC-006 §6.8); OS file permissions (0600/0700) on `data/` are the security boundary (SPEC-004 §4.3).
- A missing `data/config.json` is a fresh install: the app starts with zero mailboxes and the file is created on the **first save** (lazy creation). Read-only surfaces tolerate the missing file.
- A `config.json` in an unrecognized or legacy shape (e.g. the pre-multi-mailbox single-`gmail` schema) is treated as **unconfigured**: the app shows the Mailbox Management view fresh. There is **no migration code** — users of older builds delete `data/config.json` manually if they want a clean state.

### 1.2 Mailbox Management View

The main view (before per-mailbox configuration):

- **Mailbox list** — one row per configured mailbox: provider, email address, enabled/disabled state. Mailboxes the current build may not *use* (beyond the free quota, SPEC-009) are shown with a `gated` marker but are never hidden or deleted.
- **Startup read (v0.21)** — the first Mailbox Management frame is populated from the current data directory's config; an absent or unreadable/legacy config is the empty fresh-install list. Subsequent local mutations reload the list in place.
- **Add mailbox** — opens the add form (§1.3). In a **free build the button is disabled** with the standard tooltip "Only available in the paid plan" (SPEC-008 §8.9) once one mailbox exists; in a paid build it is always enabled (no quota).
- **Remove mailbox** — removes a mailbox from the config and (paid builds) deletes nothing else; conversation files and fetch indexes are left in place. In a free build, remove is disabled for gated mailboxes (SPEC-009).
- **Configure** — opens the Mailbox Config view (§1.3) for the selected mailbox.
- Navigation order: **Mailbox Management** → Mailbox Config.

### 1.3 Mailbox Add / Config Form

- **Provider** — drop-down list of supported providers, extended by **SPEC-012 §12.3**: the drop-down opens unselected ("Detect from email…"), lists every registry provider by label, and auto-selects via the domain heuristic when the user enters an email. Unresolvable/unselectable addresses fail Add with the "currently unsupported provider" message (SPEC-012 §12.3–12.4). See Multi-Provider rules in repo AGENTS.md.
- **Layout rules** — schedule fields render in an aligned `egui::Grid` (one field per row; no width-dependent wrapping) in both the add form and the Config view. The language selector is a drop-down (instant-apply), not a button list. Both views share a bottom footer panel pinned to the window's bottom edge, split into **two equal 50% columns**: the **left column is the action-log area** (fetch status / last error; long messages wrap onto multiple lines and the area scrolls vertically), the **right column holds the action buttons**, right-aligned (Config: Fetch now, Save, Close; Mailbox Management: Close only). Content taller than the viewport scrolls (SPEC-006 §6.5).
- **Email address** — text input, required (all providers; label key `config.email_address`, SPEC-012 §12.7).
- **App Password** — masked password input with show/hide toggle, required. Provider-specific generation: Gmail uses a 16-character token from [myaccount.google.com/apppasswords](https://myaccount.google.com/apppasswords); other IMAP providers use their own app-password flow (SPEC-012 §12.1, Appendix A). The value is persisted verbatim (spaces included); only an empty entry is treated as blank.
- **Fetch interval** — **float** ≥ 0.05 hours (default 1), **per mailbox**. Fractional values are allowed so users can pick a finer cadence (e.g. `0.25` = 15 min, `1.5` = 90 min).
- **Fetch retro time** — **float** ≥ 0.05 hours (default 24), **per mailbox**, same fractional rules. Sub-hour retro windows are applied by the fetcher's exact `Date` cutoff (SPEC-002 §2.2), since IMAP `SINCE` is day-granular.
- **Numeric input** — both fields are egui `DragValue`s over `f64` with `range(0.05..=100000)`, `max_decimals(2)`, and drag speed `0.05` (Shift for a slower 0.01 step). The display shows up to 2 decimal places (e.g. `1.00`, `0.25`, `1.5`); a typed value outside the range is **clamped** to the nearest bound (never silently reset to the default); an unparsable or empty field is reset to that field's default. Stored values are rounded to 2 decimals (0.01 h = 36 s resolution).
- **Enabled** — checkbox (default true); a disabled mailbox is skipped by the fetcher (SPEC-002 §2.2).
- **Save** — writes config to `data/config.json` and triggers an in-place schedule reload for a running daemon (per mailbox). A blank App Password preserves the stored secret. On a successful save there is **no toast**: the Save button's label is replaced by a checkmark (✓) for 2 seconds, then reverts to the "Save" label. Save failures still surface an error toast.
- **Fetch now (in-flight state)** — clicking "Fetch now" runs a single-mailbox fetch cycle for only the mailbox being edited (§1.3, v0.24): no other mailbox is connected to and no other fetch index is recorded. It sets the fetching flag **synchronously** in the same frame: the button becomes **disabled** (no repeat clicks while a fetch is underway) and its text label is replaced by egui's built‑in `Spinner` painted over the button centre (a blank label of the same `min_size` keeps the layout stable). The footer status line simultaneously shows the "Fetching…" state. When the fetch completes (success **or** error), the spinner and disabled state are removed and the "Fetch now" label returns. A missing, stale, disabled, unconfigured, undecryptable, or unsupported single mailbox produces an explicit error rather than a silent empty success.
- **Fetch status line errors are transient** — a fetch error shown in the footer status line is cleared (a) when a new fetch starts via "Fetch now" and (b) when another mailbox's Config view is opened, so an error is never attributed to the wrong mailbox or a later click.
- **Close** — hides the window while a tray icon is active (pure hide: no daemon signal, no PID removal, no fetch cancellation, no process exit); without a tray it quits the app via the bounded shutdown sequence (failover). Present on both views' footers (Config: after Save; Mailbox Management: sole button). Exiting is the tray's **Quit** item, which stops auto-fetch then quits the app (SPEC-010 §10.7).
- Per-provider form fields: all v1 providers share `email` + `appPassword` (SPEC-012 §12.1/§12.6); a serde-tagged provider union is deferred until a provider requires different fields.

### 1.4 Configuration File

- Path: `data/config.json` (relative to the app binary location).
- Format: JSON. Schema (single shape for **both** build profiles):

```json
{
  "mailboxes": [
    {
      "id": "string",
      "provider": "gmail",
      "email": "string",
      "appPassword": "v1.<base64 envelope> — encrypted at rest, SPEC-004 §4.9",
      "fetchIntervalHours": 1,
      "fetchRetroHours": 24,
      "enabled": true,
      "llmBaseUrl": "optional — string, SPEC-005 §5.6",
      "llmApiKey": "optional — v1.<base64 envelope>, encrypted at rest, SPEC-004 §4.9 + SPEC-005 §5.6",
      "llmModel": "optional — string, SPEC-005 §5.6",
      "machineFingerprint": "string — 16 hex chars, SPEC-004 §4.9.4"
    }
  ]
}
```

- `llmBaseUrl` / `llmApiKey` / `llmModel` — optional per-mailbox LLM config (SPEC-005 §5.6): all three present or all three absent; partial means no LLM. `llmApiKey` is redacted like `appPassword`.
- `appPassword` and `llmApiKey` are never stored in plaintext: each is a machine-bound AES-256-GCM envelope per **SPEC-004 §4.9** (encrypt on write, decrypt in-memory before use, re-entry flow on decrypt failure). `machineFingerprint` is per-mailbox diagnostic metadata (SPEC-004 §4.9.4).
- No migration: a config that fails to deserialize is quarantined per SPEC-017 §17.3 and the user re-enters via the GUI. It is not silently overwritten by the next write.

- `id` — stable mailbox identifier: the first 16 lowercase hex chars of the SHA-256 of the lowercased email address. Generated on add; immutable thereafter, including when the user changes the email address (it salts conversation filenames per SPEC-003 §3.2 and keys the fetch index per SPEC-002 §2.3, so it must never change under existing files). Used by the fetch index and conversation file naming (SPEC-002 §2.3, SPEC-003 §3.2).
- Created on first save; permissions 0600. File-level locking prevents partial reads and lost updates (SPEC-017 §17.1).
- `config get` (CLI) returns the JSON with **all** `appPassword` values redacted.
- **Design decisions:**
  - **No `version` field.** There is no migration path; an unknown or legacy shape is treated as unconfigured (§1.1), so a version stamp would be dead weight.
  - **Flat provider fields.** `email`/`appPassword` sit directly on the mailbox object; a serde-tagged provider enum is introduced only when a second provider requires genuinely different fields (repo AGENTS.md, Multi-Provider rules).
  - **Defaults via serde.** `fetchIntervalHours` (1), `fetchRetroHours` (24), and `enabled` (true) default when missing, so hand-edited configs still load. A missing `mailboxes` array loads as empty (fresh state), not an error.
  - **Float fields.** `fetchIntervalHours` / `fetchRetroHours` are `f64` hours (SPEC-002 §2.2). JSON numbers serialize without a trailing `.0` when integral (`1`, `24`), so previously written integer configs remain valid input and previously written files are unchanged by a re-save; a legacy integer value (`24`) deserializes into the same field. The GUI clamps a below-floor or non-finite value up to 0.05 and a value above 100000 down to 100000; a hand-edited config carrying an out-of-range value is clamped on load and is never an error. The GUI `DragValue` range remains `0.05..=100000`. The CLI is stricter: an out-of-range or unparsable value is a usage error (SPEC-006 §6.3), not a silent clamp.
  - **Quota anchor.** Array order is meaningful: index 0 is the usable mailbox in free builds (SPEC-009 §9.1).

### 1.5 Theme

- Light and dark modes follow the OS appearance (egui `Visuals`).
- Default palette is grey-scale.

## Acceptance Criteria

1. First launch opens the Mailbox Management view directly with zero mailboxes; the first save creates `data/config.json` (0600). No app-level credentials file exists.
2. The Mailbox Management view lists all mailboxes with provider, email, enabled state, and (in free builds over quota) a `gated` marker.
3. Add-mailbox form offers the provider drop-down (registry of generic IMAP providers — SPEC-012 §12.1), domain auto-detection, email address, masked App Password, per-mailbox **fractional** interval and retro time (accepts `0.25`, `1.5`, `24`), and an enabled toggle. Entering `0.5` and saving stores `0.5` and the daemon schedules a 30-minute cadence.
4. Saving persists the mailboxes array to `data/config.json` (0600) and triggers an in-place per-mailbox schedule reload (no daemon restart needed).
5. `config get` returns the config with every `appPassword` redacted.
6. In a free build the Add mailbox button is disabled (standard paid-plan tooltip) once one mailbox exists; a paid build always allows adding.
7. A legacy single-`gmail` config.json is treated as unconfigured (fresh Mailbox Management state); no migration code exists.
8. Theme adapts to light/dark OS preference.
9. All `--screenshot` states for the Mailbox Management and Mailbox Config views are captured in light and dark for both tiers; user has approved all diffs (SPEC-006 AC #9, SPEC-008 §8.7).
10. Clicking "Fetch now" immediately (same frame) disables the button and shows the spinner in place of the label; both revert to the normal enabled button once the fetch result arrives. The click fetches only the selected mailbox and leaves other mailboxes’ fetch indexes untouched (covered by the `config` / `fetching` screenshot state, the synchronous `fetching` unit test, and the single-mailbox backend tests).
11. A legacy config with integer `fetchIntervalHours`/`fetchRetroHours` (e.g. `24`) loads unchanged; saving it re-serializes without introducing a fractional artifact (`24`, not `24.0`).
12. The footer **Close** button follows SPEC-010 §10.7 in both views: with a tray icon active it only hides the window (auto-fetch and process keep running); with no tray it quits via the bounded auto-fetch stop. The tray **Quit** item stops auto-fetch and then quits the app.
13. After a CLI-level mailbox configuration, opening the full GUI lists the same mailbox(es) on its first frame without any add/edit action or data-folder migration.
