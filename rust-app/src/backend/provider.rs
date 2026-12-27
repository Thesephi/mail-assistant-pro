//! Provider registry (SPEC-002 §2.1, SPEC-012 §12.1) — a generic IMAP
//! provider umbrella.
//!
//! The fetcher never asks "is this Gmail?"; it asks the registry. Each
//! mailbox config's `provider` field selects a `ProviderSpec`; IMAP-extended
//! signals are requested only when the matching `ProviderFlags` bit is set.
//! Adding a provider is one `ProviderSpec` constant in [`registry()`] — the
//! drop-down, the email-domain detection heuristic (§12.2), and the fetcher
//! pick it up with zero fetcher-loop changes.
//!
//! Umbrella invariant (§12.1): every registered provider speaks IMAP over
//! TLS (port 993) and authenticates with the email address plus an
//! app-specific password — no OAuth, no vendor SDK.

/// Which IMAP-extended signals a provider supports (SPEC-002 §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderFlags {
    /// IMAP THREAD extension → conversation grouping (SPEC-002 §2.5).
    pub thread_id: bool,
    /// Label metadata → classifier input (SPEC-002 §2.4).
    pub labels: bool,
    /// Future: server-side housekeeping (move-to-archive).
    pub move_to_archive: bool,
    /// IMAP ID extension; unused today.
    pub id_command: bool,
}

/// Transport mode. Only TLS is ever permitted (SPEC-004).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMode {
    Required,
}

/// Authentication kind. Every provider uses an email + app password
/// (SPEC-012 §12.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    /// Password field name on the mailbox config ("appPassword").
    AppPassword,
}

/// One registered provider's connection + capability descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSpec {
    pub id: &'static str,
    /// Human-readable display name (proper noun, never translated). Unique
    /// across the registry — the GUI drop-down renders labels (§12.1).
    pub label: &'static str,
    pub host: &'static str,
    pub port: u16,
    pub tls: TlsMode,
    pub auth: AuthKind,
    pub flags: ProviderFlags,
    /// Email domains identifying this provider (§12.2, exact match).
    pub domains: &'static [&'static str],
}

const NO_FLAGS: ProviderFlags = ProviderFlags {
    thread_id: false,
    labels: false,
    move_to_archive: false,
    id_command: false,
};

/// Existing reference provider (SPEC-002 §2.1); flags unchanged.
pub const GMAIL: ProviderSpec = ProviderSpec {
    id: "gmail",
    label: "Gmail",
    host: "imap.gmail.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: ProviderFlags {
        thread_id: true,
        labels: true,
        move_to_archive: false,
        id_command: false,
    },
    domains: &["gmail.com", "googlemail.com"],
};

pub const LARK: ProviderSpec = ProviderSpec {
    id: "lark",
    label: "Lark Mail",
    host: "imap.larksuite.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["larkoffice.com", "larksuite.com"],
};

pub const FEISHU: ProviderSpec = ProviderSpec {
    id: "feishu",
    label: "Feishu Mail",
    host: "imap.feishu.cn",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["feishu.cn"],
};

pub const ICLOUD: ProviderSpec = ProviderSpec {
    id: "icloud",
    label: "iCloud Mail",
    host: "imap.mail.me.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["icloud.com", "me.com", "mac.com"],
};

pub const YAHOO: ProviderSpec = ProviderSpec {
    id: "yahoo",
    label: "Yahoo Mail",
    host: "imap.mail.yahoo.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &[
        "yahoo.com",
        "yahoo.co.uk",
        "yahoo.de",
        "yahoo.fr",
        "yahoo.ca",
        "yahoo.com.au",
        "ymail.com",
        "rocketmail.com",
    ],
};

pub const FASTMAIL: ProviderSpec = ProviderSpec {
    id: "fastmail",
    label: "Fastmail",
    host: "imap.fastmail.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["fastmail.com"],
};

