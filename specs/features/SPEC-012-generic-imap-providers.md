# SPEC-012: Generic IMAP Provider Type (Multi-Provider Registry v1)

**Status:** `[WIP]` · v0.6 · 2026-12-26
**Module:** `rust-app/` (`backend/provider.rs`, `backend/config.rs`, `cli/`, `state.rs`, `ui/config_view.rs`, `ui/mailbox_view.rs`, `ui/deep_link.rs`, `ui/mod.rs` (`StateName`), `screenshot.rs`, `i18n.rs`)
**Dependencies:** SPEC-001 (configuration), SPEC-002 (fetcher/provider registry), SPEC-004 (security), SPEC-006 (§6.4 stable error codes, §6.13 deep-link config), SPEC-008 (§8.4 help parity, §8.7 snapshots), SPEC-009 (multi-mailbox)

## Intent

Generalize the single-provider (`gmail`) registry into a **generic IMAP provider type**: a compile-time
umbrella over every email provider that follows the same connection pattern — IMAP over TLS, authenticating
with the email address plus an app-specific password (no OAuth, no vendor SDK). When the user enters an email
address, the app runs a domain heuristic: an obvious IMAP-enabled provider is auto-selected and the flow
proceeds exactly as today; an unrecognized address prompts the user to name the provider via the drop-down;
a known non-IMAP provider (or an address we cannot resolve at all) produces the **"currently unsupported
provider"** message. Gmail remains the reference provider; Lark Mail, Feishu, iCloud, Yahoo, Fastmail,
Zoho and GMX/Mail.com join the registry (Appendix A).

## Requirements

### 12.1 Provider Registry (extends SPEC-002 §2.1)

- `ProviderSpec` (`rust-app/src/backend/provider.rs`) gains two fields:
  - `label: &'static str` — human-readable display name used by the GUI drop-down and the Config view
    (proper noun; **not** translated). **Labels are unique** across the registry (the drop-down renders
    labels; two identical labels would be indistinguishable).
  - `domains: &'static [&'static str]` — email domains whose addresses identify this provider (§12.2).
- New accessor `pub fn registry() -> &'static [ProviderSpec]` returning the table. **Table order is the
  drop-down order and message order** (deterministic snapshots). Detection (§12.2) scans `registry()`.
  `supported_providers()` stays as a thin wrapper over ids (back-compat), but the GUI uses `registry()`.
- The v1 registry contains exactly these providers (all hosts banner-verified 2026-12-12, Appendix A):

| id | label | host | port | auth | flags (thread/labels/move/id) | domains |
|---|---|---|---|---|---|---|
| `gmail` | Gmail | imap.gmail.com | 993 | AppPassword | true / true / false / false | gmail.com, googlemail.com |
| `lark` | Lark Mail | imap.larksuite.com | 993 | AppPassword | false ×4 | larkoffice.com, larksuite.com |
| `feishu` | Feishu Mail | imap.feishu.cn | 993 | AppPassword | false ×4 | feishu.cn |
| `icloud` | iCloud Mail | imap.mail.me.com | 993 | AppPassword | false ×4 | icloud.com, me.com, mac.com |
| `yahoo` | Yahoo Mail | imap.mail.yahoo.com | 993 | AppPassword | false ×4 | yahoo.com, yahoo.co.uk, yahoo.de, yahoo.fr, yahoo.ca, yahoo.com.au, ymail.com, rocketmail.com |
| `fastmail` | Fastmail | imap.fastmail.com | 993 | AppPassword | false ×4 | fastmail.com |
| `zoho` | Zoho Mail | imap.zoho.com | 993 | AppPassword | false ×4 | zoho.com |
| `gmxcom` | GMX (gmx.com) | imap.gmx.com | 993 | AppPassword | false ×4 | gmx.com |
| `gmxnet` | GMX (gmx.net) | imap.gmx.net | 993 | AppPassword | false ×4 | gmx.net, gmx.de |
| `mailcom` | Mail.com | imap.mail.com | 993 | AppPassword | false ×4 | mail.com |

- Every entry is `TlsMode::Required` + `AuthKind::AppPassword` — the umbrella invariant. Gmail's existing
  flags are unchanged. GMX advertises `THREAD=ORDEREDSUBJECT`, several advertise `XLIST`, but the fetcher
  consumes neither yet, so those flags stay `false` (a flag is true only when the fetcher actually uses the
  signal, SPEC-002 §2.1/§2.5).
