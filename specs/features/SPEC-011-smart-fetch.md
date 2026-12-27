# SPEC-011: Smart Fetch Command (`fetch-smart`)

**Status:** `[WIP]` · v0.4 · 2026-12-26
**Module:** `rust-app/` (CLI, fetcher backend, fetch-index state)
**Dependencies:** SPEC-002 (fetcher), SPEC-006 (native app / CLI), SPEC-009 (multi-mailbox), SPEC-007 (agent distribution guide), SPEC-010 (tray)

## Intent

The shipped `AGENTS.md` (SPEC-007) currently makes the end-user's agent reconstruct a
"smart retro" fetch by reasoning: read `status`, check whether the per-mailbox retro
window reaches `lastFetch − 30 min`, widen `fetchRetroHours` persistently via
`config set --retro` when it doesn't, then run `fetch run`. That reasoning is
error-prone for weaker harness models, and the widening step mutates the user's saved
schedule as a side effect they never asked for. `fetch-smart` moves the logic into the
binary: one fetch path that fetches every usable mailbox with an effective retro window
guaranteed to cover everything since that mailbox's last **successful** fetch, without
ever writing `data/config.json`. It backs the tray's "Fetch mails" action and the CLI
`fetch-smart` command.

## Requirements

### 11.1 Command surface

- New **top-level** CLI subcommand `fetch-smart`, present identically in both build
  profiles — no tier gating (SPEC-008 §8.4 unaffected; it is not a mailbox mutation).
- On macOS it is invoked as `./run.command fetch-smart` with **no wrapper change**:
  `run.command` already execs every non-GUI subcommand straight through to the binary
  with stdout/stderr and exit-code pass-through (SPEC-008 §8.6.2).
- `fetch run` is unchanged and remains the plain "fetch now with configured windows"
  command. The Mailbox Config view's "Fetch now" button and the daemon keep using the
  plain configured-window path (SPEC-002 §2.2).
- JSON contract per SPEC-006 §6.3/§6.4: single-line JSON on stdout, exit 0; errors as
  `{"error": "<stable_code>", "message": "...", "hint": "..."}` on stderr with non-zero
  exit. No secret ever appears in any payload (SPEC-004).

### 11.2 Per-mailbox smart retro window

For each enabled usable mailbox the cycle considers, the **effective retro window** is.
Gated mailboxes (SPEC-009 §9.1) and disabled mailboxes are omitted entirely.
Enabled but unconfigured mailboxes (empty email or empty provider placeholder) are
reported in `mailboxes[]` with their configured window and `widened: false`, then
skipped without a network attempt. Missing/undecryptable credentials and unsupported
providers are also reported with their configured window and classified in top-level
`errors`. The **effective retro window** is:

- Baseline = the mailbox's `data/fetch-index-<mailbox-id>.json` field
  **`lastSuccessFetch`** (§11.4), the timestamp of the last cycle that actually fetched
  the mailbox.
- If a baseline exists: `required = (now − lastSuccessFetch) + margin`, where the
  margin is a fixed **30 minutes** (`SMART_FETCH_MARGIN_HOURS = 0.5`), and
  `effective = max(fetchRetroHours, required)`.
- If there is **no baseline** (never successfully fetched): `effective = fetchRetroHours`
  — first-run behavior is then identical to `fetch run`.
- The window may only **grow**; it is never reduced below the configured
  `fetchRetroHours`.
- The window is applied exactly as SPEC-002 §2.2 prescribes: coarse day-granular
  `SINCE` upper bound plus the exact per-message cutoff on the parsed `Date` header;
  messages with absent/unparseable dates are kept.
- **One-shot semantics (hard rule):** the effective window exists only for this
  invocation. `data/config.json` is **never written**; `fetchRetroHours` is never
  mutated. This supersedes the persistent "widen via `config set --retro`" instruction
  previously given to end-user agents (SPEC-007 update, §11.6).