pub const ZOHO: ProviderSpec = ProviderSpec {
    id: "zoho",
    label: "Zoho Mail",
    host: "imap.zoho.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["zoho.com"],
};

pub const GMXCOM: ProviderSpec = ProviderSpec {
    id: "gmxcom",
    label: "GMX (gmx.com)",
    host: "imap.gmx.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["gmx.com"],
};

pub const GMXNET: ProviderSpec = ProviderSpec {
    id: "gmxnet",
    label: "GMX (gmx.net)",
    host: "imap.gmx.net",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["gmx.net", "gmx.de"],
};

pub const MAILCOM: ProviderSpec = ProviderSpec {
    id: "mailcom",
    label: "Mail.com",
    host: "imap.mail.com",
    port: 993,
    tls: TlsMode::Required,
    auth: AuthKind::AppPassword,
    flags: NO_FLAGS,
    domains: &["mail.com"],
};

const PROVIDERS: &[ProviderSpec] = &[
    GMAIL, LARK, FEISHU, ICLOUD, YAHOO, FASTMAIL, ZOHO, GMXCOM, GMXNET, MAILCOM,
];

/// Known providers that are **not** IMAP-with-app-password connectable
/// (SPEC-012 §12.1). Detection-only: never a registry entry, never
/// connectable.
const KNOWN_UNSUPPORTED: &[&str] = &[
    "outlook.com",
    "hotmail.com",
    "live.com",
    "proton.me",
    "protonmail.com",
    "pm.me",
];

/// The registry table (SPEC-012 §12.1). **Order is binding**: it is the
/// drop-down order and the message order (deterministic snapshots).
pub fn registry() -> &'static [ProviderSpec] {
    PROVIDERS
}

/// Look up a provider by id. `None` → unsupported: the UI marks the mailbox
/// unsupported and the fetcher skips it with a classified error (SPEC-002 §2.1).
pub fn provider_spec(id: &str) -> Option<&'static ProviderSpec> {
    registry().iter().find(|p| p.id == id)
}

/// Providers offered in the add-mailbox drop-down (SPEC-001 §1.3).
pub fn supported_providers() -> Vec<&'static str> {
    registry().iter().map(|p| p.id).collect()
}

/// Signal query used by the fetcher/classifier (SPEC-002 §2.4/§2.5).
pub fn provider_supports(provider: &str, what: &str) -> bool {
    match provider_spec(provider) {
        Some(spec) => match what {
            "labels" => spec.flags.labels,
            "thread" => spec.flags.thread_id,
            _ => false,
        },
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Email-domain detection + shared resolution (SPEC-012 §12.2)
// ---------------------------------------------------------------------------

/// Outcome of the pure domain heuristic (`detect_provider`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainMatch {
    Supported(&'static ProviderSpec),
    /// Canonical lowercase domain from the known-unsupported map.
    KnownUnsupported(&'static str),
    Unknown,
}

/// One shared resolution result for the CLI, GUI, and deep-link paths
/// (SPEC-012 §12.2) — every surface agrees by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    /// Address has no `@` or an empty domain. Checked BEFORE any table lookup.
    InvalidEmail { input: String },
    /// Known-unsupported domain (`domain` = canonical lowercase map entry), or
    /// no explicit provider and detection returned Unknown (`domain` = the
    /// user's normalized domain, which may be any string).
    Unsupported { domain: String },
    /// Explicit provider contradicts the detected one (incl. cross-brand pairs
    /// such as `u@feishu.cn --provider lark` — rejected by the 1:1 domain
    /// rule). `domain` is the canonical matched registry domain, not the
    /// user's raw input.
    Mismatch { domain: String, given: String },
    /// Explicit id is not a registry entry.
    UnknownProviderId { id: String },
    /// Persisting the updated config failed (disk I/O or unavailable key
    /// material). Not a resolution outcome — the only error on this API that
    /// does not concern the email/provider pair.
    Persistence { message: String },
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProviderError::InvalidEmail { input } => {
                write!(f, "not a valid email address: {input}")
            }
            ProviderError::Unsupported { domain } => {
                write!(f, "Currently unsupported provider: {domain}")
            }
            ProviderError::Mismatch { domain, given } => {
                let detected = registry()
                    .iter()
                    .find(|p| p.domains.contains(&domain.as_str()))
                    .map_or("another provider", |p| p.id);
                write!(
                    f,
                    "email domain '{domain}' belongs to '{detected}'; --provider '{given}' conflicts"
                )
            }
            ProviderError::UnknownProviderId { id } => {
                write!(f, "unsupported provider '{id}'")
            }
            ProviderError::Persistence { message } => {
                write!(f, "failed to save configuration: {message}")
            }
        }
    }
}

