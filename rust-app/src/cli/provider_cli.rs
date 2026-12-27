//! Shared provider-resolution mapping for mutating CLI commands
//! (SPEC-012 §12.5 / SPEC-006 §6.4).

use crate::backend::provider;
use crate::cli::{CliError, fail};

/// Registry ids in deterministic `registry()` order (SPEC-012 §12.5).
fn supported_ids() -> String {
    provider::supported_providers().join(", ")
}

/// Map a shared backend resolution error onto the stable CLI contract
/// (SPEC-006 §6.4). Messages never contain credential material (SPEC-004).
pub fn fail_resolution(error: provider::ProviderError) -> ! {
    let supported = supported_ids();
    match error {
        provider::ProviderError::Unsupported { .. }
        | provider::ProviderError::UnknownProviderId { .. } => fail(
            CliError::UnsupportedProvider,
            format!("{error}. Supported providers: {supported}"),
        ),
        provider::ProviderError::Mismatch { .. } => fail(
            CliError::ProviderMismatch,
            format!("{error}. Supported providers: {supported}"),
        ),
        provider::ProviderError::InvalidEmail { .. }
        | provider::ProviderError::Persistence { .. } => fail(CliError::Backend, error.to_string()),
    }
}

/// Resolve one (email, explicit provider id) pair. With no explicit id, an
/// `Unknown` custom domain preserves the existing registered provider
/// (SPEC-012 §12.4); an unconfigured mailbox fails as unsupported.
pub fn resolve_for_mutation(
    email: &str,
    explicit: Option<&str>,
    existing_provider: Option<&str>,
) -> Result<&'static provider::ProviderSpec, provider::ProviderError> {
    match explicit {
        Some(id) => provider::resolve_provider(email, Some(id)),
        None => match provider::detect_provider(email) {
            provider::DomainMatch::Supported(spec) => Ok(spec),
            provider::DomainMatch::KnownUnsupported(domain) => {
                Err(provider::ProviderError::Unsupported {
                    domain: domain.to_owned(),
                })
            }
            provider::DomainMatch::Unknown => {
                let existing = existing_provider.unwrap_or_default();
                provider::provider_spec(existing).ok_or_else(|| {
                    provider::ProviderError::Unsupported {
                        domain: normalized_domain(email),
                    }
                })
            }
        },
    }
}

/// Stable unsupported-domain value for the fallback failure above.
fn normalized_domain(email: &str) -> String {
    let domain = email.trim().rsplit_once('@').map_or("", |(_, d)| d);
    domain
        .strip_suffix('.')
        .unwrap_or(domain)
        .to_ascii_lowercase()
}

/// Required args after quota gating but before provider resolution and any
/// mutation (SPEC-012 §12.5).
pub fn require_add_args(email: &str, app_password: &str) {
    if email.trim().is_empty() || app_password.trim().is_empty() {
        fail(
            CliError::Backend,
            "email and app-password are required".to_owned(),
        );
    }
}
