//! Conversation tracker — parity with SPEC-003 / SPEC-005.
//!
//! Markdown conversation files under `data/conversations/`:
//! `<md5(shortened subject + "|" + mailboxId)>.md` (SPEC-003 §3.2 —
//! mailbox-salted so identical subjects in different mailboxes never
//! collide), mailbox line, participants block, `## Summary` section,
//! `## Email N` entries with quoted content stripped.

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

use super::summarize::{ConversationForSummary, EmailForSummary, ParticipantInfo, Summary};
use super::write_atomic;

/// SPEC-016 §16.4 document-level discriminator. Files without this exact
/// marker are legacy and must not reinterpret `**Body:**` as structure.
pub const BODY_FORMAT_V1_MARKER: &str = "<!-- mail-assistant-pro-body-format:v1 -->";
/// SPEC-016 §16.4 structural line introducing a fenced email body in v1 files.
pub const BODY_FIELD_LABEL: &str = "**Body:**";
/// SPEC-016 §16.4 durable stored-body cap, measured in UTF-8 bytes and
/// excluding outer fence lines but including the truncation marker.
pub const STORED_BODY_MAX_BYTES: usize = 1024 * 1024;
pub const BODY_TRUNCATION_MARKER: &str = "\n[body truncated at 1 MiB]";

// ---------------------------------------------------------------------------
// Subject shortening & file naming (SPEC-003 §3.2)
// ---------------------------------------------------------------------------

pub fn md5_hex(text: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(32);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Strip `Re:` / `Fwd:` / `Aw:` / `Antwort:` prefixes (nested, case
/// insensitive) and truncate to ~60 chars at a word boundary.
/// Port of the legacy `summarizeSubject`.
static REPLY_PREFIX_RE: once_cell::sync::Lazy<regex::Regex> =
    once_cell::sync::Lazy::new(|| regex::Regex::new(r"^((?:Re|Fwd|Aw|Antwort)\s*:\s*)").unwrap());

pub fn summarize_subject(subject: &str) -> String {
    let mut summary = subject.to_owned();
    loop {
        let next = REPLY_PREFIX_RE.replace(&summary, "").to_string();
        if next == summary {
            break;
        }
        summary = next;
    }
    if summary.chars().count() > 60 {
        let truncated: String = summary.chars().take(60).collect();
        match truncated.rfind(' ') {
            Some(pos) if pos > 30 => summary.truncate(pos),
            _ => summary = truncated,
        }
    }
    summary.trim().to_owned()
}

/// Conversation file name (SPEC-003 §3.2): `md5(summary + "|" + mailboxId)`.
/// The mailbox id salts the summary so two mailboxes with identical subjects
/// produce distinct files. No migration: files written by older builds
/// (unsalted `md5(summary)`) are never recognized automatically.
pub fn compute_file_name(summary: &str, mailbox_id: &str) -> String {
    format!("{}.md", md5_hex(&format!("{summary}|{mailbox_id}")))
}

// ---------------------------------------------------------------------------
// Body cleaning: quoted content, MIME artifacts (SPEC-005 §5.2)
// ---------------------------------------------------------------------------

static BOUNDARY_RE: once_cell::sync::Lazy<regex::Regex> =
    once_cell::sync::Lazy::new(|| regex::Regex::new(r"^\s*--[\w+=\-_]+--?[\s]*$").unwrap());
static MIME_FIELD_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::Regex::new(r"^\s*(?:Content-Type|Content-Transfer-Encoding):.+$").unwrap()
});
static INLINE_MIME_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::Regex::new(
            r#"--[\w+=\-_]+\s+Content-Type:\s*\S+[\s;]*(?:charset="[^"]*")?[\s;]*Content-Transfer-Encoding:\s*\S+"#,
        )
        .unwrap()
});
static REPLY_HEADER_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
    regex::RegexBuilder::new(r"^\s*(?:.*(?:wrote:|schrieb\s+\S+:|viết:|trả lời))")
        .case_insensitive(true)
        .build()
        .unwrap()
});
static CLOSING_BOUNDARY_RE: once_cell::sync::Lazy<regex::Regex> =
    once_cell::sync::Lazy::new(|| regex::Regex::new(r"--[\w+=\-_]+--").unwrap());
static MULTI_BLANK_RE: once_cell::sync::Lazy<regex::Regex> =
    once_cell::sync::Lazy::new(|| regex::Regex::new(r"\n{3,}").unwrap());

/// Heuristic HTML sniff: a real HTML doctype/tag or a markup signature
/// common enough to warrant conversion (SPEC-002 §2.3 — "HTML stripped
/// to text"). Plain text almost never matches; false negatives leave the
/// body as-is (same behaviour as before), false positives only affect
/// bodies that actually look like markup.
fn looks_like_html(text: &str) -> bool {
    static HTML_SIGNS_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(
                r"(?i)<\s*(?:!doctype\s+html|/?\s*(?:html|head|body|div|p|span|table|tr|td|th|a|img|br|ul|ol|li|h[1-6]|style|script|blockquote|pre|font|center)(?:\s[^<>]*)?/?>)",
            )
            .unwrap()
    });
    HTML_SIGNS_RE.is_match(text)
}