- **Known-unsupported map** (detection only — never a registry entry, never connectable):

| domain(s) | reason |
|---|---|
| outlook.com, hotmail.com, live.com | Microsoft ended basic-auth (app-password) IMAP for personal accounts |
| proton.me, protonmail.com, pm.me | Proton Mail IMAP requires the Proton Bridge local proxy |

- The registry stays compile-time and fetcher-agnostic: adding a provider later is one `ProviderSpec`
  constant in `registry()` — the drop-down and detection pick it up automatically — zero fetcher-loop
  changes (repo AGENTS.md, Multi-Provider rules).

### 12.2 Domain Detection Heuristic

New function in `provider.rs`:

```rust
pub enum DomainMatch {
    Supported(&'static ProviderSpec),
    KnownUnsupported(&'static str), // canonical lowercase domain from the map
    Unknown,
}
pub fn detect_provider(email: &str) -> DomainMatch;
```

- Normalization: trim the address; take the part after the **last** `@`; strip **one** trailing `.`;
  lowercase it. `KnownUnsupported` carries the canonical static map entry, not the user's casing, so
  messages are stable.
No `@`, empty domain, or empty address → `Unknown` at this level (`resolve_provider` maps it to `InvalidEmail`, §12.2 evaluation order).
- Matching is **exact, case-insensitive domain equality** against every registry entry's `domains` list —
  no subdomain/wildcard matching (`mail.yahoo.com` does **not** match `yahoo`). The local part is
  irrelevant: plus-addressing (`user+tag@GMAIL.COM`) still detects `gmail`.
- A domain in the known-unsupported map → `KnownUnsupported(domain)`. Otherwise `Unknown`.
- `detect_provider` is pure and side-effect-free: no DNS, no network, no MX lookups. Detection is a
  compile-time table lookup only (SPEC-004: the app's outbound network surface stays IMAP + optional LLM).

**Shared resolution API** — one function used by the CLI, the GUI, and the deep-link path so all surfaces
agree:

```rust
pub fn resolve_provider(
    email: &str,
    explicit: Option<&str>,
) -> Result<&'static ProviderSpec, ProviderError>;

pub enum ProviderError {
    /// Address has no `@` or an empty domain. Checked BEFORE any table lookup.
    InvalidEmail { input: String },
    /// Known-unsupported domain (`domain` = canonical lowercase map entry), or
    /// no explicit provider and detection returned Unknown (`domain` = the
    /// user's normalized domain, which may be any string).
    Unsupported { domain: String },
    /// Explicit provider contradicts the detected one (incl. cross-brand pairs
    /// such as `u@feishu.cn --provider lark` — rejected by the 1:1 domain rule).
    /// `domain` is the canonical matched registry domain (stable message text,
    /// like `KnownUnsupported`), not the user's raw input.
    Mismatch { domain: String, given: String },
    /// Explicit id is not a registry entry.
    UnknownProviderId { id: String },
}
```

**Evaluation order (binding):** normalize → no `@` / empty domain ⇒ `InvalidEmail` (before any lookup) →
explicit id not in registry ⇒ `UnknownProviderId` → detection: `Supported` (same id ⇒ ok, different ⇒
`Mismatch`); `KnownUnsupported` ⇒ `Unsupported`; `Unknown` with `explicit = Some(_)` ⇒ the explicit
provider (custom-domain escape hatch, e.g. Fastmail); `Unknown` with `explicit = None` ⇒
`Unsupported`.

### 12.3 Add-Mailbox Flow (GUI — extends SPEC-001 §1.2/§1.3)

New `AppState` fields (detection logic lives in `AppState` helpers so the ACs are unit-testable without
egui): `mb_form_provider: Option<String>` (`None` = unselected), `mb_form_provider_auto: bool`,
`mb_form_error: Option<String>` (inline add-form error, rendered above Add).

- The drop-down lists every registry provider by `label` in `registry()` order, opening **unselected** with
  the placeholder "Detect from email…" (`provider.detect_placeholder`; the old hardcoded `gmail` default is
  gone).
- **Auto-detect on email edit** — every change to the email field runs `detect_provider`:
  - `Supported` → select that provider, `auto = true` (detection wins over a prior manual pick when the
    domain is decisive).
  - `KnownUnsupported` → clear any selection (auto or manual — nothing can match a known-unsupported
    domain); set `mb_form_error` = "Currently unsupported provider: {domain}" (`provider.unsupported`,
    single-`{}` placeholder substituted in the view like `status_text` does); Add stays blocked until the
    email changes.
  - `Unknown` → preserve a manual selection; clear only an auto-selected one; show the hint
    "Select your provider" (`provider.select_hint`) next to the drop-down.
- Any explicit user pick in the drop-down sets `auto = false`.
- The **Add button renders disabled** while `mb_form_error` is set (the inline error and the disabled button are two views of the same state — the `AddFormUnsupported` snapshot shows both).
- **Add validation** — without a selected provider (the `Unknown` case where the user never picked one),
  Add fails with the inline "Currently unsupported provider" message. With a selection, `resolve_provider`
  runs (mismatch → inline `provider.mismatch` error, e.g. `u@gmail.com` + "Yahoo Mail"), otherwise the flow
  proceeds exactly as today (credentials, schedule, quota gate unchanged).
- **Config view — the "Mailbox type" row is an editable drop-down** over `registry()` (replacing the
  read-only button), rendered from `cfg_provider` (§12.9) with `provider.unsupported_mailbox` shown for
  `""`/unknown ids. An untouched stored value is **never** treated as an explicit override: Save calls
  `resolve_provider(new_email, cfg_provider_touched.then_some(cfg_provider))`. A `provider: ""` mailbox
  cannot be saved until the user picks a provider (the drop-down shows "Unsupported" until then).

### 12.4 Email-Change Re-detection (GUI Config view, CLI, deep links)

**Placeholder mailboxes.** `ImapMailboxConfig::new(provider_id, email, app_password)` (§12.6);
placeholders created by `config set` or the deep-link email path on a fresh config use
`provider: ""`. A mailbox is **unconfigured** iff `email.is_empty() || provider.is_empty()`.
`provider_supported("")` stays `false`; the Config view renders `""` as "Unsupported" and requires a
selection before Save (§12.3). Persisted unconfigured mailboxes (e.g. the `config --field app-password`
deep-link path (`update_app_password`), or `config set --email "" --app-password-stdin`, legitimately store
`provider: ""` + empty email) are
skipped by the fetcher via the existing empty-email guard — no `unsupported provider ''` error spam.

Any path that changes a mailbox's email address (`config set --email`, `mailbox edit --email`, the
deep-link email view (`config --field email` → `update_email`), and the GUI Config-view save) re-runs
`resolve_provider` on the **new** address:

- `Supported` → the mailbox's `provider` switches to the detected id (the fetch host follows the registry
  on the next cycle). The stored app password is **kept** (blank preserves it, SPEC-006 §6.4); the next
  fetch / `mailbox test` then reports `imap_auth_failed` until a matching app password is entered — never
  a silent leak, auth simply fails.
- `KnownUnsupported` → the change is **rejected** with "Currently unsupported provider: {domain}"; no part
  of the config is written (no partial mutation). Detection runs **before** any in-memory mutation.
- `Unknown`:
  - Existing mailbox with a set provider → the mailbox keeps its provider (custom domain explicitly bound
    to a provider such as Fastmail).
  - Unconfigured mailbox (provider `""`) and no explicit provider from the caller → **rejected**; for the
    CLI `config set` case `config.json` is **not created** (exit before first save).
- The deep-link email view (`config --field email`) routes through `update_email`, which now applies the
  same rules; on rejection the deep-link view stays open and shows the inline error.
- **Email-change data consequences:** the mailbox `id` is immutable (SPEC-001 §1.4), including after a
  transition through an empty/unconfigured address. Changing email leaves existing conversation filenames and
  `fetch-index-<id>.json` paths untouched, but the index's dedup state and `lastSuccessFetch` are reset on the
  save that confirms the new identity so the new address is not suppressed by old-address dedup history.
  Subject-derived conversation naming remains mailbox-scoped, so a later same-subject message may still append
  to an existing conversation under the same mailbox id; exact thread routing is cleared. No file migration is
  performed.
- **Scope note:** same-email duplicates remain unguarded (pre-existing; `mailbox_id` is the hash of the
  lowercased email and two entries could always collide via `mailbox add` / `config set`). Out of scope
  for SPEC-012; a follow-up spec should add the guard.

### 12.5 CLI Changes (extends SPEC-009 §9.2)

