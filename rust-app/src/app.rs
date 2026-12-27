//! eframe application shell (SPEC-006 §6.5): frameless window,
//! fixed 800×800, light/dark by system appearance.
//!
//! Deep-link mode (SPEC-006 §6.13): when launched via `config --field <f>`,
//! the window is ~300×170 decoration-free and shows only a single-field form.

use std::sync::Arc;

use eframe::egui;

use crate::i18n;
use crate::platform::tray::{Tray, TrayAction};
use crate::state::AppState;
use crate::ui::{ConfigView, DeepLinkField, MailboxesView, Toast};

/// Embedded app icon (SPEC-006 §6.5): loaded from bundled PNG.
const ICON_BYTES: &[u8] = include_bytes!("../assets/icon.png");

const FIXED_SIZE: egui::Vec2 = egui::vec2(800.0, 800.0);
const DEEP_LINK_SIZE: egui::Vec2 = egui::vec2(300.0, 170.0);

/// Launch the full GUI (no args). Returns `Ok(())` on normal close.
pub fn run_gui() -> Result<(), String> {
    run_gui_inner(false, DeepLinkField::Email)
}

/// Launch the GUI with a deep-link field target (SPEC-006 §6.13).
pub fn run_gui_deep_link(field: DeepLinkField) -> Result<(), String> {
    run_gui_inner(true, field)
}