/// Convert an HTML body to plain text: drops script/style blocks and all
/// tags, keeps line structure at block boundaries. Entities are decoded
/// afterwards by `decode_html_entities`.
fn html_to_text(html: &str) -> String {
    static SCRIPT_STYLE_RE: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| {
            regex::Regex::new(r"(?is)<\s*(?:script|style)[^>]*>.*?<\s*/\s*(?:script|style)\s*>")
                .unwrap()
        });
    static BR_RE: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?i)<\s*br\s*/?>").unwrap());
    static BLOCK_END_RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)<\s*/\s*(?:p|div|tr|li|h[1-6]|table|blockquote|pre)\s*>").unwrap()
    });
    static ANY_TAG_RE: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?s)<[^>]+>").unwrap());

    let out = SCRIPT_STYLE_RE.replace_all(html, " ");
    let out = BR_RE.replace_all(
        &out, "
",
    );
    let out = BLOCK_END_RE.replace_all(
        &out, "
",
    );
    let out = ANY_TAG_RE.replace_all(&out, "");
    out.into_owned()
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&copy;", "\u{00a9}")
}

fn is_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

fn hex_val(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

/// Minimal quoted-printable decoder — parity with the legacy `decodeQP`
/// (soft breaks, common escapes, hex runs → lossy UTF-8).
fn decode_qp(input: &str) -> String {
    // Pass 1: soft line breaks: `=` followed by line end (and leading
    // whitespace on the next line).
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'=' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'\r' if bytes.get(i + 2) == Some(&b'\n') => {
                    i += 3;
                    while matches!(bytes.get(i), Some(b' ') | Some(b'\t')) {
                        i += 1;
                    }
                    continue;
                }
                b'\n' => {
                    i += 2;
                    while matches!(bytes.get(i), Some(b' ') | Some(b'\t')) {
                        i += 1;
                    }
                    continue;
                }
                _ => {
                    // Trailing `\r` without a following line end: advance
                    // past it or the loop above would never progress.
                    if c == b'\r' {
                        i += 1;
                    } else {
                        out.push(c);
                        i += 1;
                    }
                }
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    // Pass 2: hex escapes, collecting runs for multi-byte UTF-8.
    let mut final_bytes = Vec::with_capacity(out.len());
    let mut j = 0usize;
    while j < out.len() {
        if out[j] == b'=' && j + 2 < out.len() && is_hex(out[j + 1]) && is_hex(out[j + 2]) {
            let mut run = vec![(hex_val(out[j + 1]) << 4) | hex_val(out[j + 2])];
            let mut k = j + 3;
            while k + 2 < out.len() && out[k] == b'=' && is_hex(out[k + 1]) && is_hex(out[k + 2]) {
                run.push((hex_val(out[k + 1]) << 4) | hex_val(out[k + 2]));
                k += 3;
            }
            final_bytes.extend_from_slice(String::from_utf8_lossy(&run).as_bytes());
            j = k;
        } else if out[j] == b'=' && matches!(out.get(j + 1), Some(b' ') | Some(b'\t')) {
            // Stray escape before whitespace.
            j += 1;
        } else {
            final_bytes.push(out[j]);
            j += 1;
        }
    }
    String::from_utf8_lossy(&final_bytes).into_owned()
}

/// Clean an email body for storage: strip boundaries, MIME fields, reply
/// headers and quoted lines; decode entities and QP. Port of the legacy
/// `deduplicateBody`.
pub fn deduplicate_body(body: &str) -> String {
    if body.trim().is_empty() {
        return String::new();
    }
    let mut cleaned: Vec<String> = Vec::new();
    for line in body.replace("\r\n", "\n").lines() {
        if BOUNDARY_RE.is_match(line) {
            continue;
        }
        if MIME_FIELD_RE.is_match(line) {
            continue;
        }
        let processed = INLINE_MIME_RE.replace_all(line, "").to_string();
        if REPLY_HEADER_RE.is_match(processed.trim()) {
            continue;
        }
        let only_quote: String = processed
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '>')
            .collect();
        if only_quote.is_empty() && processed.trim_start().starts_with('>') {
            continue;
        }
        cleaned.push(processed);
    }
    let mut output = cleaned.join("\n");
    output = decode_html_entities(&output);
    output = decode_qp(&output);
    // HTML → plain text (SPEC-002 §2.3). Bodies may arrive as text/html
    // via BODY.PEEK[TEXT]; convert before the reply/quote second pass so
    // its line filters see the text form.
    if looks_like_html(&output) {
        output = html_to_text(&output);
        output = decode_html_entities(&output);
    }

    // Second pass after decoding: stray reply headers and quoted lines.
    let lines2: Vec<String> = output
        .lines()
        .filter(|line| {
            let t = line.trim();
            !(REPLY_HEADER_RE.is_match(t) || line.trim_start().starts_with('>'))
        })
        .map(|l| l.to_owned())
        .collect();
    output = lines2.join("\n");
    output = CLOSING_BOUNDARY_RE.replace_all(&output, "").to_string();
    output = output.trim().to_owned();
    output = MULTI_BLANK_RE.replace_all(&output, "\n\n").to_string();
    output
}

