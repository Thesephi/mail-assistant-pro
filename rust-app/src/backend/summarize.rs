//! Heuristic summarizer — parity with SPEC-005 §5.4.
//!
//! Always available, no external calls. The LLM variant lives in `llm.rs`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SummaryStatus {
    Open,
    Resolved,
    #[serde(rename = "on-hold")]
    OnHold,
    Other,
}

impl SummaryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SummaryStatus::Open => "open",
            SummaryStatus::Resolved => "resolved",
            SummaryStatus::OnHold => "on-hold",
            SummaryStatus::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailForSummary {
    pub from: ParticipantInfo,
    pub date: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationForSummary {
    pub subject: String,
    pub participants: Vec<ParticipantInfo>,
    pub emails: Vec<EmailForSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub topic: String,
    pub status: SummaryStatus,
    pub decisions: Vec<String>,
    pub action_items: Vec<String>,
    pub open_questions: Vec<String>,
    pub short_summary: String,
}

const HEURISTIC_TOPIC_MAX_CHARS: usize = 500;
const HEURISTIC_ITEM_MAX_CHARS: usize = 1_000;
const HEURISTIC_SHORT_MAX_CHARS: usize = 2_000;

fn normalize_heuristic_field(value: &str) -> String {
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

fn clamp_heuristic_field(value: &str, max_chars: usize) -> String {
    let normalized = normalize_heuristic_field(value);
    if normalized.chars().count() <= max_chars {
        return normalized;
    }
    normalized.chars().take(max_chars).collect()
}

fn clamp_heuristic_items(items: Vec<String>, max_chars: usize) -> Vec<String> {
    items
        .into_iter()
        .take(20)
        .map(|item| clamp_heuristic_field(&item, max_chars))
        .collect()
}

/// The heuristic summarizer (SPEC-005 §5.4). Valid output is guaranteed:
/// non-empty `topic` and `short_summary` when the conversation has text, and
/// every field stays within the SPEC-016 §16.5 durable storage limits.
pub fn heuristic_summarize(conversation: &ConversationForSummary) -> Summary {
    let all_bodies = conversation
        .emails
        .iter()
        .map(|e| e.body.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");

    let topic = if conversation.subject.trim().is_empty() {
        "Untitled".to_owned()
    } else {
        clamp_heuristic_field(&conversation.subject, HEURISTIC_TOPIC_MAX_CHARS)
    };
    let status = detect_status(&all_bodies);
    let sentences = split_into_sentences(&all_bodies);
    let short_summary = build_short_summary(&sentences, &conversation.emails);

    let short_summary = clamp_heuristic_field(&short_summary, HEURISTIC_SHORT_MAX_CHARS);
    Summary {
        topic,
        status,
        decisions: clamp_heuristic_items(extract_decisions(&sentences), HEURISTIC_ITEM_MAX_CHARS),
        action_items: clamp_heuristic_items(
            extract_action_items(&sentences, &conversation.emails),
            HEURISTIC_ITEM_MAX_CHARS,
        ),
        open_questions: clamp_heuristic_items(
            extract_open_questions(&sentences),
            HEURISTIC_ITEM_MAX_CHARS,
        ),
        short_summary: if short_summary.is_empty() {
            "No summary available.".to_owned()
        } else {
            short_summary
        },
    }
}

fn detect_status(text: &str) -> SummaryStatus {
    let lower = text.to_lowercase();
    const RESOLUTION: &[&str] = &[
        "resolved",
        "closed",
        "done",
        "thanked",
        "thank you",
        "thanks",
        "will do",
        "handled",
        "settled",
    ];
    for kw in RESOLUTION {
        if lower.contains(kw) {
            return SummaryStatus::Resolved;
        }
    }
    const HOLD: &[&str] = &["on hold", "on-hold", "paused", "waiting", "pending"];
    for kw in HOLD {
        if lower.contains(kw) {
            return SummaryStatus::OnHold;
        }
    }
    SummaryStatus::Open
}

fn split_into_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    for line in text.replace("\r\n", "\n").lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.ends_with('.') || trimmed.ends_with('!') || trimmed.ends_with('?') {
            sentences.push(trimmed.to_owned());
            continue;
        }
        // No terminal punctuation: split between sentence-final punctuation.
        let mut start = 0usize;
        let chars: Vec<char> = trimmed.chars().collect();
        for (i, c) in chars.iter().enumerate() {
            if matches!(c, '.' | '!' | '?') && i + 1 < chars.len() && chars[i + 1].is_whitespace() {
                let part: String = chars[start..=i].iter().collect();
                let part = part.trim();
                if !part.is_empty() {
                    sentences.push(part.to_owned());
                }
                start = i + 1;
            }
        }
        let rest: String = chars[start..].iter().collect();
        let rest = rest.trim();
        if !rest.is_empty() {
            sentences.push(rest.to_owned());
        }
    }
    sentences
}

fn extract_decisions(sentences: &[String]) -> Vec<String> {
    const KEYWORDS: &[&str] = &[
        "agreed",
        "decided",
        "confirmed",
        "approved",
        "will",
        "must",
        "shall",
    ];
    let mut results = Vec::new();
    for sentence in sentences {
        let lower = sentence.to_lowercase();
        if KEYWORDS.iter().any(|kw| lower.contains(kw)) {
            results.push(sentence.trim().to_owned());
            if results.len() >= 3 {
                break;
            }
        }
    }
    results
}

fn extract_action_items(sentences: &[String], emails: &[EmailForSummary]) -> Vec<String> {
    let mut results = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    let participant_names: Vec<String> = emails
        .iter()
        .filter_map(|e| e.from.name.as_deref())
        .map(|n| n.to_lowercase())
        .collect();
    // Pre-compile the per-participant name patterns (SPEC-005 §5.4 patterns).
    let name_patterns: Vec<(regex::Regex, regex::Regex)> = participant_names
        .iter()
        .map(|name| {
            (
                regex::Regex::new(&format!("{}\\s+to\\s+[a-z]", regex::escape(name))).unwrap(),
                regex::Regex::new(&format!("{}\\s+will\\s+[a-z]", regex::escape(name))).unwrap(),
            )
        })
        .collect();
    let ill_re = regex::Regex::new(r#"i'll\s+[a-z]"#).unwrap();

    for sentence in sentences {
        let trimmed = sentence.trim();
        let lower = trimmed.to_lowercase();
        if seen.contains(&lower) {
            continue;
        }
        let matched = lower.starts_with("please ")
            || name_patterns
                .iter()
                .any(|(to, will)| to.is_match(&lower) || will.is_match(&lower))
            || ill_re.is_match(&lower);
        if matched {
            results.push(trimmed.to_owned());
            seen.insert(lower);
            if results.len() >= 3 {
                break;
            }
        }
    }
    results
}
fn extract_open_questions(sentences: &[String]) -> Vec<String> {
    const MARKERS: &[&str] = &[
        "should we",
        "not sure",
        "pending",
        "needs",
        "whether",
        "if we",
        "how should",
        "what if",
        "any thoughts",
        "does anyone",
    ];
    let mut results = Vec::new();
    for sentence in sentences {
        let lower = sentence.to_lowercase();
        if lower.contains('?') || MARKERS.iter().any(|m| lower.contains(m)) {
            results.push(sentence.trim().to_owned());
            if results.len() >= 3 {
                break;
            }
        }
    }
    results
}

fn build_short_summary(sentences: &[String], emails: &[EmailForSummary]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    let add = |parts: &mut Vec<String>, seen: &mut std::collections::HashSet<String>, s: &str| {
        let normalized: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.len() > 10 && !seen.contains(&normalized) {
            seen.insert(normalized.clone());
            parts.push(normalized);
        }
    };

    if let Some(first) = emails.first() {
        for s in split_into_sentences(&first.body) {
            add(&mut parts, &mut seen, &s);
            if !parts.is_empty() {
                break;
            }
        }
    }
    if let Some(last) = emails.last() {
        let last_sentences = split_into_sentences(&last.body);
        for s in last_sentences.iter().rev() {
            add(&mut parts, &mut seen, s);
            if parts.len() >= 2 {
                break;
            }
        }
    }
    for s in sentences {
        let lower = s.to_lowercase();
        let interesting = ["will", "agreed", "decided", "action", "pending", "whether"]
            .iter()
            .any(|kw| lower.contains(kw));
        if interesting && parts.len() < 3 {
            add(&mut parts, &mut seen, s);
        }
        if parts.len() >= 3 {
            break;
        }
    }
    parts.into_iter().take(3).collect::<Vec<_>>().join(" ")
}

#[test]
fn heuristic_summary_respects_storage_limits() {
    let conversation = ConversationForSummary {
        subject: "x".repeat(1000),
        participants: Vec::new(),
        emails: vec![EmailForSummary {
            from: ParticipantInfo {
                name: None,
                email: None,
            },
            date: "2026-12-26T00:00:00Z".to_owned(),
            body: "Please do the thing. ".repeat(1000),
        }],
    };
    let summary = heuristic_summarize(&conversation);
    assert!(summary.topic.chars().count() <= 500);
    assert!(summary.short_summary.chars().count() <= 2000);
    assert!(summary.decisions.iter().all(|s| s.chars().count() <= 1000));
    assert!(
        summary
            .action_items
            .iter()
            .all(|s| s.chars().count() <= 1000)
    );
    assert!(
        summary
            .open_questions
            .iter()
            .all(|s| s.chars().count() <= 1000)
    );
}