Backend shape: `fetcher::run_cycle_smart(data_dir)` iterating usable mailboxes and
calling the existing per-mailbox cycle with an optional `retro_override_hours`
parameter; `run_cycle` (daemon / config-view path) passes no override and is otherwise
unchanged. The smart cycle returns the ordinary `FetchResult`; the richer payload in
§11.3 is assembled by the CLI command only.

### 11.3 CLI output

Success payload (stdout, exit 0) — a superset of `fetch run`:

```json
{
  "fetched": 12,
  "newConversations": 3,
  "errors": [],
  "mailboxes": [
    {"id": "…", "email": "…", "lastSuccessFetch": "2026-12-09T04:00:00Z", "retroHoursUsed": 72.5, "widened": true}
  ],
  "touchedConversations": [
    {"file": "alice-project-kickoff-….md", "created": false}
  ]
}
```

- `retroHoursUsed` — the effective window in hours; `widened` — `true` when it
  exceeded the configured `fetchRetroHours` for that mailbox.
- `touchedConversations` — **every conversation file this cycle created or appended
  to** (from the tracker's per-message routing result). This is the end-user agent's
  direct input for its post-fetch summarization step: it reads exactly these files and
  no extra `conversations list` diffing is needed.
- `mailboxes` entries cover every enabled usable mailbox the cycle considered,
  including failed, unconfigured, and credential-error mailboxes. Their outcomes are
  reflected in the top-level `errors`, prefixed by email as today. Disabled and
  gated mailboxes are omitted.
- Per-mailbox failure semantics unchanged (SPEC-002 §2.2): one mailbox's failure is
  logged and skipped; others continue. Fresh install (no `data/config.json`): empty
  result with all arrays empty, exit 0 — same as `fetch run` (SPEC-006 §6.4).
- The tray's "Fetch mails" action (§11.5) uses the same `run_cycle_smart` backend but
  renders only the ordinary `FetchResult` (fetched / new / errors) through the existing
  `FetchFinished` event; it does not surface `touchedConversations` or `retroHoursUsed`.

### 11.4 `lastSuccessFetch` baseline field

A new field in `data/fetch-index-<mailbox-id>.json`, additive and optional:

- `lastSuccessFetch: Option<String>` (RFC 3339 UTC) — stamped **only** on a cycle that
  actually fetched the mailbox to completion. It is the smart-fetch baseline (§11.2).
- **Failure definition.** A cycle is a *failure* — and must **not** stamp
  `lastSuccessFetch` — when the mailbox cannot be retrieved at the mailbox level: IMAP
  connect error, `LOGIN` error, `SELECT` error, or `SEARCH` error (the existing
  early-return paths in `run_cycle_with`). Per-message errors *within* an otherwise
  completed window are **not** failures: the window was fetched (dedup protects
  already-seen messages), so the cycle **stamps** `lastSuccessFetch`.
- `last_fetch` (§11.5 below) continues to be stamped on **every** cycle including
  failures, preserving daemon scheduling semantics. The two fields are independent.

### 11.5 Daemon / GUI / tray / `last_fetch` semantics

- `last_fetch` keeps its **current** meaning and behavior: stamped every completed
  cycle, success or failure. This is what the daemon's `mailbox_due` compares against
  (`now >= last_fetch + interval`), so a persistent failure still backs off rather than
  re-attempting every 60 s. No daemon retry-storm regression.
- Daemon scheduling (`run_daemon` / `mailbox_due`) is unchanged; it reads `last_fetch`,
  never `lastSuccessFetch`.
- Config-view "Fetch now" button and the CLI `fetch run` keep the plain configured-window
  path.
- **Tray "Fetch mails" (SPEC-010):** re-pointed from `run_cycle` to `run_cycle_smart`,
  so the menu item does a smart (widened-window) fetch. Both the tray and the config-view
  button already funnel through the single `AppState::start_fetch`; that method gains a
  mode (plain vs smart) or the tray handler calls the smart path directly. No new GUI
  view. The tray remains a thin projection with no business logic (repo AGENTS.md).

### 11.6 Shipped guide & spec updates

- **SPEC-007 (version bump):** the rendered `AGENTS.md` "Fetch new emails" interaction
  pattern becomes: run `fetch-smart` (through the harness's network-escalation flow),
  then read the `touchedConversations` files and summarize them for the user. The
  manual retro reasoning (status → compute → `config set --retro` → `fetch run`) is
  **removed** from the guide. The bare-trigger rule ("go" / "triển" / "tiếp") maps
  directly to `fetch-smart` + summarize. `fetch-smart` joins the network-escalation
  command list in **all three mandated positions** (§7.10: top boxed rule, lifecycle,
  Hard-rules recap), the "Other commands" list, and the error-recovery rows that
  currently point at `fetch run`.
- **SPEC-006 §6.3 (version bump):** add the `fetch-smart` row to the CLI commands table.
- **Rendered-guide entry-point matrix (v0.3):** because fetches come from four
  entry points (agent `fetch-smart` / agent `fetch run` / config-view "Fetch now"
  / tray "Fetch mails" / daemon cycles), the rendered `AGENTS.md` must contain a
  single table that maps each entry point to its window behavior (smart vs.
  configured-window plain), especially for GUI surfaces the agent cannot see or
  verify from the CLI — so the harness agent answers button questions from the
  table instead of guessing. The daemon's plain (configured-window) cycle and the
  tray's smart cycle are each stated in exactly one place in the table.
- **SPEC-010 (version bump):** the "Fetch mails" tray item now performs a smart fetch
  (widened window) rather than a plain configured-window fetch; it remains the same
  single code path as the CLI `fetch-smart` backend, just rendering the plain result.
- `run.command.tmpl`: no change (pass-through already covers new CLI subcommands).

## Acceptance Criteria

1. Fresh install: `fetch-smart` prints
   `{"fetched":0,"newConversations":0,"errors":[],"mailboxes":[],"touchedConversations":[]}`
   and exits 0.
2. Configured retro 24 h, mailbox `lastSuccessFetch` 72 h ago: one `fetch-smart`
   fetches messages up to 72.5 h old; `retroHoursUsed` = 72.5, `widened` = true;
   `data/config.json` is byte-identical before and after.
3. `lastSuccessFetch` 1 h ago with configured retro 24 h: `retroHoursUsed` = 24,
   `widened` = false (window never shrinks or grows below the configured value).
4. Never-fetched mailbox (no `lastSuccessFetch`): `retroHoursUsed` = configured value;
   behavior identical to `fetch run` for that mailbox.
5. A mailbox-level failure (connect/login/select/search error) leaves
   `lastSuccessFetch` at its previous value and still updates `last_fetch`; the next
   smart fetch therefore re-covers the gap. A completed window with per-message errors
   *does* stamp `lastSuccessFetch`.
6. `touchedConversations` lists exactly the files created or appended during the
   cycle (verified against `data/conversations/` state), with `created` correct for
   new vs. appended conversations.
7. Multi-mailbox (paid build): one failing mailbox does not abort the others; its
   `mailboxes[]` entry and the top-level `errors` reflect the failure (SPEC-002 §2.2).
8. Unit tests cover the window computation (recent baseline, stale baseline, missing
   baseline, clamp-at-configured), the `lastSuccessFetch` stamp/no-stamp cases, the
   `mailboxes[]` reporting rule for enabled unconfigured/credential-error mailboxes,
   and the JSON payload shape; CLI smoke test asserts exit codes.
9. No new GUI view: `make diff` shows zero snapshot deltas across all tiers/themes. The
   tray menu item is unchanged visually; its behavior change is covered by the backend
   tests and a manual screen capture per SPEC-010 §10.12.
10. Rendered guide check: `fetch-smart` appears in all three §7.10 escalation positions
    and in the Hard-rules recap; the manual retro-reasoning steps no longer appear.