Check ordering on every mutating command: **quota** (`paid_plan_required`, SPEC-009 §9.1) → required args →
**provider resolution** → mutation. Re-detection never runs for gated mailboxes.

- `mailbox add --email <E> [--app-password-stdin] [--provider <id>]` — `--provider` becomes optional; app-password input follows SPEC-006 §6.3 (stdin preferred; legacy `--app-password <P>` deprecated with warning for one release)
  (loses `default_value = "gmail"`; the doc comment no longer says "only gmail today"):
  - Omitted → `resolve_provider(email, None)`: `Supported` proceeds; `Unsupported` → fail code
    `unsupported_provider`, message "Currently unsupported provider: <domain>".
  - Explicit → §12.2 rules: `UnknownProviderId` → fail code `unsupported_provider`, message
    "unsupported provider '<id>'" (same text as today); `Mismatch` → fail code `provider_mismatch`,
    message "email domain '<domain>' belongs to '<detected id>'; --provider '<given>' conflicts".
  - `InvalidEmail` → fail code `backend_error`, message "not a valid email address: <input>" (matches the
    existing "email and app-password are required" family).
  - The failure message additionally lists the supported provider ids (from `registry()` order).
- `config set --email <E> [--provider <id>]` — gains the same optional `--provider` flag and resolution
  rules; without it, detection decides (§12.4). New mailbox on a fresh install with `Unknown` and no
  `--provider` → `unsupported_provider`, exit 1, **`config.json` not created**.
- `mailbox edit <id> [--email <E>] [--app-password-stdin] [--interval H] [--retro H] [--enabled BOOL] [--provider <id>]` — `id` stays positional; `--provider` is the new flag, optional. App-password input follows SPEC-006 §6.3 (stdin preferred; legacy `--app-password <P>` deprecated with warning for one release). When `--email` or `--provider` is given,
  `resolve_provider(new_email_or_current, explicit)` runs with the same rules as add (this is how an agent
  moves a custom-domain mailbox between providers, e.g. Fastmail → Zoho, without changing the email).
  `Mismatch`/`Unsupported` → fail, no mutation. No `--email`/`--provider` → unchanged behavior.
- **New stable error codes** (registered in SPEC-006 §6.4 with a version bump): `unsupported_provider`,
  `provider_mismatch`. JSON-on-stderr contract unchanged (SPEC-006 §6.4), including the `hint` field:
  `unsupported_provider` → "pass --provider <id> or use an email from a supported provider";
  `provider_mismatch` → "use the provider that matches the email domain". Codes are asserted, never
  messages alone; never credential material (SPEC-004).
- `mailbox test` needs no change — it already dispatches through `provider_spec(&mb.provider)`, which now
  resolves the whole registry.
- `--help` output stays identical across build profiles (SPEC-008 §8.4); the text itself changes for the
  commands above.

### 12.6 Config Model

- `GmailMailboxConfig` is renamed **`ImapMailboxConfig`** (the shape is now the generic IMAP umbrella);
  `new_gmail(email, pw)` becomes `new(provider_id, email, pw)`. `provider: ""` is the §12.4 placeholder.
  The **JSON shape is unchanged** — `provider` already exists on every mailbox — so no migration and no
  config-file diff (SPEC-001 §1.1/§1.4 "no migration" rules hold).
- The serde flat shape stays: all v1 providers share `email` + `appPassword`; a tagged union is still
  deferred until a provider needs different fields (repo AGENTS.md, Multi-Provider rules).
- The Multi-Provider section of repo `AGENTS.md` is updated to describe the generic IMAP umbrella and the
  add-a-provider procedure (§12.1 bullets), and its stale sentence "Name provider-specific config types
  after their provider (e.g. `GmailMailboxConfig`)" is removed.

### 12.7 i18n

