//! egui views (SPEC-006 §6.5): mailbox management, config, titlebar,
//! and deep-link single-field config views.

mod config_view;
mod deep_link;
mod mailbox_view;

pub use config_view::ConfigView;
pub use deep_link::show as deep_link_show;
pub use mailbox_view::MailboxesView;

/// Schedule input widget (SPEC-001 §1.3): fractional hours with a 0.05 floor.
/// Drag speed is 0.05 h (3 min) per step; holding Shift slows it 5×.
pub fn schedule_drag(value: &mut f64) -> egui::DragValue<'_> {
    egui::DragValue::new(value)
        .range(config::MIN_SCHEDULE_HOURS..=100000.0)
        .speed(0.05)
        .max_decimals(2)
}

/// Footer panel height in px (SPEC-006 §6.5).
pub const FOOTER_H: f32 = 60.0;
/// Max height of the action-log area inside the footer's left column
/// (SPEC-006 §6.5); longer messages scroll vertically inside it.
pub const FOOTER_LOG_H: f32 = 44.0;

/// Render the shared bottom footer panel for a view (SPEC-001 §1.3,
/// SPEC-006 §6.5): always pinned to the window's bottom edge; the content
/// area above it scrolls when taller than the viewport. Must be called
/// before the scrolling content area so the panel claims the bottom strip
/// first (egui: first-added panel is outermost).
///
/// Layout: two equal 50%-width columns — left = action log (status /
/// last-error text, wraps + scrolls when long), right = action buttons
/// (right-aligned). Buttons and log text can never overlap.
pub fn show_footer_panel(ui: &mut egui::Ui, state: &mut AppState) {
    let has_status_row = match state.view {
        // Mailboxes: Close button only. Config: two-column log + actions.
        ViewState::Mailboxes => false,
        ViewState::Config => true,
    };
    if !has_status_row {
        // Mailboxes view: single Close button, right-aligned and
        // vertically centred in the strip.
        egui::Panel::bottom("footer_bar_mailboxes")
            .exact_size(FOOTER_H)
            .show(ui, |ui| {
                // Full-height allocation, top-aligned row: the footer
                // centers its own content vertically (Align::Center
                // sub-layouts), keeping the button comfortably clear of
                // the panel's separator line. Do NOT use ui.horizontal()
                // here — it allocates only a 20px interact-size band and
                // lets 32px buttons overflow into the separator.
                ui.horizontal_top(|ui| {
                    ui.add_space(8.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        MailboxesView::show_action_buttons(ui, state);
                    });
                    ui.add_space(8.0);
                });
            });
        return;
    }
    // Config view: two-column footer (SPEC-006 §6.5).
    egui::Panel::bottom("footer_bar")
        .exact_size(FOOTER_H)
        .show(ui, |ui| {
            // Vertical placement (SPEC-006 §6.5):
            // • The row uses left_to_right(Align::Center): horizontal
            //   layouts cross-align their children vertically. This matters
            //   twice — egui Buttons take their label alignment from the
            //   enclosing layout's align2() (a TOP-valigned column leaks
            //   that INTO the button, crowding the label against the
            //   frame's top edge), and top_down columns ignore Align for
            //   vertical placement entirely.
            // • The row must NOT be vertically justified: the left column
            //   can be taller than the panel's usable height (long log),
            //   and justification would shift the whole row instead of
            //   letting the log overflow gracefully.
            // • The log column applies its own adaptive top offset in
            //   show_status_log, clamped so short messages align with the
            //   buttons' top margin without crowding the separator.
            ui.horizontal_centered(|ui| {
                ui.add_space(8.0);
                // Two equal columns, each 50% of the window width
                // (8px side margins + 8px gutter between them).
                let col_w = (ui.available_width() - 8.0) / 2.0;
                // ── Left column: action log ──
                // (show_status_log adds its own adaptive top offset.)
                ui.with_layout(
                    egui::Layout::top_down(egui::Align::LEFT).with_cross_justify(true),
                    |ui| {
                        ui.set_width(col_w);
                        ConfigView::show_status_log(ui, state);
                    },
                );
                ui.add_space(8.0);
                // ── Right column: action buttons ──
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.set_width(col_w);
                    ConfigView::show_action_buttons(ui, state);
                });
                ui.add_space(8.0);
            });
        });
}

use clap::ValueEnum;
use eframe::egui;

use crate::backend::config;
use crate::state::AppState;

/// View selector for `--screenshot` (SPEC-006 §6.9).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum ViewName {
    Mailboxes,
    Config,
}

/// Form state selector for `--screenshot` (SPEC-006 §6.9).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum StateName {
    Empty,
    Filled,
    Error,
    Saved,
    /// Mailboxes view with the add-mailbox form open (SPEC-009 AC 8).
    AddForm,
    /// Add form, email from a supported provider: drop-down auto-selected
    /// by the §12.2 heuristic (SPEC-012 §12.8).
    AddFormDetected,
    /// Add form, unknown domain: drop-down unselected + "Select your
    /// provider" hint (SPEC-012 §12.8).
    AddFormUnknown,
    /// Add form, known non-IMAP domain: inline unsupported error, Add
    /// disabled (SPEC-012 §12.8).
    AddFormUnsupported,
    /// Config view of a stored Lark mailbox: Mailbox type row shows
    /// "Lark Mail" from `cfg_provider` (SPEC-012 §12.8).
    ConfigProviderLark,
    /// Config view with a fetch in flight (SPEC-001 §1.3): disabled Fetch
    /// button + spinner overlay, "Fetching…" status line.
    Fetching,
}

/// Theme selector for `--screenshot` (SPEC-006 §6.9).
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub enum ThemeName {
    Light,
    Dark,
}

/// Which in-app state the GUI is showing (SPEC-006 §6.5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewState {
    /// Mailbox management (SPEC-001 §1.2): list, add, remove; the config
    /// form is reached from here per mailbox. Entry view (SPEC-001 §1.1).
    Mailboxes,
    Config,
}

/// Deep-link target field for single-field config views (SPEC-006 §6.13).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeepLinkField {
    Email,
    AppPassword,
}

impl DeepLinkField {
    pub fn as_str(self) -> &'static str {
        match self {
            DeepLinkField::Email => "email",
            DeepLinkField::AppPassword => "app-password",
        }
    }
}

/// A toast message shown transiently in the GUI.
#[derive(Clone, Debug)]
pub struct Toast {
    pub text: String,
    pub is_error: bool,
    pub born: f64,
}