/// Strip lines that already appear in previously stored bodies.
/// Port of the legacy `stripQuotedContent` incl. the 80% rule.
pub fn strip_quoted_content(body: &str, previous_bodies: &[String]) -> String {
    let cleaned = deduplicate_body(body);
    if previous_bodies.is_empty() || cleaned.is_empty() {
        return cleaned;
    }
    let mut kept: Vec<String> = Vec::new();
    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            kept.push(String::new());
            continue;
        }
        // Parity with legacy `stripQuotedContent`: short lines are never
        // treated as quoted (they are common boilerplate).
        let quoted =
            trimmed.len() > 20 && previous_bodies.iter().any(|prev| prev.contains(trimmed));
        if !quoted {
            kept.push(line.to_owned());
        }
    }
    let result: String = kept.join("\n");
    let original_len = cleaned.trim().chars().count().max(1);
    if result.trim().chars().count() < original_len * 2 / 10 {
        // More than 80% was quoted: pure reply — keep the first meaningful line.
        return kept
            .iter()
            .find(|l| !l.trim().is_empty())
            .cloned()
            .unwrap_or_default();
    }
    result
}

// ---------------------------------------------------------------------------
// Conversation model & file format (SPEC-005 §5.1)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Participant {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EmailEntry {
    pub from_formatted: String,
    pub to_formatted: String,
    pub cc_formatted: String,
    pub bcc_formatted: String,
    pub date: String,
    pub subject: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConversationFile {
    pub summary: String,
    /// Owning mailbox (SPEC-003 §3.3): human-readable line in the file;
    /// the salted filename remains the canonical key. None when the file
    /// predates multi-mailbox naming (no automatic migration).
    pub mailbox_email: Option<String>,
    pub mailbox_id: Option<String>,
    pub participants: Vec<Participant>,
    pub emails: Vec<EmailEntry>,
    /// None when the file predates the `## Summary` section
    /// (SPEC-005 §5.10 — no automatic migration).
    pub has_summary: bool,
    /// SPEC-016 §16.4: true when the document carries the v1 body-format
    /// marker and every email body is fenced. Legacy files are false until a
    /// whole-document rewrite upgrades them.
    pub body_format_v1: bool,
}

static ADDRESS_RE: once_cell::sync::Lazy<regex::Regex> =
    once_cell::sync::Lazy::new(|| regex::Regex::new(r"^(.+?)\s*<(.+?)>$").unwrap());

pub fn parse_address(raw: &str) -> (String, String) {
    let m = ADDRESS_RE.captures(raw.trim());
    match m {
        Some(c) => (c[1].trim().to_owned(), c[2].trim().to_owned()),
        None => (String::new(), raw.trim().to_owned()),
    }
}

pub fn format_address(name: &str, email: &str) -> String {
    if !name.is_empty() && !email.is_empty() {
        format!("{name} <{email}>")
    } else if !name.is_empty() {
        name.to_owned()
    } else if !email.is_empty() {
        format!("<{email}>")
    } else {
        "(unknown)".to_owned()
    }
}

pub fn format_participant(p: &Participant) -> String {
    let identity = format_address(
        p.name.as_deref().unwrap_or(""),
        p.email.as_deref().unwrap_or(""),
    );
    let extras = [p.phone.as_deref(), p.title.as_deref(), p.role.as_deref()]
        .iter()
        .filter_map(|o| o.and_then(|s| if s.is_empty() { None } else { Some(s) }))
        .collect::<Vec<_>>()
        .join(", ");
    if extras.is_empty() {
        identity
    } else {
        format!("{identity} — {extras}")
    }
}

fn participant_key(p: &Participant) -> Option<String> {
    p.email
        .as_deref()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .or_else(|| {
            p.name
                .as_deref()
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty())
        })
}

fn merge_participants(existing: &[Participant], new_ones: &[Participant]) -> Vec<Participant> {
    let mut map: std::collections::BTreeMap<String, Participant> =
        std::collections::BTreeMap::new();
    for p in existing {
        if let Some(key) = participant_key(p) {
            map.insert(key, p.clone());
        }
    }
    for p in new_ones {
        let Some(key) = participant_key(p) else {
            continue;
        };
        match map.get_mut(&key) {
            Some(existing) => {
                if existing.name.as_deref().unwrap_or("").is_empty() {
                    existing.name = p.name.clone();
                }
                if existing.phone.as_deref().unwrap_or("").is_empty() {
                    existing.phone = p.phone.clone();
                }
                if existing.title.as_deref().unwrap_or("").is_empty() {
                    existing.title = p.title.clone();
                }
                if existing.role.as_deref().unwrap_or("").is_empty() {
                    existing.role = p.role.clone();
                }
            }
            None => {
                map.insert(key, p.clone());
            }
        }
    }
    map.into_values().collect()
}