- New keys (all three locales — `Locale::ALL` = vi/en/de): `provider.unsupported`
  ("Currently unsupported provider: {}"), `provider.select_hint` ("Select your provider"),
  `provider.detect_placeholder` ("Detect from email…"), `provider.mismatch` ("Email domain '{}' belongs
  to {}; the selected provider conflicts"), `provider.unsupported_mailbox` ("Unsupported"),
  `config.email_address` ("Email address").
- `translate` does no interpolation: `{}` placeholders are substituted in the view — one placeholder via
  single-`{}` `replacen` (like `status_text`); `provider.mismatch` has two, substituted **in order** (same
  manual pattern as `config.last_fetch`). A **parity test** in the style of
  `tray_keys_exist_in_all_catalogs` asserts every new key exists in all three catalogs, and value-level
  assertions (§AC #11) catch stale "Gmail" wording that key-presence alone would miss.
- Provider `label`s are proper nouns and are never translated.
- Gmail-specific strings are generalized (their resulting snapshot diffs are listed in §12.8):
  `config.gmail_address` is replaced by `config.email_address` in both the Add form and the Config view;
  `config.subtitle` and `config.first_time_hint` lose the "Gmail" wording; `config.password_hint` becomes
  provider-neutral ("Generate an app password in your provider's account settings");
  `config.mailbox_type_value` is deleted (the Config view renders the provider `label`, or
  `provider.unsupported_mailbox` for unknown/empty ids).

### 12.8 Visual Snapshots (extends SPEC-001 §1.3, SPEC-008 §8.7)

New `StateName` variants in `ui/mod.rs` + `screenshot.rs`, with `Makefile` `screenshots` entries in both
tiers (the Makefile's state list and its PNG-count comment are updated alongside). Fixtures populate state
**only through production helpers** (e.g. `AddFormDetected` must obtain its selection by calling the
`AppState` detection helper on the seeded email — a hard-coded selection would pass the snapshot without
proving the heuristic). Exact paths (named per SPEC-008 §8.7):

| state | view | file |
|---|---|---|
| `AddFormDetected` | Mailboxes | `screenshots/<tier>/<theme>/SPEC-012-add-form-detected-<theme>.png` |
| `AddFormUnknown` | Mailboxes | `screenshots/<tier>/<theme>/SPEC-012-add-form-unknown-<theme>.png` |
| `AddFormUnsupported` | Mailboxes | `screenshots/<tier>/<theme>/SPEC-012-add-form-unsupported-<theme>.png` |
| `ConfigProviderLark` | Config | `screenshots/<tier>/<theme>/SPEC-012-config-provider-lark-<theme>.png` |

- `AddFormDetected`: seeded email `second@gmail.com`, drop-down auto-selected "Gmail" via detection.
- `AddFormUnknown`: seeded email `someone@mycompany.com`, drop-down unselected + "Select your provider" hint.
- `AddFormUnsupported`: seeded email `someone@outlook.com`, inline "Currently unsupported provider:
  outlook.com", Add disabled.
- `ConfigProviderLark`: Config view of a stored `lark` mailbox; needs `cfg_provider` (§12.9) seeded with
  `"lark"` by `fill_form()`, Mailbox type row shows "Lark Mail".
- Existing `AddForm`/`Config` baselines change by design (drop-down default, `config.email_address` label,
  provider-label row, generalized hints) — the diffs are intentional and presented for approval under the
  zero-diff gate.

### 12.9 State Seams for Screenshots

`AppState` gains `cfg_provider: String` and `cfg_provider_touched: bool` (both populated in
`load_config_form()` from the stored mailbox; seeded by `fill_form()` for screenshot states; `touched`
starts `false` and flips on any user pick in the Config-view drop-down). The Config view renders
`provider_spec(&cfg_provider).map_or(tr("provider.unsupported_mailbox"), |s| s.label)` — the view never
reads `data/config.json` directly, so `--screenshot` output is machine-independent (screenshot.rs seeds
in-memory rows only).

## Acceptance Criteria

1. `registry()` contains exactly the ten entries of §12.1; each has port 993, `TlsMode::Required`,
   `AuthKind::AppPassword`, a **unique** `label`, and a non-empty `domains` list; Gmail's flags are
   unchanged from SPEC-002 §2.1; `registry()` order is stable (drop-down and message determinism).
2. `detect_provider` unit tests pass: `user@gmail.com` / `user+tag@GMAIL.COM` / `user@googlemail.com` →
   gmail; `@icloud.com`/`@me.com`/`@mac.com` → icloud; `@yahoo.co.uk`/`@ymail.com` → yahoo;
   `@larkoffice.com`/`@larksuite.com` → lark; `@feishu.cn` → feishu; `@zoho.com` → zoho;
   `@fastmail.com` → fastmail; `@gmx.com` → gmxcom; `@gmx.de`/`@gmx.net` → gmxnet; `@mail.com` → mailcom;
   `user@gmail.com.` (one trailing dot) → gmail; `@outlook.com`/`@hotmail.com`/`@proton.me` →
   KnownUnsupported (canonical lowercase); `@aol.com`, `@mycompany.com`, `not-an-email`, `` → Unknown.
3. `resolve_provider` unit tests pass, covering the §12.2 evaluation order: empty/`@`-less input →
   `InvalidEmail` (before any lookup, even with an explicit id); explicit id not in registry →
   `UnknownProviderId`; omitted + `Supported` → that provider; omitted + `KnownUnsupported`/`Unknown` →
   `Unsupported` (carrying the canonical / user domain respectively); explicit + `Supported` same id → ok;
   explicit + `Supported` different id → `Mismatch{domain, given}` (incl. cross-brand `u@feishu.cn
   --provider lark`); explicit + `Unknown` → the explicit provider (custom domain).
4. GUI add form (AppState helper unit tests): typing `user@gmail.com` auto-selects "Gmail" with no
   drop-down interaction (`auto = true`); typing an outlook.com address clears any selection, sets the
   inline unsupported error, and blocks Add; typing an unknown domain shows the select-provider hint, a
   prior **manual** selection survives, a prior **auto** selection is cleared; Add without a selection
   fails with the unsupported message; a supported domain paired with a conflicting manual selection shows
   `provider.mismatch`.
5. GUI Config view: changing a stored yahoo mailbox's email to a gmail address switches its provider to
   `gmail` on save (untouched stored value is not an explicit override); changing it to an outlook.com
   address is rejected with the unsupported message and writes nothing (no partial mutation, detection
   before mutation); picking "Fastmail" for a `@mycompany.com` mailbox and saving persists `fastmail`;
   picking a provider that conflicts with the stored domain shows the inline `provider.mismatch` error and
   blocks save; the Mailbox type row shows the provider label (and "Unsupported" for unknown/empty ids)
   via `cfg_provider`.
6. CLI (flag syntax, JSON **codes** asserted): `mailbox add --email u@icloud.com --app-password-stdin`
   (no `--provider`) succeeds storing `provider: "icloud"`; `mailbox add --email u@outlook.com
   --app-password-stdin` fails `unsupported_provider`; `mailbox add --email u@mycompany.com
   --app-password-stdin --provider fastmail` succeeds; `mailbox add --email u@gmail.com
   --app-password-stdin --provider yahoo` fails `provider_mismatch`; `mailbox add --email u@mycompany.com
   --app-password-stdin --provider banana` fails `unsupported_provider` ("unsupported provider 'banana'");
   `config set --email u@zoho.com …` infers `zoho`; `config set --email u@mycompany.com …` on a fresh install fails `unsupported_provider`
   and `config.json` is not created; `mailbox add --email not-an-email --app-password-stdin` fails
   `backend_error` ("not a valid email address: not-an-email"); `mailbox edit <id> --email u@gmail.com`
   on a yahoo mailbox stores `provider: "gmail"`; `mailbox edit <id> --provider zoho` on a
   `@mycompany.com` mailbox stores `zoho`; `mailbox edit <id> --provider yahoo` on a `@gmail.com`
   mailbox fails `provider_mismatch` with no file change. The deprecated `--app-password <P>` form is
   covered separately: it still works during the one-release window but emits the specified warning.
7. Free build: `mailbox edit <gated-id> --email u@gmail.com` → `paid_plan_required`, config file
   byte-unchanged (gated re-detection never runs).
8. `mailbox list` / `config get` output is unchanged in shape (the `provider` field already exists).
9. No behavioural change in the fetch loop: the only `fetcher.rs` edits are the `ImapMailboxConfig` type
   rename; `run_cycle*` control flow and the existing `provider_spec` lookup are unchanged.
   `mailbox test` dispatch is covered by a registry-lookup unit test (`provider_spec("icloud")` →
   `imap.mail.me.com:993`); a real-credentials `mailbox test` run is a manual verification item.
10. Config JSON written for a new non-gmail mailbox has an identical key set and value types to a gmail
    one (only `provider` differs); after a `config set` that changes **no value** (same email/provider/
    schedule), the redacted `config get` view and parsed JSON key set are identical before/after (secrets
    are re-encrypted with a fresh nonce, so file bytes necessarily differ).
11. i18n: parity test passes for all new keys in all three catalogs; value assertions:
    `config.email_address` == "Email address"; `config.subtitle`, `config.first_time_hint`,
    `config.password_hint` contain no "Gmail" in any locale; `config.mailbox_type_value` is absent from
    all three catalogs.
12. All snapshot states from §12.8 are captured for both tiers × both themes; all diffs (including
    intentional baseline changes) are presented to and approved by the user.
13. `make all` passes (fmt-check, clippy, test, audit).
14. Docs: `AGENTS.md` Multi-Provider section (incl. removing the stale `GmailMailboxConfig` sentence),
    SPEC-001 §1.3/AC#3 (email/app-password generalization), SPEC-002 §2.1 (registry pointer), SPEC-006
    §6.4 (new codes) and §6.13.1 (note: saving the email field applies §12.4 re-detection; no new field)
    and SPEC-009 §9.2 (optional `--provider` on add/edit, ordering bullet) are updated with version bumps
    and cross-references to this spec.

## Appendix A — Provider Research (2026-12-12)

Method: DNS resolution (`dig`) + live TLS banner probe (`openssl s_client -connect <host>:993`, IMAP
`CAPABILITY` greeting) for every candidate host; product facts (app-password issuance) from provider
documentation knowledge, cross-checked where reachable. **Every included host answered with an `IMAP4rev1`
banner advertising `AUTH=PLAIN` (password auth) on port 993 on 2026-12-12. Banner verification proves
reachability and password-auth support — it does not prove per-domain app-password login; that is a manual
verification item on real accounts (§AC #9).**

**Included (v1 registry):**

| Provider | Host (banner-verified) | Credential story | Notes |
|---|---|---|---|
| Gmail | imap.gmail.com:993 | App Password (requires 2-Step Verification) | Existing provider; labels + (inert) thread signals |
| Lark Mail | imap.larksuite.com:993 | Account/app password; enterprise admins can gate IMAP access | Canonical Lark IMAP server is `imap.larksuite.com` (user-confirmed; v0.5 correction — v0.4 wrongly used imap.larkoffice.com, which also answers with the identical banner). Mailboxes are usually on the org's custom domain → detection often falls through to the drop-down |
| Feishu Mail | imap.feishu.cn:993 | 客户端专用密码 (client/app-specific password) | China twin of Lark; same custom-domain caveat |
| iCloud Mail | imap.mail.me.com:993 | App-specific password (requires 2FA) | Banner: `AUTH=PLAIN`, Apple push-service extras (unused) |
| Yahoo Mail | imap.mail.yahoo.com:993 | App password ("3rd-party app passwords", help.yahoo.com SLN25172) | Banner: `AUTH=PLAIN` + XOAUTH2 (OAuth unused) |
| Fastmail | imap.fastmail.com:993 | App password | Banner: `AUTH=PLAIN/LOGIN`; SORT/QRESYNC advertised but unused |
| Zoho Mail | imap.zoho.com:993 | App password / OTP for third-party clients | Banner: `AUTH=PLAIN`, `XLIST` (unused). imap.zoho.eu answers with the identical banner (same product, EU domain) — kept out of v1 to limit the table; add on demand |
| GMX / Mail.com | imap.gmx.com:993, imap.gmx.net:993, imap.mail.com:993 | App password (GMX/Mail.com security settings) | GMX is multi-brand with **separate per-brand IMAP hosts** (banner-verified: gmx.com, gmx.net/gmx.de, mail.com each answer `AUTH=LOGIN/PLAIN` on their own host) → three registry entries with distinct labels |

**Considered and excluded (with reason):**

| Provider | Reason |
|---|---|
| AOL Mail (imap.aol.com:993) | IMAP banner verified, but app-password issuance for third-party clients is uncertain / trending toward OAuth — deferred pending verification |
| QQ Mail (imap.qq.com), NetEase 163 (imap.163.com) | 授权码 (auth-code) ecosystem; 163's banner advertised no `AUTH=PLAIN/LOGIN` — ambiguous password auth. Deferred |
| Outlook.com / Hotmail / Live | Microsoft ended basic-auth IMAP for personal accounts (Sept 2024) → lands in the known-unsupported map (§12.1) |
| Proton Mail | IMAP only via the Proton Bridge local proxy → known-unsupported map (§12.1) |
| mailbox.org, Posteo, etc. | Plain-password IMAP without an app-password flow; works technically but outside the umbrella's auth contract — deferred |
| Yahoo-operated ISP domains (att.net, verizon.net, …) | Yahoo backend, but brand/domain sprawl; deferred until user demand |
