//! `config --field <field>` — deep-link GUI launcher (SPEC-006 §6.13).
//!
//! Opens the egui GUI at a focused single-field config view. The agent uses
//! this to let the user enter credentials through the native form rather than
//! typing them into chat.

/// Supported field identifiers for deep-link config views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum FieldName {
    Email,
    AppPassword,
}

impl FieldName {
    pub fn as_str(self) -> &'static str {
        match self {
            FieldName::Email => "email",
            FieldName::AppPassword => "app-password",
        }
    }

    /// Convert to the internal UI type.
    pub fn into_deep_link(self) -> crate::ui::DeepLinkField {
        match self {
            FieldName::Email => crate::ui::DeepLinkField::Email,
            FieldName::AppPassword => crate::ui::DeepLinkField::AppPassword,
        }
    }
}

pub fn run(field: FieldName) {
    // No session gate: per SPEC-006 §6.4 the GUI operates without a session
    // token, and gating the deep-link launcher behind the 12h CLI session
    // broke the agent's config flow whenever the token expired (the window
    // never opened; the JSON error was the only signal). The GUI is a local
    // surface — launching it requires shell access, i.e. machine ownership.
    let deep_link = field.into_deep_link();

    if let Err(e) = crate::app::run_gui_deep_link(deep_link) {
        eprintln!("GUI error: {e}");
        std::process::exit(1);
    }
    // The GUI exits 0 on success (user confirmed the value).
}
