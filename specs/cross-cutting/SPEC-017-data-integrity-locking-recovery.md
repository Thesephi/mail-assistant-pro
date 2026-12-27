# SPEC-017: Data Integrity, Locking & Recovery

**Status:** `[WIP]` · v0.1 · 2026-12-26
**Module:** `rust-app/` (config I/O, fetch index, conversation files, daemon lifecycle)
**Dependencies:** SPEC-001 (Configuration), SPEC-002 (Mail Fetcher), SPEC-003 (Conversation Tracker), SPEC-004 (Security), SPEC-015 (Daemon Lifecycle)

## Intent

Prevent silent data loss and corruption when the GUI, CLI, and daemon access the same data directory concurrently, and define recovery behavior for damaged files. This spec supersedes the data-integrity portions of SPEC-004 §4.6/§4.8 and adds recovery rules to SPEC-001 and SPEC-003.

## Requirements

### 17.1 Write Serialization

All writers to `data/config.json`, per-mailbox fetch indexes, and conversation files must serialize mutations:

- config mutations hold a data-directory config lock for read-modify-write;
- fetch-index mutations hold a per-mailbox index lock;
- conversation mutations hold a per-file sidecar lock named `<conversation-file>.lock` inside `data/conversations/`; locking the target file itself is insufficient because atomic rename replaces the target inode;
- daemon and GUI fetch cycles must not write the same index or conversation file concurrently.

Locks must be released on all error paths and process exit where the OS supports it.

### 17.2 Atomic Writes

Atomic writes must:

- use a unique, non-reusable temporary name;
- create the temporary file exclusively;
- remove the temporary file on any failure;
- sync the file before rename;
- best-effort sync the parent directory after rename;
- preserve the documented mode (0600 for config/index, 0600 for conversation files under SPEC-003 v0.7, 0700 for directories on Unix).

### 17.3 Corrupt Config Recovery

If `config.json` exists but cannot be read or parsed:

1. do not treat it as a successful fresh install;
2. quarantine it as `config.corrupt-<UTC timestamp>-<unique-suffix>.json` with mode 0600 enforced after the rename;
3. retain at most the 5 most recent corrupt-config quarantines, deleting older copies only after the newest is safely written;
4. surface a classified error, then show fresh-install state;
5. allow the user to configure again without automatically overwriting the quarantined file.

A raw I/O error (for example permission denied) is distinct from malformed JSON; both quarantine the file when it exists and is readable, but the error category differs.

### 17.4 Corrupt Index Recovery

If a fetch index exists but cannot be parsed:

1. quarantine it as `fetch-index-<mailbox-id>.corrupt-<UTC timestamp>-<unique-suffix>.json` with mode 0600 enforced after the rename;
2. start with an empty index for that mailbox;
3. record a classified fetch error explaining that dedup state was reset;
4. never silently discard the corrupt file;
5. retain at most the 5 most recent corrupt-index quarantines per mailbox, deleting older copies only after the newest is safely written.

### 17.5 Conversation Recovery

If a conversation file cannot be read as UTF-8 or cannot be parsed as a conversation document (for example, it is empty or lacks the required top-level `# ` heading):

- do not overwrite it;
- surface the error for that message;
- leave the file untouched for manual recovery;
- continue with other messages/mailboxes.

Read-only listing/show paths may remain permissive for legacy compatibility; the strict parser is used before an update would replace a file.

### 17.6 Platform Protection

Unix modes remain 0700/0600. Windows must apply an equivalent restrictive ACL to `data/` and secret-bearing files, or the release must document the user-profile boundary requirement and prohibit shared-directory placement. Conversation files are 0600 under this spec.

**Windows release boundary (v0.1 implementation decision):** the app does not currently call Windows ACL APIs. Windows protection therefore relies on the release folder remaining inside the user's profile, where inherited NTFS ACLs already restrict other local users. `RELEASE_AGENTS.md` and the shipped guide must state this limitation; packaging into a shared directory is not supported until an ACL implementation lands.

## Acceptance Criteria

1. Concurrent GUI, CLI, and daemon writes do not corrupt config, indexes, or conversation files.
2. A failed atomic write leaves no temporary file behind.
3. A corrupt config is quarantined rather than silently overwritten.
4. A corrupt fetch index is quarantined and the user is told dedup state was reset.
5. A corrupt conversation file is not overwritten.
6. Windows data protection is equivalent to the Unix boundary or is explicitly documented as a release limitation.