/// Normalize one persisted single-line field (SPEC-016 §16.4). Control
/// characters and Unicode line separators become spaces; consecutive
/// whitespace collapses. This prevents header/summary values from injecting
/// conversation-file lines.
pub fn normalize_inline_field(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || c == '\u{2028}' || c == '\u{2029}' {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_recipient_list(recipients: &[(String, String)]) -> String {
    recipients
        .iter()
        .map(|(name, addr)| format_address(name, addr))
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_all_backticks(line: &str) -> Option<usize> {
    // SPEC-016 §16.4 fence lines contain exactly backticks and no other
    // characters; surrounding whitespace is not tolerated in v1 files.
    if line.is_empty() || !line.chars().all(|c| c == '`') {
        None
    } else {
        Some(line.chars().count())
    }
}

fn body_fence(body: &str) -> String {
    let longest = body
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            let run = trimmed.chars().take_while(|&c| c == '`').count();
            (run > 0).then_some(run)
        })
        .max()
        .unwrap_or(0);
    "`".repeat(longest.saturating_add(1).max(3))
}

/// Cap the durable body in UTF-8 bytes, excluding the outer fence and
/// including the truncation marker (SPEC-016 §16.4).
pub fn cap_stored_body(body: &str) -> String {
    if body.len() <= STORED_BODY_MAX_BYTES {
        return body.to_owned();
    }
    let mut end = STORED_BODY_MAX_BYTES.saturating_sub(BODY_TRUNCATION_MARKER.len());
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = body[..end].to_owned();
    truncated.push_str(BODY_TRUNCATION_MARKER);
    truncated
}

pub fn serialize_conversation(data: &ConversationFile, summary: Option<&Summary>) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("# {}", normalize_inline_field(&data.summary)));
    if data.body_format_v1 {
        lines.push(BODY_FORMAT_V1_MARKER.to_owned());
    }
    lines.push(String::new());
    if let Some(email) = data.mailbox_email.as_deref().filter(|e| !e.is_empty()) {
        let id_part = data
            .mailbox_id
            .as_deref()
            .filter(|i| !i.is_empty())
            .map(|i| format!(" ({i})"))
            .unwrap_or_default();
        lines.push(format!(
            "**Mailbox:** {}{}",
            normalize_inline_field(email),
            normalize_inline_field(&id_part)
        ));
        lines.push(String::new());
    }
    lines.push("**Participants:**".to_owned());
    for p in &data.participants {
        lines.push(format!(
            "- {}",
            normalize_inline_field(&format_participant(p))
        ));
    }

    lines.push(String::new());
    lines.push("---".to_owned());
    if let Some(s) = summary {
        lines.push(String::new());
        lines.push("## Summary".to_owned());
        if !s.topic.is_empty() {
            lines.push(format!("- **Topic:** {}", normalize_inline_field(&s.topic)));
        }
        lines.push(format!("- **Status:** {}", s.status.as_str()));
        if !s.decisions.is_empty() {
            lines.push("- **Decisions:**".to_owned());
            for d in &s.decisions {
                lines.push(format!("  - {}", normalize_inline_field(d)));
            }
        }
        if !s.action_items.is_empty() {
            lines.push("- **Action Items:**".to_owned());
            for a in &s.action_items {
                lines.push(format!("  - {}", normalize_inline_field(a)));
            }
        }
        if !s.open_questions.is_empty() {
            lines.push("- **Open Questions:**".to_owned());
            for q in &s.open_questions {
                lines.push(format!("  - {}", normalize_inline_field(q)));
            }
        }
        if !s.short_summary.is_empty() {
            lines.push(String::new());
            lines.push(format!("> {}", normalize_inline_field(&s.short_summary)));
        }
    }
    lines.push(String::new());

    for (i, email) in data.emails.iter().enumerate() {
        lines.push(format!("## Email {}", i + 1));
        lines.push(format!(
            "**From:** {}",
            normalize_inline_field(&email.from_formatted)
        ));
        lines.push(format!(
            "**To:** {}",
            normalize_inline_field(&email.to_formatted)
        ));
        if !email.cc_formatted.is_empty() {
            lines.push(format!(
                "**Cc:** {}",
                normalize_inline_field(&email.cc_formatted)
            ));
        }
        if !email.bcc_formatted.is_empty() {
            lines.push(format!(
                "**Bcc:** {}",
                normalize_inline_field(&email.bcc_formatted)
            ));
        }
        lines.push(format!("**Date:** {}", normalize_inline_field(&email.date)));
        lines.push(format!(
            "**Subject:** {}",
            normalize_inline_field(&email.subject)
        ));
        lines.push(String::new());
        if data.body_format_v1 {
            lines.push(BODY_FIELD_LABEL.to_owned());
            let fence = body_fence(&email.body);
            lines.push(fence.clone());
            // Body bytes are emitted verbatim. The document-wide blank-line
            // collapse is deliberately not applied inside the fence.
            if !email.body.is_empty() {
                lines.push(email.body.clone());
            }
            lines.push(fence);
        } else if !email.body.is_empty() {
            lines.push(email.body.clone());
        }
        lines.push(String::new());
    }

    format!("{}\n", lines.join("\n").trim_end())
}