impl std::error::Error for ProviderError {}

/// Normalize an address to its domain (SPEC-012 §12.2): trim, take the part
/// after the **last** `@`, strip **one** trailing `.`, lowercase.
/// `None` when there is no `@` or the domain is empty.
fn normalize_domain(email: &str) -> Option<String> {
    let email = email.trim();
    let (_, domain) = email.rsplit_once('@')?;
    let domain = domain
        .strip_suffix('.')
        .unwrap_or(domain)
        .to_ascii_lowercase();
    if domain.is_empty() {
        None
    } else {
        Some(domain)
    }
}

/// Pure domain heuristic (SPEC-012 §12.2): compile-time table lookup only —
/// no DNS, no network, no MX lookups (SPEC-004 keeps the outbound surface
/// IMAP + optional LLM). Exact, case-insensitive domain equality; no
/// subdomain/wildcard matching. The local part is irrelevant (plus-addressing
/// still detects the provider).
pub fn detect_provider(email: &str) -> DomainMatch {
    let Some(domain) = normalize_domain(email) else {
        return DomainMatch::Unknown;
    };
    if let Some(spec) = registry()
        .iter()
        .find(|p| p.domains.contains(&domain.as_str()))
    {
        return DomainMatch::Supported(spec);
    }
    if let Some(known) = KNOWN_UNSUPPORTED.iter().find(|d| **d == domain) {
        return DomainMatch::KnownUnsupported(known);
    }
    DomainMatch::Unknown
}

/// Shared resolution API (SPEC-012 §12.2), used by the CLI, the GUI, and the
/// deep-link path. Evaluation order (binding): normalize → no `@` / empty
/// domain ⇒ `InvalidEmail` (before any lookup) → explicit id not in registry
/// ⇒ `UnknownProviderId` → detection: `Supported` (same id ⇒ ok, different ⇒
/// `Mismatch`); `KnownUnsupported` ⇒ `Unsupported`; `Unknown` with an
/// explicit provider ⇒ that provider (custom-domain escape hatch);
/// `Unknown` without one ⇒ `Unsupported`.
pub fn resolve_provider(
    email: &str,
    explicit: Option<&str>,
) -> Result<&'static ProviderSpec, ProviderError> {
    let Some(domain) = normalize_domain(email) else {
        return Err(ProviderError::InvalidEmail {
            input: email.trim().to_owned(),
        });
    };
    let explicit_spec = match explicit {
        Some(id) => Some(
            provider_spec(id)
                .ok_or_else(|| ProviderError::UnknownProviderId { id: id.to_owned() })?,
        ),
        None => None,
    };
    match detect_provider(email) {
        DomainMatch::Supported(spec) => match explicit_spec {
            Some(explicit) if explicit.id != spec.id => Err(ProviderError::Mismatch {
                domain,
                given: explicit.id.to_owned(),
            }),
            _ => Ok(spec),
        },
        DomainMatch::KnownUnsupported(known) => Err(ProviderError::Unsupported {
            domain: known.to_owned(),
        }),
        DomainMatch::Unknown => match explicit_spec {
            Some(explicit) => Ok(explicit),
            None => Err(ProviderError::Unsupported { domain }),
        },
    }
}

