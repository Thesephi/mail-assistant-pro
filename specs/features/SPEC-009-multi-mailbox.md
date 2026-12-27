# SPEC-009: Multi-Mailbox Quota (paid)

**Status:** `[WIP]` · v0.6 · 2026-12-27
**Module:** `rust-app/` (config I/O, CLI, UI gating)
**Dependencies:** SPEC-001 (configuration), SPEC-002 (fetcher), SPEC-006 (CLI contract), SPEC-008 (tiered build profiles), SPEC-018 (paid features submodule)

## Intent

Gate the *number* of usable mailboxes behind the paid plan. The multi-mailbox data model, views, and CLI surface exist **identically in both binaries** (SPEC-001); the only tier difference is the quota: a free binary may **use exactly one mailbox**, a paid binary has **no quota**. This keeps the architecture uniform and avoids any config-schema divergence between tiers. Tier mechanics (gating contract, UI treatment, manifest) follow SPEC-008; policy supply follows the private paid workspace and public hook seam in SPEC-018.

## Requirements

### 9.1 Quota

- **Free binary:** at most **1** usable mailbox. The first mailbox in `data/config.json` order is the usable one; any additional mailboxes (e.g. written by a paid binary) remain in the config but are marked `gated` and are never fetched (SPEC-002 §2.2), edited, or removed by the free binary.
- **Paid binary:** no quota; all configured mailboxes are usable.
- The quota is enforced at every **mutation point** (GUI save, `mailbox add/edit/remove` CLI). The daemon only reads config, so it needs no enforcement beyond skipping gated mailboxes.
- No upgrade/downgrade support is specified: users download one tier. A free binary dropped into a folder configured by a paid binary simply leaves the extra mailboxes inaccessible (read-only, marked `gated`); it never deletes or rewrites them.
- The quota is a compile-time per-binary wiring decision: SPEC-018 §18.3 fixes it by hook registration in the entry binary before dispatch. It is never runtime-detected; there is no license check, policy override, or config-driven tier change. The *enforcement* remains public (SPEC-018 §18.10.2), and the paid policy lives in `mas-paid`.
- During migration, `mailbox_quota()` and `mailbox_is_gated()` become runtime reads of the registered policy and lose `const fn` status (SPEC-018 §18.10.7); behavior is unchanged, and every const-context caller must be audited.

### 9.2 CLI Surface

The `mailbox` subcommand tree exists in **both** entry binaries with identical `--help` output (SPEC-008 §8.4, SPEC-018 §18.3):

