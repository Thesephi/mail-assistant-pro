# SPEC-004: Security & Resilience

**Status:** `[WIP]` · v0.9 · 2026-12-26
**Module:** All modules (cross-cutting)
**Dependencies:** SPEC-001–003, SPEC-005, SPEC-014, SPEC-015, SPEC-016, SPEC-017

## Intent

Define a testable security profile for the app. Requirements are verified via `cargo test`, `cargo clippy`, and `cargo audit` (SPEC-006).

## Requirements

### 4.1 Supply Chain

- No `package.json`, no `npm` anywhere (SPEC-006).
- `cargo audit` returns zero high/critical advisories (SPEC-006 §6.12).
- All direct dependencies use exact versions in `Cargo.toml`.

### 4.2 Credential Masking

- **Gmail App Password** and **LLM keys** never appear unmasked in:
  - GUI output, CLI output, logs, or error text.
  - `config get` response (all secrets redacted).
- These fields are omitted from all API responses and log serialization.
- No `.env` files or hardcoded secrets in the repo.

### 4.3 No App-Level Authentication

- The app performs **no in-app authentication**: there is no local credential store, no login, and no session token (SPEC-001 §1.1). The app opens no network server (§4.5) and every data file is protected by OS file permissions (0600/0700, §4.6) — file permissions are the security boundary for a single-user desktop app; §4.9 adds defense-in-depth for secret values on top of that boundary.

### 4.4 Input Validation

- File naming uses MD5 of a cleaned subject — no user input reaches the filesystem directly.
- No `exec`/`spawn` calls for machine identification, signal handling, or other security-sensitive operations. The daemon lifecycle may spawn the app's own binary as specified in SPEC-015, but must use native OS APIs for locking and signaling rather than a shell or external `kill` executable.
- Path inputs are validated; no path traversal risk.
- Email body content (HTML/script tags) is stripped before storage.

### 4.5 No Network Server

- The app opens **no network server** (SPEC-006 §6.8). It is not reachable over the network.
- The only outbound traffic is IMAP (TLS) and the optional LLM endpoint (TLS).

### 4.6 Data-At-Rest

- `data/config.json`, `data/daemon.pid`, per-mailbox fetch indexes, and conversation files — all mode 0600.
- `data/conversations/` — mode 0700.
- Writes are atomic (temp file + rename) and follow SPEC-017 §17.2.
- Windows applies an equivalent restrictive ACL or an explicitly documented user-profile boundary (SPEC-017 §17.6).

### 4.7 Error Handling

- Fetch errors use exponential backoff and do not crash the daemon.
- 500-level errors return generic messages (no stack traces).
- Configuration reload failures log the error and continue.

### 4.8 Process Isolation

- One daemon at a time — `daemon start` fails with a distinct error if one is already running (SPEC-015 §15.1).
- PID file (`data/daemon.pid`) tracks the running daemon, but process identity must be validated before any signal (SPEC-015 §15.2).
- Concurrent saves do not corrupt config files (atomic writes + file locking; SPEC-017 §17.1).

### 4.9 Credential Encryption at Rest (Machine-Bound)

Secret values in `data/config.json` — `appPassword` and `llmApiKey` — are
encrypted before being written and decrypted in memory before every use.
They never exist in plaintext on disk. The remainder of `config.json`
(ids, emails, schedules, enabled flags) stays plaintext.

#### 4.9.1 Threat Model & Scope

- **Protected against:** the config file leaking on its own (accidental
  git commit, cloud-folder sync of the app directory, backups), and the
  app folder being copied to a different machine. A copied config cannot
  be decrypted elsewhere and triggers the re-entry flow (§4.9.5).
- **Not protected against:** a local attacker already running as the same
  OS user — machine identifiers are unique and stable but **not secret**
  (§4.3 remains the boundary against that class). Plaintext secrets exist
  in process memory while in use; this is inherent to the design.

#### 4.9.2 Machine Key Source

The key material is a per-machine identifier read from the platform's
stable machine ID. The source is read through an injectable seam (a
`MachineKeySource` trait or closure) so unit tests and CI fixtures can
supply a fixed test key — a config encrypted on one machine never decrypts
on another, including CI fixtures (§4.9.6).

| Platform | Identifier | Read via | Consistency notes |
|---|---|---|---|
| darwin | `IOPlatformUUID` (IOKit) | IOKit bindings (e.g. `io-kit-sys` + `core-foundation`) — never `ioreg` subprocess (§4.4 no exec/spawn) | Changes on logic-board replacement (Apple Silicon binds storage to the board) → §4.9.5 re-entry flow |
| linux | `/etc/machine-id` (world-readable, 32 hex chars) | plain `std::fs` read; fallback `/var/lib/dbus/machine-id` | Regenerated on OS reinstall / some VM clones |
| win | `MachineGuid` (`HKLM\SOFTWARE\Microsoft\Cryptography`) | `windows-sys` registry API — never `reg query` subprocess | Very stable; changes on OS reinstall |

#### 4.9.3 Key Derivation

- HKDF-SHA256 (saltless per NIST SP 800-133-style usage; the machine ID is
  the input key material).
- **Per-secret-field keys** for domain separation: `info =
  "mail-assistant-pro/v1/" + <field> + "/" + <mailbox-id>`. Each secret
  (`appPassword`, `llmApiKey`) of each mailbox gets a distinct key, so
  identical secret values in different fields never produce identical
  ciphertexts.