// ---------------------------------------------------------------------------
// Multi-mailbox quota (SPEC-009 §9.1, SPEC-018)
// ---------------------------------------------------------------------------

/// Maximum number of *usable* mailboxes for this build.
///
/// The entry binary supplies the policy before dispatch; an unregistered
/// library consumer gets the default quota. No runtime tier detection.
pub fn mailbox_quota() -> usize {
    crate::hooks::mailbox_quota()
}

/// Whether the mailbox at `index` (config array order) is gated in this
/// build. Gated mailboxes are visible but never fetched/edited/removed
/// (SPEC-009 §9.1–9.3).
pub fn mailbox_is_gated(index: usize) -> bool {
    index >= mailbox_quota()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detected_id(email: &str) -> Option<&'static str> {
        match detect_provider(email) {
            DomainMatch::Supported(spec) => Some(spec.id),
            DomainMatch::KnownUnsupported(_) => Some("<known-unsupported>"),
            DomainMatch::Unknown => None,
        }
    }

    // SPEC-012 AC #1
    #[test]
    fn registry_has_exactly_ten_well_formed_entries() {
        let reg = registry();
        assert_eq!(reg.len(), 10);
        assert_eq!(
            reg.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![
                "gmail", "lark", "feishu", "icloud", "yahoo", "fastmail", "zoho", "gmxcom",
                "gmxnet", "mailcom"
            ]
        );
        for spec in reg {
            assert_eq!(spec.port, 993, "{}", spec.id);
            assert_eq!(spec.tls, TlsMode::Required, "{}", spec.id);
            assert_eq!(spec.auth, AuthKind::AppPassword, "{}", spec.id);
            assert!(!spec.domains.is_empty(), "{}", spec.id);
            assert!(!spec.label.is_empty(), "{}", spec.id);
        }
        // Labels are unique (the drop-down renders labels).
        for (i, a) in reg.iter().enumerate() {
            for b in &reg[i + 1..] {
                assert_ne!(a.label, b.label, "duplicate label {}", a.label);
            }
        }
        // Canonical hosts are pinned: the Lark server is imap.larksuite.com
        // (v0.5 user correction — imap.larkoffice.com also banners but is
        // NOT the canonical Lark IMAP server).
        let lark = reg.iter().find(|p| p.id == "lark").unwrap();
        assert_eq!(lark.host, "imap.larksuite.com");
        // Gmail flags unchanged from SPEC-002 §2.1.
        let gmail = reg.iter().find(|p| p.id == "gmail").unwrap();
        assert!(gmail.flags.thread_id);
        assert!(gmail.flags.labels);
        assert!(!gmail.flags.move_to_archive);
        assert!(!gmail.flags.id_command);
        for spec in &reg[1..] {
            assert_eq!(spec.flags, NO_FLAGS, "{}", spec.id);
        }
    }

    // SPEC-012 AC #2
    #[test]
    fn detect_provider_table() {
        let cases: &[(&str, &str)] = &[
            ("user@gmail.com", "gmail"),
            ("user+tag@GMAIL.COM", "gmail"),
            ("user@googlemail.com", "gmail"),
            ("user@gmail.com.", "gmail"),
            ("user@icloud.com", "icloud"),
            ("user@me.com", "icloud"),
            ("user@mac.com", "icloud"),
            ("user@yahoo.com", "yahoo"),
            ("user@yahoo.co.uk", "yahoo"),
            ("user@ymail.com", "yahoo"),
            ("user@larkoffice.com", "lark"),
            ("user@larksuite.com", "lark"),
            ("user@feishu.cn", "feishu"),
            ("user@zoho.com", "zoho"),
            ("user@fastmail.com", "fastmail"),
            ("user@gmx.com", "gmxcom"),
            ("user@gmx.de", "gmxnet"),
            ("user@gmx.net", "gmxnet"),
            ("user@mail.com", "mailcom"),
        ];
        for (email, id) in cases {
            assert_eq!(detected_id(email), Some(*id), "{email}");
        }
    }

    #[test]
    fn detect_known_unsupported_carries_canonical_domain() {
        for (email, canonical) in [
            ("user@outlook.com", "outlook.com"),
            ("user@HOTMAIL.com", "hotmail.com"),
            ("user@live.com", "live.com"),
            ("user@proton.me", "proton.me"),
            ("user@protonmail.com", "protonmail.com"),
            ("user@pm.me", "pm.me"),
        ] {
            assert_eq!(
                detect_provider(email),
                DomainMatch::KnownUnsupported(canonical),
                "{email}"
            );
        }
    }

    #[test]
    fn detect_unknown_domains_and_invalid_inputs() {
        for email in [
            "user@aol.com",
            "user@mycompany.com",
            "user@mail.yahoo.com", // no subdomain/wildcard matching
            "not-an-email",
            "",
        ] {
            assert_eq!(detect_provider(email), DomainMatch::Unknown, "{email}");
        }
    }

    // SPEC-012 AC #3
    #[test]
    fn resolve_invalid_email_is_checked_first() {
        for email in ["", "not-an-email", "user@", "  "] {
            let err = resolve_provider(email, Some("gmail")).unwrap_err();
            assert!(
                matches!(err, ProviderError::InvalidEmail { .. }),
                "{email}: {err:?}"
            );
            assert!(resolve_provider(email, None).is_err());
        }
        assert_eq!(
            resolve_provider("not-an-email", None).unwrap_err(),
            ProviderError::InvalidEmail {
                input: "not-an-email".into()
            }
        );
    }

    #[test]
    fn resolve_unknown_provider_id() {
        assert_eq!(
            resolve_provider("user@gmail.com", Some("banana")).unwrap_err(),
            ProviderError::UnknownProviderId {
                id: "banana".into()
            }
        );
    }

    #[test]
    fn resolve_uses_detection_without_explicit() {
        assert_eq!(resolve_provider("u@icloud.com", None).unwrap().id, "icloud");
        assert_eq!(
            resolve_provider("u@outlook.com", None).unwrap_err(),
            ProviderError::Unsupported {
                domain: "outlook.com".into()
            }
        );
        assert_eq!(
            resolve_provider("u@mycompany.com", None).unwrap_err(),
            ProviderError::Unsupported {
                domain: "mycompany.com".into()
            }
        );
    }

    #[test]
    fn resolve_explicit_matching_detection_is_ok() {
        assert_eq!(
            resolve_provider("u@gmail.com", Some("gmail")).unwrap().id,
            "gmail"
        );
    }

    #[test]
    fn resolve_mismatch_is_reported_with_canonical_domain() {
        assert_eq!(
            resolve_provider("u@GMAIL.com", Some("yahoo")).unwrap_err(),
            ProviderError::Mismatch {
                domain: "gmail.com".into(),
                given: "yahoo".into()
            }
        );
        // Cross-brand pairs are rejected by the 1:1 domain rule.
        assert_eq!(
            resolve_provider("u@feishu.cn", Some("lark")).unwrap_err(),
            ProviderError::Mismatch {
                domain: "feishu.cn".into(),
                given: "lark".into()
            }
        );
    }

    #[test]
    fn resolve_explicit_escapes_unknown_domain() {
        assert_eq!(
            resolve_provider("u@mycompany.com", Some("fastmail"))
                .unwrap()
                .id,
            "fastmail"
        );
    }

    // SPEC-012 AC #9 (registry lookup half)
    #[test]
    fn icloud_host_lookup() {
        let spec = provider_spec("icloud").unwrap();
        assert_eq!(
            format!("{}:{}", spec.host, spec.port),
            "imap.mail.me.com:993"
        );
        assert!(provider_spec("").is_none());
    }
}