| Command | Free binary | Paid binary |
|---|---|---|
| `mailbox list` | lists all mailboxes; over-quota ones marked `"gated": true` | lists all, none gated |
| `mailbox test <id>` | **allowed for any mailbox**, including gated ones (connectivity diagnostic only; no state change) | allowed for any |
| `mailbox add` | succeeds only while count < 1; otherwise `paid_plan_required`. `--provider` is optional; the provider is inferred from the email domain per SPEC-012 §12.5 (omitted + undetectable → `unsupported_provider`) | same |
| `mailbox edit <id>` | allowed only for the usable mailbox (#1); any gated mailbox → `paid_plan_required`. `--email` changes re-run provider detection per SPEC-012 §12.4; optional `--provider` (SPEC-012 §12.5) moves a mailbox between providers (custom-domain case); gated mailboxes never re-detect | allowed for any |
| `mailbox remove <id>` | allowed only for the usable mailbox; any gated mailbox → `paid_plan_required` | allowed for any |

- Gated violations return the standard JSON error (SPEC-006 §6.4 / SPEC-008 §8.4):

```json
{"error": "paid_plan_required", "message": "Only 1 mailbox is available in the free plan."}
```

with a non-zero exit code and **no partial mutation** of `data/config.json`.
- `mailbox test <id>` behavior: open a TLS connection to the mailbox's provider, authenticate with the stored app password, `SELECT INBOX` (or `LIST` if INBOX is renamed), close. No fetching, no tracking, no config writes. Output on success: `{"mailbox": "<id>", "email": "<email>", "status": "ok", "latencyMs": <int>}`. On failure: `{"mailbox": "<id>", "status": "error", "error": "<code>", "message": "..."}` with a non-zero exit, where `<code>` ∈ `imap_auth_failed | imap_unreachable | mailbox_not_found`. Error text never contains the password or raw server auth payloads (SPEC-004).
- `mailbox add` generates the mailbox `id` per SPEC-001 §1.4 and appends to the mailboxes array. Its app-password input follows SPEC-006 §6.3: prefer `--app-password-stdin`; the legacy `--app-password <P>` flag is deprecated for one release cycle and prints a warning.
- `mailbox edit` follows the same secret-input contract: prefer `--app-password-stdin`; legacy `--app-password <P>` is deprecated and warns.
- Provider resolution (SPEC-012 §12.2/§12.5) runs **after** the quota check and **before** any mutation: quota (`paid_plan_required`) → required args → provider resolution (`unsupported_provider` / `provider_mismatch`) → mutation. No partial mutation on any failure.
- `config get` continues to redact all `appPassword` values regardless of gating.

### 9.3 UI Gating

- **Free binary:** the Add mailbox button in the Mailbox Management view (SPEC-001 §1.2) is **disabled with the standard tooltip** "Only available in the paid plan" (SPEC-008 §8.9) once one mailbox exists; the Remove/Configure actions on gated mailboxes are disabled with the same tooltip. Gated mailboxes remain visible with a `gated` marker.
- **Paid binary:** all actions enabled; no quota UI.
- The provider drop-down appears in the add form in **both** entry binaries.

### 9.4 Tier Manifest

On implementation (SPEC-008 §8.1/§8.10 and SPEC-018 §18.3/§18.10):

- Keep `[features.multi-mailbox]` in `rust-app/tiers.toml`: `tier = "paid"`, `depends = ["config", "fetch"]`. The corresponding public cargo feature is a declaration-only marker (SPEC-018 §18.4); its implementation/policy lives in the private paid workspace.
- Keep `Cargo.toml` `[features]` in sync per the build validator.

### 9.5 Status Reporting

`status` (CLI) gains a `mailboxes` array: `{id, email, provider, enabled, gated, lastFetch, lastError?}` per mailbox. `gated` is true in free binaries for over-quota mailboxes, false otherwise. No secrets in the payload (SPEC-004).

## Acceptance Criteria

1. Free binary: `mailbox add` succeeds for the first mailbox and returns `paid_plan_required` (non-zero exit, config unchanged) for a second.
2. Free binary: `mailbox edit`/`mailbox remove` on a gated mailbox return `paid_plan_required`; on mailbox #1 they succeed.
3. Free binary: `mailbox list` shows gated mailboxes with `"gated": true`; `mailbox test` succeeds or fails with a classified error code for gated mailboxes alike, never leaking secrets.
4. Paid binary: all `mailbox` commands operate on any mailbox; `status` reports every mailbox with `gated: false`.
5. Free binary UI: Add mailbox disabled with the standard tooltip when one mailbox exists; gated rows visible, actions disabled. Paid binary UI: no gating.
6. `tiers.toml` declares `multi-mailbox` as paid with `depends = ["config", "fetch"]`; the feature is declaration-only, no public source or test makes a quota/tier decision from it, and `make all` passes.
7. `--help` output for the `mailbox` tree is byte-identical between the free and paid entry binaries (SPEC-008 §8.4).
8. Snapshots for Mailbox Management (empty, one mailbox, one + gated, add-form) captured in both tiers × both themes; user has approved all diffs (SPEC-008 §8.7).
9. Migration from public feature-based quota policy to entry-binary hook registration does not change any established SPEC-009 payload, help output, UI action, or screenshot; paid-tier baseline screenshots remain byte-for-byte identical (SPEC-018 §18.7, §18.10).
10. `mailbox_quota()`/`mailbox_is_gated()` are runtime policy reads (non-const), all formerly const-context callers have been audited and adjusted, and observed free/paid behavior is unchanged (SPEC-018 §18.10.7).
