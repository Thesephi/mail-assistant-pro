# SPEC-002: Mail Fetcher

**Status:** `[WIP]` · v0.17 · 2026-12-26
**Module:** `rust-app/` (IMAP client, fetcher, classifier)
**Dependencies:** SPEC-001 (configuration), SPEC-014 (network resilience), SPEC-016 (email content pipeline)

## Intent

Periodically fetch emails from every enabled mailbox via IMAP, classify them by importance, and route them into the conversation tracking system (SPEC-003/005). The fetcher is mailbox-count agnostic: it iterates the `mailboxes` array from `data/config.json` (SPEC-001 §1.4), one connection per mailbox.

## Requirements

### 2.1 IMAP Connection (per mailbox)

- Connections are dispatched through a **provider registry**: the `provider` field of each mailbox config selects the connection parameters. The registry is the **generic IMAP provider type** of SPEC-012 §12.1 (ten v1 entries — see that table, not reproduced here): every entry is IMAP over TLS with email + app-password auth (credential stored in `data/config.json`). Provider-specific logic is never hard-coded in the fetcher loop (repo AGENTS.md, Multi-Provider rules); a `PROVIDER_FLAGS` map declares which IMAP-extended signals (labels, threadId, etc.) a provider supports.
- Each mailbox is an independent connection; credentials and failures are scoped to that mailbox.
- **`LOGIN` encoding** — username and password are sent as RFC 3501 quoted strings (backslash/quote escaped), so credentials containing spaces (e.g. a Gmail App Password pasted in its displayed `abcd efgh ijkl mnop` form) remain a single argument and never trigger a server syntax error. Control characters (including CR/LF) are rejected before encoding (SPEC-004 §4.4).
- **Registry shape** (`rust-app/src/backend/provider.rs`): a compile-time map from provider id to a `ProviderSpec`:

```rust
pub struct ProviderSpec {
    pub id: &'static str,        // "gmail"
    pub host: &'static str,      // "imap.gmail.com"
    pub port: u16,               // 993
    pub tls: TlsMode,            // Required — no plaintext transport
    pub auth: AuthKind,          // AppPassword { password_field: "appPassword" }
    pub flags: ProviderFlags,
}

pub struct ProviderFlags {
    pub thread_id: bool,         // IMAP THREAD extension → conversation grouping (§2.5)
    pub labels: bool,            // label metadata → classifier input (§2.4)
    pub move_to_archive: bool,   // future: server-side housekeeping
    pub id_command: bool,        // IMAP ID extension; unused today
}
```

  with `provider_spec(id) -> Option<&'static ProviderSpec>`. The gmail entry sets `thread_id: true`, `labels: true`, the rest `false`.
- **Rules:**
  - The fetcher requests `threadId`/label data **only when the corresponding flag is true**; when false it falls back to heuristics (subject similarity, `In-Reply-To`/`References` headers, sender-domain rules).
  - A config entry whose `provider` has no registry entry is marked **unsupported** in the UI and skipped by the fetcher with a logged, classified error — never a crash.
  - Adding a provider is one new `ProviderSpec` constant in `registry()` (id, label, host, domains, flags — SPEC-012 §12.1); the drop-down and domain detection pick it up automatically; zero fetcher-loop changes.

### 2.2 Schedule

- Each mailbox has its **own** `fetchIntervalHours` and `fetchRetroHours` (SPEC-001 §1.4), both **positive floating-point hour counts** (e.g. `0.25`, `1.5`, `24`; SPEC-001 §1.3 for validation and the UI control). The daemon maintains one schedule entry per enabled mailbox.
- Sub-day precision: intervals are compared in **seconds** (`now >= last_fetch + interval_hours × 3600`), never truncated to whole hours, so `0.25` means a real 15-minute cadence. The `status` command's `nextFetch` is derived the same way.
- Sub-hour retro windows are enforced by the fetcher, not by IMAP: IMAP `SINCE` is **date-only** (UTC day granularity), so it is computed as the date containing `now − retro_hours` and can only act as a coarse *upper bound*. The fetcher then applies an **exact cutoff** — a message whose `Date` header parses to a timestamp older than `now − retro_hours` is skipped (§2.3). Messages whose `Date` is unparseable or absent are kept (a missing date is not proof of age).
- A plain or scheduled multi-mailbox fetch cycle runs due mailbox cycles **concurrently up to a fixed bound** (`MAX_CONCURRENT_MAILBOX_CYCLES`, currently 4). Each mailbox keeps an independent task, its own connection, and its own per-mailbox index lock. A slow or stalled mailbox therefore cannot delay another already-due mailbox beyond that mailbox's own 10-minute deadline. Results are merged in configuration order so CLI output does not depend on completion order. The separate on-demand smart-fetch path remains sequential.
- One mailbox's failure (network, auth, IMAP error) is logged and skipped; it never aborts the cycle, cancels sibling tasks, or prevents the remaining mailboxes from being fetched. Per-mailbox exponential backoff applies independently and is governed by SPEC-014 §14.3.
- Messages inside one mailbox remain processed in fetch order. LLM summarization is async and cancellable so it cannot block a Tokio worker or outlive mailbox cancellation; short local conversation mutations remain synchronous under their existing per-file locks.
- Disabled mailboxes (`enabled: false`) are skipped entirely.
- Mailboxes the current build may not use (free build over quota — SPEC-009) are **not fetched**; they remain in the config untouched.
- If no mailbox is configured or enabled, fetch is a no-op with no errors.
- Schedule changes (interval/retro/enabled) take effect on the next cycle or immediately via `config set` / the GUI save (in-place per-mailbox reschedule).

