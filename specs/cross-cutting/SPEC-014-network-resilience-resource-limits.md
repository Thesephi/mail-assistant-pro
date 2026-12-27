# SPEC-014: Network Resilience & Resource Limits

**Status:** `[WIP]` · v0.2 · 2026-12-26
**Module:** `rust-app/` (IMAP client, fetcher, LLM client, daemon)
**Dependencies:** SPEC-002 (Mail Fetcher), SPEC-004 (Security), SPEC-005 (Conversation Summary)

## Intent

Bound the time, memory, and retry behavior of every remote operation so a stalled, broken, or hostile IMAP/LLM peer cannot hang the GUI, daemon, or fetch cycle. This spec supersedes informal timeout/retry expectations in SPEC-002 and SPEC-005 and adds enforceable limits to SPEC-004.

## Requirements

### 14.1 Deadlines

Every network operation must have a finite deadline. The defaults below are normative named constants; implementations may expose them for tests but must not silently substitute different values:

| Operation | Default limit / deadline |
|---|---:|
| IMAP TCP connect | 15 s |
| IMAP TLS handshake | 15 s |
| IMAP greeting | 15 s |
| Single IMAP command/response | 60 s |
| Whole per-mailbox fetch cycle | 10 min |
| LLM request (each attempt) | 60 s |
| Whole LLM retry sequence | 150 s |
| Concurrent mailbox cycles per fetch cycle | 4 |

A deadline expiry is a classified mailbox-level or LLM-level error. It must not panic, block the UI thread, or leave a connection/task running after cancellation.

Concurrent plain and scheduled mailbox cycles are bounded by the fixed limit above. A slow mailbox must not cause unbounded active-cycle growth: later due mailboxes wait for a permit rather than running without limit. IMAP, TLS, and LLM network I/O remain on the async Tokio runtime so the per-mailbox deadline and daemon cancellation can interrupt them. Any future blocking local work must run on the blocking pool rather than a Tokio worker thread.

### 14.2 Size Limits

Remote inputs must be bounded before parsing or persistence:

- IMAP untagged response lines: max 1 MiB.
- IMAP FETCH literal payload: max 32 MiB.
- IMAP aggregate response for one command: max 64 MiB.
- LLM request body: max 8 MiB; conversations exceeding this are summarized from a bounded prefix with an explicit truncation marker.
- LLM response body: max 4 MiB; larger responses fail and fall back to the heuristic summarizer.
- Stored cleaned email body: max 1 MiB per email entry; excess is truncated with a visible marker.

Limits must be enforced while reading, not after a full allocation has already occurred.

### 14.3 Retry & Backoff

- IMAP mailbox-level failures use per-mailbox exponential backoff.
- Backoff starts at 5 minutes, doubles on consecutive mailbox-level failures, and caps at 24 hours.
- The next attempt for a mailbox is the later of its configured interval and its current backoff delay.
- A successful mailbox cycle resets that mailbox's backoff state.
- LLM 429 retries remain one retry after 5 seconds (SPEC-005 §5.5); all other LLM failures fall back immediately to heuristics. The whole-sequence deadline (150 s) includes the first attempt, the 5 s wait, and the second attempt; the sequence deadline takes precedence over the per-attempt deadline if the two disagree.
- Backoff state is in memory for the daemon run; a restart resets backoff to its baseline even when a persisted `last_fetch` is recent. It must never be persisted as a new config field.
- The whole per-mailbox fetch-cycle deadline also applies to SPEC-011 smart fetch. An arbitrarily widened retro window that cannot complete within 10 minutes fails with a classified deadline error; it does not silently extend the cap.

### 14.4 Cancellation

- GUI quit and daemon stop must cancel in-flight fetch work and release network resources within 5 seconds where possible.
- A cancelled cycle must not mark messages as seen unless they were actually persisted.
- Detached GUI fetch threads must not outlive the process.

### 14.5 Error Classification

Remote errors crossing the IMAP or LLM boundary must be mapped to stable, credential-free categories before they enter CLI JSON, GUI state, logs, or fetch-index files. The mapping to SPEC-006 §6.4 stable codes is:

| SPEC-014 category | SPEC-006 stable code |
|---|---|
| IMAP connect/TLS/greeting/command deadline or size limit | `backend_error` |
| IMAP authentication rejected | `backend_error` |
| LLM timeout, size limit, or invalid response | `backend_error` |
| Daemon lifecycle/platform failure | `backend_error` |

Raw server text may be retained only in a local diagnostic log if that log is explicitly documented and cannot contain secrets; by default it is not retained.

### 14.6 TLS

All IMAP and LLM traffic remains TLS-only (SPEC-004 §4.5). A configured LLM base URL using a non-HTTPS scheme is rejected before any request is sent.

LLM clients do not follow redirects. A 3xx response is treated as a failed attempt and falls back to the heuristic summary, so an HTTPS endpoint cannot redirect the request to plaintext or another origin.

## Acceptance Criteria

1. A non-responsive IMAP server cannot cause an unbounded hang: connect, handshake, command, and per-mailbox deadlines all fire and produce classified errors.
2. A server that sends oversized lines, literals, or aggregate responses is disconnected with a classified error before memory exhaustion.
3. A hostile LLM endpoint cannot cause an unbounded response allocation; oversized responses fall back to heuristics.
4. Consecutive mailbox failures observe the specified exponential backoff and cap; a success resets backoff.
5. Quitting the GUI or stopping the daemon cancels fetch work and does not leave detached work running.
6. In a plain or scheduled multi-mailbox cycle, a slow mailbox cannot cause unbounded concurrent mailbox tasks, and LLM processing does not prevent another mailbox cycle from making progress or being cancelled.
7. A cancelled or failed message is not recorded as seen unless it was persisted.
8. No CLI, GUI, log, or index error contains credentials or raw secret material.
9. A non-HTTPS LLM base URL is rejected before network use.
