# SPEC-013: Real-Mailbox Regression Integration Tests

**Status:** ✅ · v0.1 · 2026-12-12
**Module:** `rust-app/tests/regression_imap.rs`
**Dependencies:** SPEC-002 (fetch cycle semantics), SPEC-004 (secrets never leave the process), SPEC-011 §11.4 (`lastSuccessFetch` as the cycle-success signal), SPEC-012 (provider registry)

## Intent

Give every logic update that touches mail setup or fetch logic a live, end-to-end gate: a regression integration suite that connects to **real** IMAP mailboxes, runs one fetch cycle per configured provider, and fails when a cycle does not complete. Fixture tests alone missed a production-breaking protocol bug (a NUL-padding short-read defect in `read_response` that hung `fetch run` against Lark while every mock/fixture stayed green), so the acceptance gate now requires this suite to pass in addition to the offline tests.

## Requirements

### §13.1 Suite behavior

1. The suite lives in `rust-app/tests/regression_imap.rs` and runs under `cargo test` (and therefore `make test` / `make all`) like any other integration test.
2. For each provider enabled via environment variables (§13.2), the suite performs **one real fetch cycle** (`fetcher::run_cycle_with`) against that provider's registered IMAP server, using a throwaway temp data dir that is removed afterwards. The real `data/` directory is never read or written by the suite.
3. **Pass criterion:** a cycle *returns successfully* — the fetcher completed the window and stamped `lastSuccessFetch` (SPEC-011 §11.4 semantics). New mail or no new mail both pass; per-message errors are surfaced for visibility but do not fail the gate. Connect/login/select/search failures and protocol stalls do fail it.
4. Each cycle is bounded by a 120 s timeout: a stalled read loop (the class of bug this suite exists for) must surface as a test failure, never a hung suite.
5. Providers whose env vars are absent are **skipped with a printed note**, so the suite stays green on machines without credentials — including the case where *no* provider is configured (all skipped, suite passes; the skip notes are the proof). On a machine where credentials are configured, a skip is not a pass (AGENTS.md Acceptance Gate #3).

### §13.2 Provider configuration (extensible)

1. Credentials come from environment variables with the pattern `MAIL_ASSISTANT_PRO_<SEGMENT>_EMAIL` and `MAIL_ASSISTANT_PRO_<SEGMENT>_APP_PASSWORD`. Both must be present and non-empty for a provider to be enabled.
2. The provider→segment mapping is a single table (`PROVIDERS`) in the test file. Enabling a new provider is **one table entry plus two env vars on the test machine** — no other code change. Current entries: `gmail` → `GMAIL`, `lark` → `LARK_MAIL` (the Lark segment deliberately does not derive from the provider id; the table is the single source of truth).
3. Adding providers to the app registry (SPEC-012) does **not** automatically enable them here: regression coverage is opt-in per provider, gated on credentials existing.

### §13.3 Security (SPEC-004)

1. Credentials are read from the environment, used in-process only, and never printed, logged, or written outside the throwaway temp data dir. Test output names providers and message counts only.
2. The suite never touches the machine's real `data/` config or conversation files.

## Acceptance Criteria

1. With `MAIL_ASSISTANT_PRO_GMAIL_*` and `MAIL_ASSISTANT_PRO_LARK_MAIL_*` set, `cargo test --test regression_imap` passes and prints one `ok` line per provider (fetched counts may be zero).
2. Without any credential env vars, the suite still passes, printing a skip note per provider.
3. Re-introducing the `read_response` NUL-padding defect makes the suite fail. Verified both ways: the dedicated unit regression test (`backend::imap::tests::read_response_completes_on_split_reads`) fails on the defective code, and the live cycle was observed to stall past the point where the defective build hung (>90 s, server-drop error) — the 120 s timeout / `lastSuccessFetch` assertion turns exactly that into a failure.
4. No credential material appears in suite output, temp files after cleanup, or the repo.