fn run_gui_inner(is_deep_link: bool, deep_link_field: DeepLinkField) -> Result<(), String> {
    let data_dir =
        crate::cli::data_dir().map_err(|e| format!("cannot resolve app data directory: {e}"))?;
    crate::backend::ensure_data_dir().map_err(|e| e.to_string())?;

    let state = Arc::new(std::sync::Mutex::new(AppState::new(data_dir.clone())));

    let window_size = if is_deep_link {
        DEEP_LINK_SIZE
    } else {
        FIXED_SIZE
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_decorations(false)
            .with_titlebar_shown(false)
            .with_titlebar_buttons_shown(false)
            .with_fullsize_content_view(!is_deep_link)
            .with_movable_by_background(true)
            .with_resizable(false)
            .with_inner_size(window_size)
            .with_icon(load_icon()),
        ..Default::default()
    };

    let title = i18n::translate("app_name");
    eframe::run_native(
        &title,
        options,
        Box::new(move |cc| {
            let theme = cc.egui_ctx.system_theme().unwrap_or(egui::Theme::Dark);
            cc.egui_ctx.set_theme(theme);
            cc.egui_ctx.set_style_of(
                theme,
                Arc::new(egui::Style {
                    spacing: egui::Spacing {
                        item_spacing: egui::vec2(10.0, 8.0),
                        button_padding: egui::vec2(12.0, 6.0),
                        window_margin: egui::Margin::same(0),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            );

            // Center the window on screen.
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::OuterPosition(center(
                    &cc.egui_ctx,
                    &window_size,
                )));

            Ok(Box::new(MailApp {
                state,
                theme,
                is_deep_link,
                deep_link_field,
                data_dir_for_capture: data_dir.clone(),
                tray: None,
                tray_init_attempted: false,
                // Force an auto-fetch state read on the first frame.
                last_auto_check: std::time::Instant::now() - std::time::Duration::from_secs(2),
                confirmed: false,
                show_password: false,
                input_text: String::new(),
                input_initialized: false,
                // First deep-link frame focuses the input; later frames must
                // not steal focus back from the Tab-navigated confirm button.
                input_wants_focus: is_deep_link,
                deep_link_error: None,
            }))
        }),
    )
    .map_err(|e| e.to_string())?;

    Ok(())
}

/// Load the app icon from the embedded PNG bytes.
fn load_icon() -> Arc<egui::IconData> {
    let image = image::load_from_memory(ICON_BYTES).expect("icon.png: valid PNG");
    let color_image = image.into_rgba8();
    let (width, height) = color_image.dimensions();
    Arc::new(egui::IconData {
        rgba: color_image.into_raw(),
        width,
        height,
    })
}

fn center(ctx: &egui::Context, size: &egui::Vec2) -> egui::Pos2 {
    let (min, max) = ctx.viewport(|i| {
        i.input
            .raw
            .screen_rect
            .map(|r| (r.min, r.max))
            .unwrap_or((egui::pos2(0.0, 0.0), egui::pos2(1920.0, 1080.0)))
    });
    let x = (min.x + max.x - size.x) / 2.0;
    let y = (min.y + max.y - size.y) / 2.0;
    egui::pos2(
        x.max(min.x).min(max.x - size.x),
        y.max(min.y).min(max.y - size.y),
    )
}

/// Seeds the deep-link buffer once per process (SPEC-006 §6.13.2 item 4).
/// Later frames must not re-seed: clearing the field is user input, not a
/// signal to restore the stored value.
fn seed_deep_link_input(
    initialized: &mut bool,
    field: DeepLinkField,
    data_dir: &std::path::Path,
    input_text: &mut String,
) {
    if !*initialized {
        *input_text = initial_deep_link_text(field, data_dir);
        *initialized = true;
    }
}

/// Initial deep-link input value (SPEC-006 §6.13.2 item 3): the stored
/// email for `email`, empty for `app-password` (the secret is never echoed).
fn initial_deep_link_text(field: DeepLinkField, data_dir: &std::path::Path) -> String {
    match field {
        DeepLinkField::Email => crate::backend::config::load(data_dir)
            .and_then(|cfg| cfg.first_mailbox().map(|m| m.email.clone()))
            .unwrap_or_default(),
        DeepLinkField::AppPassword => String::new(),
    }
}

struct MailApp {
    state: Arc<std::sync::Mutex<AppState>>,
    theme: egui::Theme,
    is_deep_link: bool,
    deep_link_field: DeepLinkField,
    data_dir_for_capture: std::path::PathBuf,
    /// Tray/menu-bar adapter (SPEC-010). Installed lazily on the first
    /// full-GUI frame; `None` = unsupported environment (failover path).
    tray: Option<Tray>,
    tray_init_attempted: bool,
    /// Throttles the daemon PID read to ≤ 1 Hz (SPEC-010 §10.5).
    last_auto_check: std::time::Instant,
    confirmed: bool,
    show_password: bool,     // persist show/hide toggle across frames
    input_text: String,      // persist user's typed input across frames
    input_initialized: bool, // buffer seeded once, never re-seeded
    input_wants_focus: bool, // initial input focus granted once (SPEC-006 §6.13.2 item 9)
    /// Frame-persistent inline error for the deep-link views
    /// (SPEC-012 §12.4: a rejected save keeps the window open **and shows
    /// the error**). Set by `ui::deep_link::show`, cleared on input edit.
    deep_link_error: Option<String>,
}

impl MailApp {
    /// Apply one tray action through the existing GUI/backend operations
    /// (SPEC-010 §10.5). No business logic lives here.
    fn handle_tray_action(&mut self, ctx: &egui::Context, action: TrayAction) {
        match action {
            TrayAction::Configure => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            TrayAction::FetchMails => self.state.lock().unwrap().start_fetch(true),
            TrayAction::StartAutoFetch => {
                if !crate::backend::fetcher::daemon_supported() {
                    self.state
                        .lock()
                        .unwrap()
                        .toast(i18n::translate("tray.err_unavailable"), true);
                    return;
                }
                // The live PID check makes a stale toggle label harmless.
                if crate::backend::fetcher::daemon_pid(&self.data_dir_for_capture).is_some() {
                    self.state
                        .lock()
                        .unwrap()
                        .toast(i18n::translate("tray.err_already_running"), true);
                    return;
                }
                if crate::backend::fetcher::start_daemon(&self.data_dir_for_capture).is_err() {
                    self.state
                        .lock()
                        .unwrap()
                        .toast(i18n::translate("tray.err_action_failed"), true);
                }
            }
            TrayAction::StopAutoFetch => {
                if let Err(e) = crate::backend::fetcher::stop_daemon(&self.data_dir_for_capture)
                    && e != "daemon_not_running"
                {
                    self.state
                        .lock()
                        .unwrap()
                        .toast(i18n::translate("tray.err_action_failed"), true);
                }
            }
            // Quit stops auto-fetch first, then exits (SPEC-010 §10.7).
            TrayAction::Quit => self.state.lock().unwrap().request_quit(ctx),
        }
    }
}

impl eframe::App for MailApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.state.lock().unwrap().poll_events();

        // Tray lifecycle (SPEC-010 §10.8): full GUI only. Deep-link,
        // screenshot, daemon, and CLI modes never install an icon.
        if !self.is_deep_link {
            if !self.tray_init_attempted {
                self.tray_init_attempted = true;
                // Lazily on the first frame: the event loop is guaranteed
                // to be running here (required by tray-icon on macOS).
                self.tray = Tray::install(ctx);
                if self.tray.is_none() {
                    self.state
                        .lock()
                        .unwrap()
                        .toast(i18n::translate("tray.err_unavailable"), true);
                }
            }

            let fetching = self.state.lock().unwrap().fetching;
            let auto_running =
                if self.last_auto_check.elapsed() >= std::time::Duration::from_secs(1) {
                    self.last_auto_check = std::time::Instant::now();
                    Some(crate::backend::fetcher::daemon_pid(&self.data_dir_for_capture).is_some())
                } else {
                    None
                };

            let actions = match self.tray.as_mut() {
                Some(tray) => {
                    tray.set_fetching(fetching);
                    if let Some(running) = auto_running {
                        tray.set_auto_fetch_running(running);
                    }
                    tray.poll()
                }
                None => Vec::new(),
            };
            for action in actions {
                self.handle_tray_action(ctx, action);
            }
        }

        // Footer Close reads this: hide when a tray is active, else quit
        // (failover, SPEC-010 §10.7).
        let tray_active = self.tray.is_some();
        self.state.lock().unwrap().tray_active = tray_active;
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let fill = ui.ctx().style_of(self.theme).visuals.panel_fill;
        let full_rect = ui.painter().clip_rect();
        ui.painter().rect_filled(full_rect, 0.0, fill);

        if self.is_deep_link {
            // Deep-link: single-field form with margins.
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::default()
                        .inner_margin(egui::Margin::symmetric(20, 16))
                        .fill(fill),
                )
                .show(ui, |ui| {
                    // Seed the persistent input buffer exactly once
                    // (SPEC-006 §6.13.2 items 3-4). Re-seeding on an empty
                    // buffer would resurrect the stored value mid-edit.
                    seed_deep_link_input(
                        &mut self.input_initialized,
                        self.deep_link_field,
                        &self.data_dir_for_capture,
                        &mut self.input_text,
                    );

                    let want_focus = std::mem::take(&mut self.input_wants_focus);
                    if let Some(confirmed) = crate::ui::deep_link_show(
                        ui,
                        self.deep_link_field,
                        &self.data_dir_for_capture,
                        &mut self.show_password,
                        &mut self.input_text,
                        &mut self.deep_link_error,
                        want_focus,
                    ) && confirmed
                    {
                        self.confirmed = true;
                    }
                });
        } else {
            // Normal mode: full GUI with 20px margins.
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::default()
                        .outer_margin(0)
                        .inner_margin(20)
                        .fill(fill)
                        .shadow(egui::epaint::Shadow::NONE)
                        .stroke(egui::Stroke::NONE),
                )
                .show(ui, |ui| {
                    let mut state = self.state.lock().unwrap();
                    state.expire_toasts();
                    let ctx = ui.ctx().clone();

                    // Footer first: TopBottomPanel reserves the bottom strip
                    // before the content area is laid out (SPEC-001 §1.2).
                    crate::ui::show_footer_panel(ui, &mut state);

                    // Content scrolls when taller than the viewport.
                    egui::ScrollArea::vertical()
                        .id_salt("main_content")
                        .auto_shrink([false, false])
                        .show(ui, |ui| match state.view {
                            crate::ui::ViewState::Mailboxes => MailboxesView::show(ui, &mut state),
                            crate::ui::ViewState::Config => ConfigView::show(ui, &mut state),
                        });

                    if !state.toasts.is_empty() {
                        let toast_h = state.toasts.len() as f32 * 32.0;
                        egui::Area::new(egui::Id::unique("toasts"))
                            .fixed_pos(egui::Pos2::new(0.0, FIXED_SIZE.y - toast_h))
                            .order(egui::Order::Foreground)
                            .show(&ctx, |ui| {
                                for toast in &state.toasts {
                                    ui.allocate_space(egui::vec2(FIXED_SIZE.x, 32.0));
                                    draw_toast(ui, toast);
                                }
                            });
                    }
                });

            // Repaint request outside the lock.
            {
                let state = self.state.lock().unwrap();
                if !state.toasts.is_empty() || state.fetching || state.save_check_active() {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(100));
                }
            }
        }

        // Auto-close deep-link windows on confirmed save.
        if self.is_deep_link && self.confirmed {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

fn draw_toast(ui: &mut egui::Ui, toast: &Toast) {
    let color = if toast.is_error {
        egui::Color32::from_rgb(120, 40, 40)
    } else {
        ui.visuals().widgets.noninteractive.bg_fill
    };
    let avail = ui.available_width();
    egui::Frame::new()
        .fill(color)
        .corner_radius(0.0)
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(avail);
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                egui::RichText::new(&toast.text)
                    .size(12.5)
                    .color(ui.visuals().text_color()),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::config::{self, AppConfig, ImapMailboxConfig};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mail-assistant-pro-test-seed-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn save_email(dir: &std::path::Path, email: &str) {
        let cfg = AppConfig {
            locale: None,
            mailboxes: vec![ImapMailboxConfig::new("gmail", email, "secret")],
        };
        config::save(dir, &cfg).unwrap();
    }

    /// Regression: the email buffer used to be re-seeded on every empty frame,
    /// so clearing the field resurrected the stored address mid-edit.
    #[test]
    fn email_field_is_seeded_only_once() {
        let dir = temp_dir("once");
        save_email(&dir, "old@gmail.com");
        let mut initialized = false;
        let mut text = String::new();

        seed_deep_link_input(&mut initialized, DeepLinkField::Email, &dir, &mut text);
        assert_eq!(text, "old@gmail.com");

        text.clear(); // user clears the field to type a new address
        seed_deep_link_input(&mut initialized, DeepLinkField::Email, &dir, &mut text);
        assert_eq!(text, "", "cleared input must not be re-seeded");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// SPEC-006 §6.13.2 item 3: the app-password field starts empty; the
    /// stored secret is never prefilled.
    #[test]
    fn app_password_starts_empty() {
        let dir = temp_dir("pw");
        save_email(&dir, "user@gmail.com");
        let mut initialized = false;
        let mut text = "stale".to_owned();

        seed_deep_link_input(
            &mut initialized,
            DeepLinkField::AppPassword,
            &dir,
            &mut text,
        );
        assert!(text.is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }
}