/// Parse a conversation file (tolerates both the legacy `## <subject>`
/// email headings and the SPEC-005 `## Email N` headings).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmailBodyState {
    Headers,
    ExpectFence,
    InFence,
    Complete,
    LegacyBody,
}

fn parse_conversation(content: &str, strict: bool) -> Result<ConversationFile, String> {
    let lines: Vec<&str> = content.lines().collect();
    let summary = lines
        .first()
        .map(|l| l.strip_prefix("# ").unwrap_or("").trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    // The document-level discriminator is only valid immediately after the
    // top-level heading. An identical line inside an email body is content.
    let body_format_v1 = lines
        .get(1)
        .is_some_and(|line| *line == BODY_FORMAT_V1_MARKER);

    let mut participants = Vec::new();
    let p_idx = lines
        .iter()
        .position(|l| l.contains("**Participants:**"))
        .unwrap_or(0);
    let separator_idx = lines[p_idx + 1..]
        .iter()
        .position(|l| {
            let t = l.trim();
            t == "---" || t == "## Summary" || t.starts_with("## ")
        })
        .map(|i| p_idx + 1 + i)
        .unwrap_or(lines.len());
    for line in lines.iter().take(separator_idx).skip(p_idx + 1) {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("- ") else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        let email = rest.find('<').and_then(|i| {
            rest[i + 1..]
                .find('>')
                .map(|j| rest[i + 1..i + 1 + j].to_owned())
        });
        let name = rest.split('<').next().unwrap_or("").trim().to_owned();
        if name.is_empty() && email.is_none() {
            continue;
        }
        participants.push(Participant {
            name: if name.is_empty() { None } else { Some(name) },
            email,
            phone: None,
            title: None,
            role: None,
        });
    }

    let mut emails: Vec<EmailEntry> = Vec::new();
    let mut current: Option<EmailEntry> = None;
    let mut body_lines: Vec<String> = Vec::new();
    let mut state = EmailBodyState::Headers;
    let mut fence_len = 0;
    let mut header_blank_count = 0;
    let mut in_summary_section = false;

    for line in &lines {
        // Inside a v1 fence, every line is body content except the exact
        // closing fence. In particular, `## ...` lines must not become
        // document structure (SPEC-016 §16.4).
        if state == EmailBodyState::InFence {
            if is_all_backticks(line) == Some(fence_len) {
                state = EmailBodyState::Complete;
            } else {
                body_lines.push((*line).to_owned());
            }
            continue;
        }
        if line.starts_with("## ") {
            if let Some(e) = current.take() {
                let body = body_lines.join("\n").trim().to_owned();
                emails.push(EmailEntry { body, ..e });
            }
            body_lines.clear();
            let heading = line.strip_prefix("## ").unwrap().trim();
            if heading == "Summary" {
                in_summary_section = true;
                current = None;
                continue;
            }
            in_summary_section = false;
            let is_numbered = heading
                .strip_prefix("Email ")
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
            current = Some(EmailEntry {
                subject: if is_numbered {
                    String::new()
                } else {
                    heading.to_owned()
                },
                ..Default::default()
            });
            state = EmailBodyState::Headers;
            fence_len = 0;
            header_blank_count = 0;
            continue;
        }
        if in_summary_section {
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };

        match state {
            EmailBodyState::Headers => {
                if line.trim().is_empty() {
                    // The first blank line ends the contiguous known-field
                    // prefix. A strict v1 file allows exactly one blank line
                    // before `**Body:**`.
                    header_blank_count += 1;
                    if strict && header_blank_count > 1 {
                        return Err(
                            "v1 email header prefix contains multiple blank lines".to_owned()
                        );
                    }
                    continue;
                }
                let known_field = if let Some(rest) = line.strip_prefix("**From:**") {
                    entry.from_formatted = normalize_inline_field(rest.trim());
                    true
                } else if let Some(rest) = line.strip_prefix("**To:**") {
                    entry.to_formatted = normalize_inline_field(rest.trim());
                    true
                } else if let Some(rest) = line.strip_prefix("**Cc:**") {
                    entry.cc_formatted = normalize_inline_field(rest.trim());
                    true
                } else if let Some(rest) = line.strip_prefix("**Bcc:**") {
                    entry.bcc_formatted = normalize_inline_field(rest.trim());
                    true
                } else if let Some(rest) = line.strip_prefix("**Date:**") {
                    entry.date = normalize_inline_field(rest.trim());
                    true
                } else if let Some(rest) = line.strip_prefix("**Subject:**") {
                    entry.subject = normalize_inline_field(rest.trim());
                    true
                } else {
                    false
                };
                if known_field {
                    if header_blank_count > 0 {
                        if strict {
                            return Err("v1 email header prefix contains a blank line".to_owned());
                        }
                        state = EmailBodyState::LegacyBody;
                        body_lines.push((*line).to_owned());
                    }
                } else if body_format_v1 && *line == BODY_FIELD_LABEL {
                    if header_blank_count != 1 {
                        if strict {
                            return Err(
                                "v1 **Body:** marker must follow the header blank line".to_owned()
                            );
                        }
                        state = EmailBodyState::LegacyBody;
                        body_lines.push(BODY_FIELD_LABEL.to_owned());
                        body_lines.push((*line).to_owned());
                    } else if strict {
                        state = EmailBodyState::ExpectFence;
                    } else {
                        // A malformed v1 file is still read tolerantly; the
                        // strict update path rejects it below.
                        state = EmailBodyState::LegacyBody;
                        body_lines.push(BODY_FIELD_LABEL.to_owned());
                        body_lines.push((*line).to_owned());
                    }
                } else {
                    // The known-field prefix has ended. Every following line
                    // is body content, including literal header markers and
                    // backtick fences.
                    state = EmailBodyState::LegacyBody;
                    body_lines.push((*line).to_owned());
                }
            }
            EmailBodyState::ExpectFence => match is_all_backticks(line) {
                Some(len) if len >= 3 => {
                    fence_len = len;
                    state = EmailBodyState::InFence;
                }
                _ => {
                    if strict {
                        return Err("v1 email body is missing its opening fence".to_owned());
                    }
                    state = EmailBodyState::LegacyBody;
                    body_lines.push(BODY_FIELD_LABEL.to_owned());
                    body_lines.push((*line).to_owned());
                }
            },
            EmailBodyState::InFence => {
                unreachable!("fence lines are handled before structural parsing")
            }
            EmailBodyState::Complete => {
                if strict && !line.trim().is_empty() {
                    return Err("v1 email body has content after its closing fence".to_owned());
                }
            }
            EmailBodyState::LegacyBody => {
                body_lines.push((*line).to_owned());
            }
        }
    }

    if let Some(e) = current.take() {
        if body_format_v1 && strict && state != EmailBodyState::Complete {
            return Err("v1 email body is missing its **Body:** fence".to_owned());
        }
        let body = body_lines.join("\n").trim().to_owned();
        emails.push(EmailEntry { body, ..e });
    }

    let has_summary = lines.iter().any(|l| l.trim() == "## Summary");

    // Mailbox line (SPEC-003 §3.3): `**Mailbox:** email (id)`.
    let (mailbox_email, mailbox_id) = lines
        .iter()
        .find_map(|l| {
            let rest = l.trim_start_matches("**Mailbox:**").trim();
            if !l.trim().starts_with("**Mailbox:**") || rest.is_empty() {
                return None;
            }
            match (rest.find('('), rest.rfind(')')) {
                (Some(open), Some(close)) if close > open => Some((
                    Some(rest[..open].trim().to_owned()),
                    Some(rest[open + 1..close].trim().to_owned()),
                )),
                _ => Some((Some(rest.to_owned()), None)),
            }
        })
        .unwrap_or((None, None));

    Ok(ConversationFile {
        summary,
        mailbox_email,
        mailbox_id,
        participants,
        emails,
        has_summary,
        body_format_v1,
    })
}

/// Strict parse for update paths (SPEC-017 §17.5). Read-only listing/show
/// paths keep the permissive parser for legacy compatibility.
pub fn deserialize_conversation_checked(content: &str) -> Result<ConversationFile, String> {
    if content.trim().is_empty() {
        return Err("conversation file is empty".to_owned());
    }
    if !content
        .lines()
        .next()
        .is_some_and(|line| line.starts_with("# "))
    {
        return Err("conversation file has no top-level heading".to_owned());
    }
    parse_conversation(content, true)
}

pub fn deserialize_conversation(content: &str) -> ConversationFile {
    parse_conversation(content, false).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Add / list / show (SPEC-003 §3.5–3.6, SPEC-005 §5.7)
// ---------------------------------------------------------------------------

/// A message ready for the tracker (SPEC-002 §2.3 fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedEmail {
    pub from_name: String,
    pub from_addr: String,
    pub to: Vec<(String, String)>,
    pub cc: Vec<(String, String)>,
    pub bcc: Vec<(String, String)>,
    pub date: String,
    pub subject: String,
    pub body: String,
}

fn extract_participants(email: &FetchedEmail) -> Vec<Participant> {
    let mut participants = vec![Participant {
        name: if email.from_name.is_empty() {
            None
        } else {
            Some(email.from_name.clone())
        },
        email: if email.from_addr.is_empty() {
            None
        } else {
            Some(email.from_addr.clone())
        },
        phone: None,
        title: None,
        role: None,
    }];
    for recipients in [&email.to, &email.cc, &email.bcc] {
        for (name, addr) in recipients {
            participants.push(Participant {
                name: if name.is_empty() {
                    None
                } else {
                    Some(name.clone())
                },
                email: if addr.is_empty() {
                    None
                } else {
                    Some(addr.clone())
                },
                phone: None,
                title: None,
                role: None,
            });
        }
    }
    participants
}

fn conversations_dir(data_dir: &Path) -> std::path::PathBuf {
    let dir = data_dir.join("conversations");
    let _ = fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    dir
}

/// Add an email to its conversation file (create or append), regenerate
/// the summary from the full thread (SPEC-005 §5.7), and write atomically.
/// Returns `(file_name, created)`.
/// Routing-hint guard: only filenames this system could have produced
/// (32 lowercase hex chars + `.md`) are accepted, so a corrupt index can
/// never redirect writes outside `data/conversations/`.
fn is_valid_conversation_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".md") else {
        return false;
    };
    stem.len() == 32
        && stem
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

