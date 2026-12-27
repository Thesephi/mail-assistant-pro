//! OS platform adapters (SPEC-010).
//!
//! This module is the only place where OS-specific UI surfaces live.
//! Tray/menu-bar code must not leak `cfg(target_os)` into `app.rs`,
//! `ui/`, `state.rs`, or `backend/` (enforced by `make all`).

pub mod tray;
