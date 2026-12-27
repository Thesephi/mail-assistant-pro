# SPEC-003: Conversation Tracker

**Status:** `[WIP]` · v0.7 · 2026-12-26
**Module:** `rust-app/` (conversation I/O)
**Dependencies:** SPEC-002 (Mail fetcher), SPEC-016 (email content pipeline), SPEC-017 (data integrity & recovery)

## Intent

Store fetched emails as structured markdown files in `data/conversations/`, one file per conversation thread **per mailbox**, with a summary section (SPEC-005) and participant list.

## Requirements

### 3.1 Storage

- All conversation files are stored in `data/conversations/` (relative to the app binary).
- Flat directory (no subdirectories), mode 0700. Mailbox scoping is encoded in the filename (§3.2), not in the directory layout.
- Directory is gitignored if the app folder sits inside a git repository.

### 3.2 File Naming

- Each file is named `md5(summary + "|" + mailboxId)` where:
  - **summary** is derived from the earliest email's subject:
    - Remove prefixes: `Re:`, `Fwd:`, `Aw:`, `Antwort`.
    - Truncate to ~60 characters, preserving sentence boundaries.
  - **mailboxId** is the mailbox's stable `id` from the config (SPEC-001 §1.4).
- The MD5 is the lowercase hex digest of the UTF-8 concatenation of `summary`, the literal `|`, and `mailboxId`. Salting the summary with the mailbox id guarantees two mailboxes with identical subjects never collide.
- **No migration:** files written by older builds (unsalted `md5(summary)`) are not recognized and are never read or deleted automatically; the user deletes them manually.

### 3.3 File Format

Format defined by **SPEC-005 §5.1** (see that spec for the full template). At minimum, each file contains:

- `# [Conversation Summary]` — heading.
- **Mailbox** — the owning mailbox's email address and id (for human readability; the filename remains the canonical key).
- **Participants** list — deduplicated, enriched (name, email, phone, role). Updated on each new email.
- `---` separator.
- **Summary section** — topic, status, decisions, action items, open questions (SPEC-005).
- `---` separator.
- **Email entries** — From, To, Cc, Bcc, Date, Subject, cleaned body (quoted/replied content stripped per SPEC-005 §5.2). Body storage follows the escaping/round-trip rules of SPEC-016 §16.4.

### 3.4 Creation & Update

- **New conversation:** create file with summary heading, mailbox line, participants, empty emails section, then append the email.
- **Existing conversation:** append email, update participants list with any new entries.
- Lookup of an existing conversation is scoped to the originating mailbox (same `mailboxId` salt); the same subject in a different mailbox is a different conversation.
- **Unroutable messages are skipped:** a message with no (parseable) subject and no routing hint (SPEC-002 §2.5) has no derivable file name; it must never be filed into a shared "Untitled" bucket. The fetcher skips it (still marking it seen) rather than stitching unrelated mail into one file.

### 3.5 Cross-Conversation Linking

- Conversations can be manually linked by mentioning another conversation's MD5 filename (e.g., `See also: a1b2c3d4.md`).
- Linking is manual only — the system does not auto-link.

### 3.6 File I/O

- Synchronous writes (single-threaded worker).
- Atomic writes (temp file + rename) with SPEC-017 §17.2 temp-file and locking requirements.
- On write failure, the error is logged and the fetch cycle continues; the message is **not** marked seen and is re-fetched next cycle (SPEC-003 §3.6, SPEC-014 §14.4).
- File permissions: 0600.
- A corrupt or unreadable conversation file is not overwritten; recovery follows SPEC-017 §17.5.

## Acceptance Criteria

1. Important emails create markdown files in `data/conversations/`.
2. Filename is `md5(summary + "|" + mailboxId)` (lowercase hex).
3. Two mailboxes receiving the same subject produce two distinct conversation files.
4. Each file has a mailbox line, a participants list (top), a summary section (SPEC-005), then chronological email entries.
5. Subsequent emails in the same thread (same mailbox) are appended to the existing file.
6. Participants are deduplicated and enriched with all available metadata.
7. Advertisement and social emails do not create files.
8. Manual cross-conversation linking works (user can reference another file's MD5 name).
9. `data/conversations/` is gitignored.
10. A message with no subject and no routing hint creates no file and appends to none.