struct PreparedConversation {
    _lock: super::lock::FileLock,
    path: std::path::PathBuf,
    file_name: String,
    existed: bool,
    conversation: ConversationFile,
    clean_body: String,
}

fn prepare_email_conversation(
    data_dir: &Path,
    email: &FetchedEmail,
    mailbox_id: &str,
    mailbox_email: &str,
    hint_file: Option<&str>,
) -> Result<PreparedConversation, String> {
    let dir = conversations_dir(data_dir);
    let summary_text = summarize_subject(&email.subject);
    // SPEC-002 §2.5: a validated routing hint (from In-Reply-To/References)
    // wins over subject-derived naming; otherwise fall back to the
    // mailbox-salted subject name (SPEC-003 §3.2/§3.4).
    let file_name = match hint_file.filter(|h| is_valid_conversation_name(h)) {
        Some(hint) => hint.to_owned(),
        None => compute_file_name(&summary_text, mailbox_id),
    };
    let path = dir.join(&file_name);
    // SPEC-017 §17.1: sidecar lock, not a lock on the target file, because
    // atomic rename replaces the target inode.
    let lock = super::lock::FileLock::try_acquire(&dir.join(format!("{file_name}.lock")))
        .map_err(|e| format!("conversation lock busy: {e}"))?;
    let existed = path.exists();

    let mut conversation = if existed {
        let content = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        deserialize_conversation_checked(&content)?
    } else {
        ConversationFile {
            summary: summary_text.clone(),
            mailbox_email: Some(mailbox_email.to_owned()),
            mailbox_id: Some(mailbox_id.to_owned()),
            participants: Vec::new(),
            emails: Vec::new(),
            has_summary: false,
            // SPEC-016 §16.4: a new or rewritten conversation is v1 and
            // fences every body in the same atomic write.
            body_format_v1: true,
        }
    };

    // Upgrading a legacy file is all-or-nothing: the same write adds the v1
    // document marker and fences every parsed body. Enforce the durable body
    // cap on existing entries too, so a rewrite cannot retain oversized legacy
    // content.
    conversation.body_format_v1 = true;
    for entry in &mut conversation.emails {
        entry.body = cap_stored_body(&entry.body);
    }
    let previous_bodies: Vec<String> = conversation.emails.iter().map(|e| e.body.clone()).collect();
    let clean_body = cap_stored_body(&strip_quoted_content(&email.body, &previous_bodies));

    Ok(PreparedConversation {
        _lock: lock,
        path,
        file_name,
        existed,
        conversation,
        clean_body,
    })
}

