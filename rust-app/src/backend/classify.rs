//! Importance classification — parity with SPEC-002 §2.4.
//!
//! Signal layers, in evaluation order: (1) bulk-mail headers
//! (`List-Unsubscribe`, `List-Id`, `Precedence: bulk|junk|list`) — explicit
//! sender declarations, deterministic; (2) provider signals (Gmail category
//! labels); (3) keyword/domain heuristics as the fallback.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportanceCategory {
    Important,
    Advertisement,
    Social,
    Other,
}

/// Provider capability query — delegates to the provider registry
/// (SPEC-002 §2.1): the fetcher requests signals only when the registry
/// declares support, else heuristics apply.
pub fn provider_supports(provider: &str, what: &str) -> bool {
    super::provider::provider_supports(provider, what)
}

/// Bulk-mail header signals (SPEC-002 §2.4 layer 1), as extracted by
/// `mime::parse_headers`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkSignals {
    pub list_unsubscribe: bool,
    pub list_id: bool,
    pub precedence_bulk: bool,
    pub precedence_list: bool,
}

impl BulkSignals {
    /// Explicit automated/bulk intent → advertisement (discard). These are
    /// sender declarations, so they win over labels and heuristics.
    pub fn is_advertisement(&self) -> bool {
        self.list_unsubscribe || self.precedence_bulk
    }

    /// Mailing-list mail that *may* be a discussion the user cares about
    /// → `other` (tracked, low-importance; the second stage decides later).
    pub fn is_listish(&self) -> bool {
        self.list_id || self.precedence_list
    }
}

/// Classify one message. Bulk-mail headers are the strongest signal
/// (SPEC-002 §2.4 layer 1); Gmail labels next; heuristics are the fallback.
pub fn classify_email(
    labels: Option<&[String]>,
    provider: &str,
    subject: &str,
    from: &str,
) -> ImportanceCategory {
    classify_email_with_bulk(labels, provider, subject, from, &BulkSignals::default())
}

/// Classify one message including its bulk-mail header signals
/// (SPEC-002 §2.4). Layer 1 is checked before provider labels: a
/// `List-Unsubscribe` declaration is the sender's own statement of bulk
/// intent and must not be overridden by a label category.
pub fn classify_email_with_bulk(
    labels: Option<&[String]>,
    provider: &str,
    subject: &str,
    from: &str,
    bulk: &BulkSignals,
) -> ImportanceCategory {
    if bulk.is_advertisement() {
        return ImportanceCategory::Advertisement;
    }
    if bulk.is_listish() {
        // A mailing list is not automatically junk: track as `other` and
        // let the second-stage classifier decide (SPEC-002 §2.4 layer 1).
        return ImportanceCategory::Other;
    }
    if provider == "gmail" {
        let Some(labels) = labels.filter(|l| !l.is_empty()) else {
            return classify_by_heuristics(subject, from);
        };
        if labels.iter().any(|l| l == "CATEGORY_PROMOTIONS") {
            return ImportanceCategory::Advertisement;
        }
        if labels.iter().any(|l| l == "CATEGORY_SOCIAL") {
            return ImportanceCategory::Social;
        }
        if labels
            .iter()
            .any(|l| l == r"\Important" || l == "IMPORTANT")
        {
            return ImportanceCategory::Important;
        }
        if labels.iter().any(|l| l == "PRIMARY") {
            return ImportanceCategory::Important;
        }
        if labels.iter().any(|l| l == "CATEGORY_UPDATES") {
            return ImportanceCategory::Other;
        }
    }
    classify_by_heuristics(subject, from)
}

/// Word-boundary containment: `needle` occurs in `hay` delimited by
/// non-alphanumeric characters (or the string edges). Plain substring
/// matching on short keywords discards legitimate mail ("Q4 sales report"
/// is not a "sale" advertisement, and an address like
/// `user@linkedin.com.evil.example` is not a social domain), so keywords
/// match whole words and sender domains match exactly (SPEC-002 §2.4 —
/// classification rules live in this module and may be updated
/// independently).
fn contains_word(hay: &str, needle: &str) -> bool {
    let mut from = 0usize;
    while let Some(rel) = hay[from..].find(needle) {
        let start = from + rel;
        let end = start + needle.len();
        let before_ok = start == 0
            || !hay[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
        let after_ok =
            end >= hay.len() || !hay[end..].chars().next().is_some_and(char::is_alphanumeric);
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Heuristic fallback: subject keywords, then sender domains
/// (legacy `classifyByHeuristics`).
fn classify_by_heuristics(subject: &str, from: &str) -> ImportanceCategory {
    let subject_lower = subject.to_lowercase();
    let from_lower = from.to_lowercase();

    const AD_KEYWORDS: &[&str] = &[
        "unsubscribe",
        "newsletter",
        "promo",
        "promotion",
        "discount",
        "offer",
        "sale",
        "advertising",
        "marketing",
        "sponsored",
        "deal of the day",
        "limited time",
        "buy now",
        "free trial",
    ];
    for kw in AD_KEYWORDS {
        if contains_word(&subject_lower, kw) {
            return ImportanceCategory::Advertisement;
        }
    }

    const SOCIAL_KEYWORDS: &[&str] = &[
        "invited you",
        "connected with you",
        "mentioned you",
        "liked your",
        "new follower",
        "followed you",
        "new connection",
    ];
    for kw in SOCIAL_KEYWORDS {
        if contains_word(&subject_lower, kw) {
            return ImportanceCategory::Social;
        }
    }

    const SOCIAL_DOMAINS: &[&str] = &[
        "linkedin.com",
        "facebookmail.com",
        "twitter.com",
        "instagram.com",
        "pinterest.com",
        "snapchat.com",
    ];
    // Exact sender-domain match: the part after the last `@`, compared
    // whole — a substring match let lookalike domains through.
    let sender_domain = from_lower.rsplit_once('@').map_or("", |(_, d)| d);
    for domain in SOCIAL_DOMAINS {
        if sender_domain == *domain {
            return ImportanceCategory::Social;
        }
    }

    ImportanceCategory::Important
}
