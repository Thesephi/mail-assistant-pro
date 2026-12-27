//! MIME parsing via the `mail-parser` crate (SPEC-006 §6.6).
//!
//! The fetcher hands us `BODY.PEEK[HEADER]` bytes plus the raw
//! `BODY.PEEK[TEXT]` part content. Headers are parsed with mail-parser
//! (which decodes RFC 2047 encoded-words); the text part goes through the
//! tracker's body cleaner (QP / entity / boundary artifacts) in `tracker.rs`.

use mail_parser::{AddressList, MessageParser};

/// A parsed message's extractable fields (SPEC-002 §2.3).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedMail {
    pub subject: String,
    pub from_name: String,
    pub from_addr: String,
    pub to: Vec<(String, String)>,
    /// Cc recipients (SPEC-016 §16.2).
    pub cc: Vec<(String, String)>,
    /// Bcc recipients, present only when the server supplied that header.
    pub bcc: Vec<(String, String)>,
    pub date: String,
    pub message_id: String,
    /// Direct parent message (last `In-Reply-To` value), thread
    /// identifiers without angle brackets (SPEC-002 §2.5).
    pub in_reply_to: Option<String>,
    /// Full `References` chain, root-first, angle brackets stripped.
    pub references: Vec<String>,
    /// `List-Unsubscribe` header present (RFC 2369 / RFC 8058) — explicit
    /// bulk-mail declaration (SPEC-002 §2.4 signal layer 1).
    pub list_unsubscribe: bool,
    /// `List-Id` header present — mailing-list declaration (may be a
    /// discussion the user cares about → `other`, not advertisement).
    pub list_id: bool,
    /// `Precedence: bulk` / `Precedence: junk` — automated bulk mail.
    pub precedence_bulk: bool,
    /// `Precedence: list` — mailing-list mail (→ `other`).
    pub precedence_list: bool,
}