fn conversation_for_summary(conversation: &ConversationFile) -> ConversationForSummary {
    ConversationForSummary {
        subject: conversation.summary.clone(),
        participants: conversation
            .participants
            .iter()
            .map(|p| ParticipantInfo {
                name: p.name.clone(),
                email: p.email.clone(),
            })
            .collect(),
        emails: conversation
            .emails
            .iter()
            .map(|e| {
                let (from_name, from_email) = parse_address(e.from_formatted.as_str());
                EmailForSummary {
                    from: ParticipantInfo {
                        name: if from_name.is_empty() {
                            None
                        } else {
                            Some(from_name)
                        },
                        email: if from_email.is_empty() {
                            None
                        } else {
                            Some(from_email)
                        },
                    },
                    date: e.date.clone(),
                    body: e.body.clone(),
                }
            })
            .collect(),
    }
}

fn apply_email_to_prepared(
    prepared: &mut PreparedConversation,
    email: &FetchedEmail,
) -> ConversationForSummary {
    prepared.conversation.emails.push(EmailEntry {
        from_formatted: normalize_inline_field(&format_address(&email.from_name, &email.from_addr)),
        to_formatted: normalize_inline_field(&format_recipient_list(&email.to)),
        cc_formatted: normalize_inline_field(&format_recipient_list(&email.cc)),
        bcc_formatted: normalize_inline_field(&format_recipient_list(&email.bcc)),
        date: normalize_inline_field(&email.date),
        subject: normalize_inline_field(&email.subject),
        body: std::mem::take(&mut prepared.clean_body),
    });
    prepared.conversation.participants = merge_participants(
        &prepared.conversation.participants,
        &extract_participants(email),
    );
    conversation_for_summary(&prepared.conversation)
}

