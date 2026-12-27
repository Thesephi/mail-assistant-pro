//! Process-lifetime tier policy seam.
//!
//! The executing binary supplies one policy before dispatch; policy readers
//! use process-static state so the GUI, CLI, and daemon agree. A public
//! library caller registered none yet, reads still return the free default
//! and remain safe.

use std::fmt;
use std::sync::OnceLock;

/// Tier-specific policy values (SPEC-009 §9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierPolicy {
    /// Maximum number of usable mailboxes.
    pub mailbox_quota: usize,
}

impl TierPolicy {
    /// Unregistered/default plan: one usable mailbox.
    pub const FREE: Self = Self { mailbox_quota: 1 };

    /// No mailbox quota.
    pub const UNLIMITED: Self = Self {
        mailbox_quota: usize::MAX,
    };
}

/// Error returned by [`install_policy`] when policy was already registered.
#[derive(Debug)]
pub struct PolicyAlreadyInstalled;

impl fmt::Display for PolicyAlreadyInstalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("tier policy was already installed")
    }
}

impl std::error::Error for PolicyAlreadyInstalled {}

static POLICY: OnceLock<TierPolicy> = OnceLock::new();

/// Install a policy exactly once, before application dispatch.
pub fn install_policy(policy: TierPolicy) -> Result<(), PolicyAlreadyInstalled> {
    POLICY.set(policy).map_err(|_| PolicyAlreadyInstalled)
}

/// Install the default policy before a public entry point dispatches.
pub fn install_default_policy() -> Result<(), PolicyAlreadyInstalled> {
    install_policy(TierPolicy::FREE)
}

/// The registered mailbox quota, or [`TierPolicy::FREE`] when unregistered.
pub fn mailbox_quota() -> usize {
    POLICY.get().map_or(1, |policy| policy.mailbox_quota)
}