### 2.3 Email Retrieval

Per mailbox, per fetch cycle:
1. Query IMAP for messages in that mailbox's retro window using IMAP `SINCE` search (coarse, day-granular upper bound), then apply the exact `now − fetchRetroHours` cutoff on the parsed `Date` header (§2.2).
2. Search and fetch by **UID** (`UID SEARCH` / `UID FETCH` or an equivalent stable-UID mechanism), not volatile sequence numbers. Deduplicate against already-fetched message-IDs, tracked in the **per-mailbox** index `data/fetch-index-<mailbox-id>.json`. Messages without a Message-Id fall back to UID dedup, guarded by the mailbox's `UIDVALIDITY` (captured from the `SELECT` response; a changed value resets the UID list).
   FETCH literal extraction (`BODY.PEEK[HEADER]` / selected MIME text part) is **byte-exact** against the raw response block and subject to SPEC-014 size limits.
3. Parse headers and select the body per **SPEC-016**: From, To, Cc, Bcc, Subject, Date, Message-ID, and the preferred MIME text part.
   Body cleaning converts HTML bodies to plain text (script/style blocks and
   tags removed, line structure kept at block boundaries) before quoting and
   entity/QP handling (`tracker::html_to_text`).

### 2.4 Importance Classification

Classification uses three signal layers, evaluated in order:

1. **Bulk-mail headers (deterministic, checked first).** The sender's own declarations map to categories as follows:
   - `List-Unsubscribe` (RFC 2369 / RFC 8058), or `Precedence: bulk` / `Precedence: junk` → `advertisement` (explicit automated/bulk intent — discard).
   - `List-Id`, or `Precedence: list` → `other` (a mailing list *may* be a discussion the user cares about; track as low-importance and let the second-stage classifier decide later).
   These take precedence over provider labels and keyword heuristics.
2. **Provider label metadata** (when available per `PROVIDER_FLAGS`): Gmail category labels as today.
3. **Keyword/domain heuristics** as the fallback.

| Category | Action |
|---|---|
| `important` | Track in conversation files |
| `advertisement` | Discard |
| `social` | Discard |
| `other` | Track, mark low-importance |

The classifier is a separate module so rules can be updated independently.

### 2.5 Conversation Grouping

Emails are grouped into conversations **within a single mailbox** (no cross-mailbox grouping). Routing is resolved in this order:

1. Provider `threadId` where supported (primary; gmail — currently unavailable: Gmail no longer serves `XGM THREADID`, so this signal is inert until a provider supplies it).
2. `In-Reply-To` / `References` headers (strong exact signal, evaluated before the subject because the subject may change mid-thread): the per-mailbox fetch index keeps a routing map `data/fetch-index-<mailbox-id>.json → conversation_of` from message-id (angle brackets stripped) to conversation file name. Every stored email contributes its own Message-ID and its full threading chain to this map. The direct parent (`In-Reply-To`, last value) is tried first, then the `References` chain root-first; the first id found in the map names the target conversation file. Routing hints are validated (32 lowercase hex chars + `.md`) so a corrupt index can never redirect writes outside `data/conversations/`.
3. Subject line similarity (fallback): the mailbox-salted subject-derived name from SPEC-003 §3.2 (`md5(shortened subject + "|" + mailboxId)`).

New emails append to the existing conversation file if found; otherwise a new file is created (SPEC-003 §3.4). A message with no parseable subject and no routing hint is **skipped** (unroutable guard, SPEC-003 §3.4) — it is never filed into a shared "Untitled" conversation. Conversations and mapping entries written before this feature keep their subject-derived naming — no migration (SPEC-003 §3.2).

## Acceptance Criteria

1. The fetcher runs one schedule entry per enabled mailbox at that mailbox's configured interval; fractional intervals are honoured (a `0.25` mailbox becomes due 15 minutes after its last fetch).
2. In a plain or scheduled multi-mailbox cycle, a slow or stalled mailbox cannot prevent another already-due mailbox from being fetched, while the number of concurrent mailbox cycles remains bounded.
3. Only emails within each mailbox's retro window are fetched per cycle, at sub-hour precision: a mailbox with `fetchRetroHours: 6` skips messages older than 6 hours even though IMAP `SINCE 08-Dec-2026` would have returned them.
4. Duplicate messages are skipped per mailbox (dedup via `data/fetch-index-<mailbox-id>.json`).
5. A failing mailbox (unreachable, bad credentials) is logged and skipped without affecting other mailboxes or crashing the loop.
6. Emails are classified into the four importance categories. Bulk-mail headers classify ahead of provider labels and keyword heuristics: `List-Unsubscribe` / `Precedence: bulk|junk` → `advertisement`; `List-Id` / `Precedence: list` → `other` (tracked, second-stage decisions apply).
7. Emails are grouped into conversations using provider thread ID (when supplied), `In-Reply-To`/`References` routing, and subject similarity — scoped to one mailbox. A reply whose subject changed still joins the conversation its threading headers point to.
8. `important` and `other` emails are routed to `data/conversations/` with mailbox-scoped file naming (SPEC-003 §3.2).
9. `advertisement` and `social` emails are discarded silently.
10. Fetch errors use exponential backoff, are logged, and do not crash the loop. Error text never contains credentials (SPEC-004).
11. Schedule changes from `config set` or the GUI take effect without a daemon restart.
12. HTML bodies are stored as plain text (no markup survives in conversation files).