fn finish_prepared_conversation(
    prepared: PreparedConversation,
    summary: Summary,
) -> Result<(String, bool), String> {
    let content = serialize_conversation(&prepared.conversation, Some(&summary));
    write_atomic(&prepared.path, &content, 0o600).map_err(|e| e.to_string())?;
    Ok((prepared.file_name, !prepared.existed))
}

pub fn add_email_to_conversation(
    data_dir: &Path,
    email: &FetchedEmail,
    mailbox_id: &str,
    mailbox_email: &str,
    summarizer: &dyn Fn(&ConversationForSummary) -> Summary,
    hint_file: Option<&str>,
) -> Result<(String, bool), String> {
    let mut prepared =
        prepare_email_conversation(data_dir, email, mailbox_id, mailbox_email, hint_file)?;
    let conv_for_summary = apply_email_to_prepared(&mut prepared, email);
    let summary = summarizer(&conv_for_summary);
    finish_prepared_conversation(prepared, summary)
}

/// Boxed awaitable summary used by the async conversation updater. The
/// fetcher supplies either an immediately-ready heuristic future or the
/// async LLM future; boxing keeps the public API object-safe.
pub type SummaryFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Summary> + Send + 'a>>;

/// Async conversation update with an awaitable summarizer. The per-file lock
/// is held while the summary future runs, preserving SPEC-017 write
/// serialization while allowing the LLM network wait to yield and cancel.
pub async fn add_email_to_conversation_async(
    data_dir: &Path,
    email: &FetchedEmail,
    mailbox_id: &str,
    mailbox_email: &str,
    summarizer: &(dyn Fn(&ConversationForSummary) -> SummaryFuture<'_> + Sync + '_),
    hint_file: Option<&str>,
) -> Result<(String, bool), String> {
    let mut prepared =
        prepare_email_conversation(data_dir, email, mailbox_id, mailbox_email, hint_file)?;
    let conv_for_summary = apply_email_to_prepared(&mut prepared, email);
    let summary = summarizer(&conv_for_summary).await;
    finish_prepared_conversation(prepared, summary)
}

pub fn list_conversations(data_dir: &Path) -> Vec<serde_json::Value> {
    let dir = data_dir.join("conversations");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut results: Vec<serde_json::Value> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".md") {
            continue;
        }
        let Ok(content) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let conv = deserialize_conversation(&content);
        let participants: Vec<String> = conv.participants.iter().map(format_participant).collect();
        let updated = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| {
                chrono::DateTime::<chrono::Utc>::from_timestamp(d.as_secs() as i64, 0)
                    .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        results.push(serde_json::json!({
            "file": name,
            "summary": conv.summary,
            "mailbox": conv.mailbox_email,
            "participants": participants,
            "updatedAt": updated,
        }));
    }
    results.sort_by(|a, b| {
        a["summary"]
            .as_str()
            .unwrap_or("")
            .cmp(b["summary"].as_str().unwrap_or(""))
    });
    results
}

/// Read a conversation by file name (with or without `.md`) or by summary
/// text. Summary lookup scans the directory: mailbox-salted names (SPEC-003
/// §3.2) are opaque, so the hash cannot be recomputed without a mailbox id.
pub fn show_conversation(data_dir: &Path, name: &str) -> Result<String, String> {
    let dir = conversations_dir(data_dir);
    let candidates: Vec<String> = if name.ends_with(".md") {
        vec![name.to_owned()]
    } else {
        vec![format!("{name}.md")]
    };
    for candidate in &candidates {
        // SPEC-004 §4.4: only system-generated conversation names reach the
        // filesystem directly. Summary-text lookup below remains available.
        if !is_valid_conversation_name(candidate) {
            continue;
        }
        let path = dir.join(candidate);
        if path.is_file() {
            return fs::read_to_string(&path).map_err(|e| e.to_string());
        }
    }
    // Summary-text lookup: match the stored summary (or its shortened form).
    let target = summarize_subject(name);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Err(format!("conversation not found: {name}"));
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let conv = deserialize_conversation(&content);
        if conv.summary == name || conv.summary == target {
            return Ok(content);
        }
    }
    Err(format!("conversation not found: {name}"))
}
