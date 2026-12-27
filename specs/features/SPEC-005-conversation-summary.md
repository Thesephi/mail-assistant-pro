# SPEC-005: Conversation Summary

**Status:** `[WIP]` · v0.6 · 2026-12-26
**Module:** `rust-app/` (summarizer service)
**Dependencies:** SPEC-003 (Conversation Tracker), SPEC-002 (Gmail Fetcher), SPEC-014 (network resilience), SPEC-016 (email content pipeline)

## Intent

Replace raw email body aggregation with a human-readable format: a deduplicated `## Summary` section at the top of each conversation file, regenerated in full whenever a new email joins the thread. Two summarization strategies are supported: a built-in heuristic fallback (always available) and an OpenAI-compatible LLM provider (opt-in).

## Requirements

### 5.1 File Format (supersedes SPEC-003 §3.3)

```markdown
# [Conversation Subject]

**Participants:**
- Alice <alice@example.com> — Sender, Project Lead
- Bob <bob@example.com> — Recipient

---

## Summary
- **Topic:** Brief description
- **Status:** open | resolved | on-hold | other
- **Decisions:**
  - Decision 1
- **Action Items:**
  - Alice to submit report by Nov 25
- **Open Questions:**
  - Whether to extend the deadline

---

## Email 1
**From:** Alice <alice@example.com>
**To:** Bob <bob@example.com>
**Date:** 2026-11-15T10:30:00Z
**Subject:** Project Alpha kickoff

[Cleaned body — quoted/replied content stripped]
```

- A `## Summary` section is added below the first `---` separator.
- Email bodies are deduplicated (SPEC-005 §5.2).
- The Participants list is updated on each new email.
- All existing SPEC-003 requirements (§3.1–3.2, 3.4–3.8) remain in force.

### 5.2 Body Deduplication

Before storing an email body, trailing quoted content from prior messages is stripped:
- Lines starting with `> ` are removed.
- Reply-headers (`On <date>, <name> wrote:`) and their content are removed.
- Lines matching previously stored bodies are removed.
- If stripping removes >80% of the body, store only the first meaningful line.
- This heuristic always applies, regardless of summarization strategy.

### 5.3 Summarizer Interface

Summarization is encapsulated behind a `Summarizer` trait so providers can be added without touching the tracker:

```rust
pub struct Summary {
    pub topic: String,
    pub status: SummaryStatus,
    pub decisions: Vec<String>,
    pub action_items: Vec<String>,
    pub open_questions: Vec<String>,
    pub short_summary: String,
}

pub enum SummaryStatus { Open, Resolved, OnHold, Other }

pub struct ConversationForSummary {
    pub subject: String,
    pub participants: Vec<Participant>,
    pub emails: Vec<EmailEntry>,
}

pub trait Summarizer {
    fn summarize(&self, conversation: &ConversationForSummary) -> Summary;
}
```

### 5.4 Heuristic Summarizer (default)

When no LLM is configured, the built-in heuristic produces:
- **Topic:** from the conversation subject (SPEC-003 §3.2).
- **Status:** defaults to `open`; changes to `resolved` if the last email contains: "resolved", "closed", "done", "thanks", "will do".
- **Decisions:** sentences containing "agreed", "decided", "confirmed", "approved", "will", "must", "shall" — first 3 matches.
- **Action Items:** sentences matching "[name] to [action]" — first 3 matches.
- **Open Questions:** sentences ending with "?" or containing "whether", "should", "if", "need to know" — first 3 matches.
- **Short summary:** first two lines of the first email body.

### 5.5 LLM Summarizer

When `llmBaseUrl`, `llmApiKey`, and `llmModel` are all configured (SPEC-005 §5.6), the LLM summarizer is used:

- Sends a prompt with the full conversation text to an OpenAI-compatible API. Conversation content is untrusted data and is delimited per SPEC-016 §16.6.
- Expects a JSON response with the fields defined in `Summary`.
- **Default model:** `gpt-4o-mini`; **default base URL:** `https://api.openai.com/v1`.
- The configured base URL must use HTTPS; non-HTTPS URLs are rejected before network use (SPEC-014 §14.6).
- Request and response sizes are bounded per SPEC-014 §14.2.

Error handling: if the LLM call fails (network error, invalid response, API error, size-limit violation), fall back to the heuristic summarizer. On HTTP 429, retry once after 5 seconds; if it fails again, use heuristics.

### 5.6 LLM Configuration

Part of the mailbox config, portable across providers:

```json
{
  "gmail": {
    ...
    "llmBaseUrl": "https://api.openai.com/v1",
    "llmApiKey": "string",
    "llmModel": "gpt-4o-mini"
  }
}
```

- All three fields must be absent or present together; partial config = no LLM.
- `llmApiKey` is never echoed in API responses (same masking rule as App Passwords).

### 5.7 Summary Regeneration

The summary is **regenerated from full context** each time a new email joins:
1. Read existing conversation file.
2. Parse all stored emails (excluding the Summary section).
3. Add the new email's cleaned body.
4. Call `Summarizer.summarize()` with the full conversation.
5. Rewrite the file with the regenerated summary.

This ensures consistency — the summary never drifts.

### 5.8 Participant List Updates

Participants are merged on each new email (From, To, Cc, Bcc recipients) with deduplication and metadata enrichment.

### 5.9 Backward Compatibility

Existing files in the old SPEC-003 format (without `## Summary`) are **readable** but not automatically migrated. The Summary section is added only when a new email triggers regeneration.

## Acceptance Criteria

1. New conversation files include a `## Summary` section (topic, status, decisions, action items, open questions, short summary).
2. Email bodies have quoted/replied content stripped (heuristic deduplication).
3. The heuristic summarizer produces valid summaries without external API calls.
4. When all three LLM fields are configured, the LLM summarizer replaces the heuristic.
5. Missing any LLM field → fallback to heuristic.
6. LLM errors (including rate limits) do not crash the fetch cycle — system falls back to heuristics.
7. The summarizer is pluggable via a `Summarizer` trait.
8. New emails trigger full regeneration of the summary from the complete thread.
9. Participant lists are updated on each new email (SPEC-003 §3.4).
10. Legacy-format files (pre-summary) are readable; summary added only on first new-email event.
11. `llmApiKey` is never echoed in API responses.
12. Default LLM base URL is `https://api.openai.com/v1` and model is `gpt-4o-mini`.