- No key caching or wiping requirement: the secret lives as plaintext in
  the in-memory config (`GmailMailboxConfig`) for the process lifetime by
  design (§4.9.1), so wiping a derived key protects nothing. Keys may be
  derived per use.

#### 4.9.4 Envelope Format

Each encrypted secret field is a base64url string:

```
v1.<base64url( nonce[12] || ciphertext+tag )>
```

- **Cipher:** AES-256-GCM (hardware-accelerated on all three platforms;
  authenticated — any tampering, corruption, or wrong key surfaces as a
  decrypt failure). Pure-Rust RustCrypto crates only (new deps: `aes-gcm`
  — nonce randomness via its bundled `getrandom` feature, `hkdf`,
  `base64`; plus the §4.9.2 platform bindings. `sha2` already present;
  no separate `rand`/`zeroize` crates). No OpenSSL; keeps the app
  self-contained (§4.1).
- The `v1.` prefix carries the scheme version for future rotation.
- Unset (empty) secrets are stored as the empty string — encryption
  applies to non-empty values only; the fetcher's empty-password guard
  (SPEC-002) treats them as "not configured yet".
- The mailbox object carries a `machineFingerprint`: the first 16 lowercase
  hex chars of SHA-256 of the raw machine ID (same convention as
  `mailbox_id`). It is diagnostic metadata, not key material, and never
  reveals the machine ID itself.
- `llmApiKey` follows the identical envelope format; all-or-none presence
  of the LLM trio (SPEC-001 §1.4 / SPEC-005 §5.6) is unchanged.

#### 4.9.5 Decrypt Failure & Re-Entry

A decrypt failure is never fatal and never crashes the daemon (extends
§4.7). On failure, the app treats the secret as missing — exactly like
first use:

1. Compare `machineFingerprint` against the current machine. Mismatch →
   the error message says the stored credential was created on a different
   machine (config copied/moved, or machine changed). Match → the error
   says the stored credential is malformed or corrupted.
2. The app surfaces a distinct "credential needs re-entry" state: a
   dedicated fetch error for that mailbox (daemon), and a distinct CLI
   error JSON code (`invalid_field`-style) naming the affected mailbox.
   The user re-enters the value through the existing masked field path
   (GUI `config --field app-password`, SPEC-006 §6.13 / SPEC-007 §7.5) —
   the same flow as first use. The daemon is headless and cannot open the
   GUI itself; re-entry happens when the user next opens the app. When
   the GUI Config view opens for an affected mailbox, a localized error
   toast explains why the credential must be re-entered.
3. The mailbox remains usable for non-secret fields; fetch of that mailbox
   is skipped until the secret is re-entered (mirrors the existing
   empty-password guard, SPEC-002).
4. If the app folder is synced across two machines, each machine re-prompts
   after the other machine overwrites the blob. This is accepted, by
   design: no cross-machine sync of secrets is supported.
5. Re-encryption is centralized in the save path (`config::save` encrypts
   on write, `config::load` decrypts on read). Every mutation goes through
   those two functions (`update_email`, `update_app_password`, GUI forms,
   CLI `config set`), so no path can write a decrypted secret back to disk.

#### 4.9.6 Test Seam & Migration

- `MachineKeySource` is injectable (trait or closure) into the encrypt/
  decrypt helpers. Unit tests and the offscreen screenshot harness (§6.9
  renders) use a fixed test machine key so snapshot fixtures are stable.
- **No migration code.** `data/` is never distributed (`make release`
  wipes stale `data/`, SPEC-008 §8.6.3), so no released config can carry
  pre-envelope secrets. `load()` returning `None` on an unrecognized shape
  is the existing, tested "fails to deserialize → treated as unconfigured
  → re-enter via the GUI" path; §4.9 adds no new failure machinery.

#### 4.9.7 Redaction Unchanged

All §4.2 rules apply verbatim to the on-disk representation: the
ciphertext envelope never appears in `config get`, CLI output, GUI, logs,
or error text (the redacted view already omits the fields entirely).

## Acceptance Criteria

1. `cargo audit` is free of high/critical advisories.
2. No secret appears unmasked in GUI, CLI output, logs, or error text.
3. `config get` returns config with all secrets redacted.
4. No code path reads or writes an app-level credential file; `data/config.json` is the only config/secret file.
5. On a fresh install (no `data/config.json`) every CLI command works: reads return empty state, writes create the config lazily.
6. File names are derived from MD5 hashes of cleaned subjects (no user input in paths).
7. No `exec`/`spawn` calls exist in the source.
8. HTML/script tags are stripped from stored email bodies.
9. The app opens no network server.
10. All credential files are mode 0600; conversations dir is mode 0700.
11. File writes are atomic (temp file + rename).
12. Fetch errors use exponential backoff and do not crash.
13. Only one daemon runs at a time.
14. No hardcoded secrets or `.env` files in the repo.
15. `data/config.json` never contains a plaintext secret value: `appPassword` and `llmApiKey` are stored only as `v1.` AES-256-GCM envelopes, and every mailbox object carries the required `machineFingerprint` (§4.9.4).
16. A config encrypted under machine key K decrypts successfully only under K: a decrypt failure triggers the §4.9.5 re-entry flow with a message that distinguishes different-machine vs corrupted based on `machineFingerprint`.
17. Encrypt/decrypt unit tests use an injected fixed test machine key; no test depends on the real machine identifier.