fn list_to_pairs(list: Option<AddressList>) -> Vec<(String, String)> {
    let Some(list) = list else {
        return Vec::new();
    };
    // `mailboxes()` flattens group members, so a To/Cc/Bcc group contributes
    // its real mailboxes instead of a nameless group placeholder (SPEC-016).
    list.mailboxes()
        .map(|mb| {
            (
                mb.name().unwrap_or_default().to_owned(),
                mb.address().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// Parse the message header block. `text` is the raw BODY.PEEK[TEXT]
/// content, kept out of this parse (cleaned downstream).
pub fn parse_headers(header_bytes: &[u8]) -> ParsedMail {
    let mut mail = ParsedMail::default();
    let Some(message) = MessageParser::new().parse_headers(header_bytes) else {
        return mail;
    };

    mail.subject = message.subject().unwrap_or_default().to_owned();
    mail.message_id = message
        .message_id()
        .unwrap_or_default()
        .trim_matches(|c| c == '<' || c == '>')
        .to_owned();

    if let Some(mb) = message.from().and_then(|l| l.mailboxes().next()) {
        mail.from_name = mb.name().unwrap_or_default().to_owned();
        mail.from_addr = mb.address().unwrap_or_default().to_owned();
    }
    mail.to = list_to_pairs(message.to());
    mail.cc = list_to_pairs(message.cc());
    mail.bcc = list_to_pairs(message.bcc());

    mail.in_reply_to = message
        .in_reply_to()
        .and_then(|l| l.last().map(str::to_owned));
    mail.references = message
        .references()
        .map(|l| {
            l.iter()
                .map(|id| id.trim_matches(|c| c == '<' || c == '>').to_owned())
                .collect()
        })
        .unwrap_or_default();

    // Bulk-mail signals (SPEC-002 §2.4): explicit sender declarations.
    mail.list_unsubscribe = message.headers().list_unsubscribe().is_some();
    mail.list_id = message.headers().list_id().is_some();
    let precedence = message
        .headers()
        .value("precedence")
        .as_ref()
        .and_then(|v| v.as_text())
        .map(|v| v.trim().to_lowercase())
        .unwrap_or_default();
    mail.precedence_bulk = matches!(precedence.as_str(), "bulk" | "junk");
    mail.precedence_list = precedence == "list";

    if let Some(dt) = message.date() {
        // Normalize to a UTC ISO-8601 instant, e.g. 2026-11-15T10:30:00Z.
        match chrono::DateTime::parse_from_rfc3339(&dt.to_rfc3339()) {
            Ok(parsed) => {
                mail.date = parsed
                    .with_timezone(&chrono::Utc)
                    .format("%Y-%m-%dT%H:%M:%SZ")
                    .to_string();
            }
            Err(_) => mail.date = dt.to_rfc3339(),
        }
    }
    mail
}

/// A fully assembled message: parsed headers plus the cleaned text body.
pub struct ParsedMessage {
    pub inner: ParsedMail,
    pub body: String,
}

impl ParsedMessage {
    pub fn subject(&self) -> &str {
        &self.inner.subject
    }
    pub fn sender_name(&self) -> &str {
        &self.inner.from_name
    }
    pub fn sender_addr(&self) -> &str {
        &self.inner.from_addr
    }
    pub fn to(&self) -> &[(String, String)] {
        &self.inner.to
    }
    pub fn cc(&self) -> &[(String, String)] {
        &self.inner.cc
    }
    pub fn bcc(&self) -> &[(String, String)] {
        &self.inner.bcc
    }
    pub fn date(&self) -> &str {
        &self.inner.date
    }
    pub fn message_id(&self) -> &str {
        &self.inner.message_id
    }
    pub fn in_reply_to(&self) -> Option<&str> {
        self.inner.in_reply_to.as_deref()
    }
    pub fn references(&self) -> &[String] {
        &self.inner.references
    }
    pub fn body(&self) -> &str {
        &self.body
    }
}

/// Select the first non-empty `text/plain` leaf in MIME order, falling back
/// to the first non-empty `text/html` leaf (SPEC-016 §16.1). Attachments and
/// non-text parts are not selected.
pub fn select_body(message: Option<&mail_parser::Message<'_>>) -> Option<String> {
    let message = message?;
    // `text_bodies()` preserves MIME order and includes every text/plain leaf.
    // Select the first non-empty one before considering HTML (SPEC-016 §16.1).
    message
        .text_bodies()
        .map(|text| text.trim().to_owned())
        .find(|text| !text.is_empty())
        .or_else(|| {
            message
                .html_bodies()
                .map(|html| html.trim().to_owned())
                .find(|html| !html.is_empty())
        })
}

/// Remove a deterministic trailing signature block (SPEC-016 §16.1). The
/// heuristic preserves the whole body when the boundary is missing, has no
/// following lines, has more than 10 following lines, or would remove all
/// retained content.
pub fn strip_trailing_signature(body: &str) -> String {
    const MAX_SIGNATURE_LINES: usize = 10;
    let lines: Vec<&str> = body.lines().collect();
    let boundary = lines.iter().position(|line| {
        let trimmed = line.trim();
        trimmed == "--"
            || trimmed.starts_with("-- ")
            || trimmed.starts_with("— ")
            || trimmed.starts_with("Sent from ")
            || trimmed.starts_with("Get Outlook for ")
            || trimmed == "Regards,"
            || trimmed == "Thanks,"
    });
    let Some(start) = boundary else {
        return body.trim().to_owned();
    };
    let following = lines.len().saturating_sub(start + 1);
    if following == 0 || following > MAX_SIGNATURE_LINES {
        return body.trim().to_owned();
    }
    let retained = lines[..start].join("\n");
    if retained.trim().is_empty() {
        body.trim().to_owned()
    } else {
        retained.trim().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipient_groups_contribute_their_mailboxes() {
        let message = mail_parser::MessageParser::new()
            .parse(b"To: Friends:\r\n  Alice <alice@example.com>, Bob <bob@example.com>;\r\n\r\nbody\r\n")
            .expect("parse");
        let headers = super::parse_headers(
            b"To: Friends:\r\n  Alice <alice@example.com>, Bob <bob@example.com>;\r\n",
        );
        assert_eq!(headers.to.len(), 2);
        assert!(
            headers
                .to
                .contains(&("Alice".to_owned(), "alice@example.com".to_owned()))
        );
        assert!(
            headers
                .to
                .contains(&("Bob".to_owned(), "bob@example.com".to_owned()))
        );
        let _ = message;
    }

    #[test]
    fn first_non_empty_plain_part_wins_before_later_html() {
        let raw = b"MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=outer\r\n\r\n--outer\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n \r\n--outer\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nsecond plain\r\n--outer\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html>html</html>\r\n--outer--\r\n";
        let message = mail_parser::MessageParser::new().parse(raw).expect("parse");
        assert_eq!(
            super::select_body(Some(&message)).as_deref(),
            Some("second plain")
        );
    }

    #[test]
    fn signature_strips_only_short_trailing_block() {
        let body = "Body paragraph.\n\n--\nAlice\nAcme\n";
        assert_eq!(strip_trailing_signature(body), "Body paragraph.");
    }

    #[test]
    fn signature_preserves_long_or_empty_tail() {
        let long = format!("Body\n--\n{}\n", "line\n".repeat(11));
        assert_eq!(strip_trailing_signature(&long), long.trim());
        assert_eq!(strip_trailing_signature("Body\n--"), "Body\n--");
        assert_eq!(strip_trailing_signature("--\nAlice"), "--\nAlice");
    }
}
