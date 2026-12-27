//! Mailbox Management view (SPEC-001 §1.2, SPEC-009): list every mailbox,
//! add/remove, and open the per-mailbox config. Free builds disable the
//! Add button and mark over-quota mailboxes `gated` (SPEC-009 §9.3).

use eframe::egui;

use super::schedule_drag;
use crate::backend::config;
use crate::i18n;
use crate::state::AppState;

pub struct MailboxesView;

fn card_frame() -> egui::Frame {
    egui::Frame::default()
        .outer_margin(egui::Margin::same(0))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .fill(egui::Color32::TRANSPARENT)
        .corner_radius(6.0)
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgb(180, 180, 180),
        ))
}

fn gated_frame() -> egui::Frame {
    egui::Frame::default()
        .outer_margin(egui::Margin::same(0))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .fill(egui::Color32::TRANSPARENT)
        .corner_radius(6.0)
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgb(150, 150, 150),
        ))
}

fn tr(key: &str) -> String {
    i18n::translate(key)
}

impl MailboxesView {
    pub fn show(ui: &mut egui::Ui, state: &mut AppState) {
        // Pre-translate strings needed this frame.
        let title_s = tr("mailboxes.title");
        let subtitle_s = tr("mailboxes.subtitle");
        let empty_s = tr("mailboxes.empty");
        let add_s = tr("mailboxes.add");
        let configure_s = tr("mailboxes.configure");
        let remove_s = tr("mailboxes.remove");
        let enabled_s = tr("mailboxes.enabled");
        let disabled_s = tr("mailboxes.disabled");
        let gated_badge_s = tr("mailboxes.gated_badge");
        let gated_hint_s = tr("mailboxes.gated_hint");
        let paid_only_s = tr("mailboxes.paid_only");

        // ── Title row + Add button ────────────────────────────────
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading(&title_s);
                ui.label(egui::RichText::new(&subtitle_s).size(12.0).weak());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let add_enabled = state.add_enabled();
                let btn =
                    egui::Button::new(format!("＋ {add_s}")).min_size(egui::vec2(140.0, 30.0));
                let resp = ui.add_enabled(add_enabled, btn);
                if !add_enabled {
                    // SPEC-008 §8.9: disabled paid action keeps the standard tooltip.
                    resp.on_hover_text(&paid_only_s);
                } else if resp.clicked() {
                    state.open_add_form();
                }
            });
        });
        ui.add_space(14.0);

        // ── Add-mailbox form (shown when open) ────────────────────
        if state.mb_add_open {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.heading(tr("mailboxes.add_title"));
                ui.add_space(6.0);

                // Provider drop-down (SPEC-012 §12.3): every registry
                // provider by label, opening unselected with a detect
                // placeholder. Detection fills it in from the email field.
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr("mailboxes.provider"))
                            .size(12.0)
                            .weak(),
                    );
                    let selected_label = state
                        .mb_form_provider
                        .as_deref()
                        .and_then(crate::backend::provider::provider_spec)
                        .map_or_else(
                            || tr("provider.detect_placeholder"),
                            |spec| spec.label.to_owned(),
                        );
                    egui::ComboBox::from_id_salt("mb_provider")
                        .selected_text(selected_label)
                        .width(160.0)
                        .show_ui(ui, |ui| {
                            for spec in crate::backend::provider::registry() {
                                let selected = state.mb_form_provider.as_deref() == Some(spec.id);
                                if ui.selectable_label(selected, spec.label).clicked() {
                                    state.select_add_form_provider(spec.id);
                                }
                            }
                        });
                    // Unknown domain, no pick yet → ask the user to name the
                    // provider (SPEC-012 §12.3).
                    if state.mb_form_provider.is_none() && state.mb_form_error.is_none() {
                        ui.label(
                            egui::RichText::new(tr("provider.select_hint"))
                                .size(11.0)
                                .weak(),
                        );
                    }
                });
                ui.add_space(6.0);

                // Email (re-runs the domain heuristic on every edit).
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr("config.email_address"))
                            .size(12.0)
                            .weak(),
                    );
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut state.mb_form_email)
                            .desired_width(f32::INFINITY),
                    );
                    if resp.changed() {
                        state.update_add_form_detection();
                    }
                });
                ui.add_space(6.0);

                // App password (masked + show/hide).
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr("config.app_password"))
                            .size(12.0)
                            .weak(),
                    );
                    let input_w = ui.available_width() * 0.72;
                    ui.add(
                        egui::TextEdit::singleline(&mut state.mb_form_password)
                            .password(!state.mb_form_show_password)
                            .desired_width(input_w.max(200.0)),
                    );
                    let show_hide = ui.button(if state.mb_form_show_password {
                        tr("btn_hide")
                    } else {
                        tr("btn_show")
                    });
                    if show_hide.clicked() {
                        state.mb_form_show_password = !state.mb_form_show_password;
                    }
                });
                ui.add_space(6.0);

                // Schedule (Grid: one field per row, aligned — parity with
                // the Config view; no width-dependent wrapping).
                egui::Grid::new("mb_add_schedule_grid")
                    .num_columns(2)
                    .spacing(egui::vec2(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(tr("config.fetch_interval"))
                                .size(12.0)
                                .weak(),
                        );
                        let mut interval = crate::state::parse_schedule_hours(
                            &state.mb_form_interval,
                            config::DEFAULT_INTERVAL_HOURS,
                        );
                        ui.add(schedule_drag(&mut interval));
                        state.mb_form_interval = crate::state::format_schedule_hours(interval);
                        ui.end_row();

                        ui.label(
                            egui::RichText::new(tr("config.fetch_retro"))
                                .size(12.0)
                                .weak(),
                        );
                        let mut retro = crate::state::parse_schedule_hours(
                            &state.mb_form_retro,
                            config::DEFAULT_RETRO_HOURS,
                        );
                        ui.add(schedule_drag(&mut retro));
                        state.mb_form_retro = crate::state::format_schedule_hours(retro);
                        ui.end_row();
                    });
                ui.add_space(6.0);

                // Enabled toggle.
                ui.checkbox(&mut state.mb_form_enabled, tr("mailboxes.enabled_toggle"));
                ui.add_space(8.0);

                // Inline error above Add (SPEC-012 §12.3); the same state
                // disables the button.
                if let Some(err) = &state.mb_form_error {
                    ui.label(
                        egui::RichText::new(err)
                            .color(ui.visuals().error_fg_color)
                            .size(12.0),
                    );
                    ui.add_space(4.0);
                }

                ui.horizontal(|ui| {
                    let save = ui
                        .add_enabled(
                            state.mb_form_error.is_none(),
                            egui::Button::new(add_s.clone()).min_size(egui::vec2(120.0, 30.0)),
                        )
                        .clicked();
                    if save {
                        state.submit_add_mailbox();
                    }
                    if ui.button(tr("mailboxes.cancel")).clicked() {
                        state.close_add_form();
                    }
                });
            });
            ui.add_space(12.0);
        }

        // ── Mailbox rows ──────────────────────────────────────────
        if state.mailbox_rows.is_empty() {
            ui.label(egui::RichText::new(&empty_s).size(12.0).weak());
        } else {
            for row in state.mailbox_rows.clone().iter() {
                let gated = row.gated;
                let frame = if gated { gated_frame() } else { card_frame() };
                frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        // Provider + email.
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                let dot = if row.enabled { "●" } else { "○" };
                                ui.label(
                                    egui::RichText::new(format!("{dot} {}", row.provider))
                                        .size(13.0),
                                );
                                ui.label(egui::RichText::new(&row.email).size(13.0));
                                if gated {
                                    ui.label(
                                        egui::RichText::new(format!(" {gated_badge_s}"))
                                            .size(11.0)
                                            .color(ui.visuals().error_fg_color),
                                    );
                                }
                            });
                            let state_label = if row.enabled { &enabled_s } else { &disabled_s };
                            let sub = if gated {
                                format!("{state_label} · {gated_hint_s}")
                            } else {
                                format!("{state_label} · {}", row.substatus)
                            };
                            ui.label(egui::RichText::new(sub).size(11.0).weak());
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            // Remove.
                            let rm_btn = egui::Button::new(remove_s.clone())
                                .min_size(egui::vec2(70.0, 26.0));
                            let rm = ui.add_enabled(!gated, rm_btn);
                            if gated {
                                rm.on_hover_text(&paid_only_s);
                            } else if rm.clicked() {
                                state.remove_mailbox_by_id(&row.id);
                            }
                            ui.add_space(6.0);
                            // Configure.
                            let cfg_btn = egui::Button::new(configure_s.clone())
                                .min_size(egui::vec2(90.0, 26.0));
                            let cfg = ui.add_enabled(!gated, cfg_btn);
                            if gated {
                                cfg.on_hover_text(&paid_only_s);
                            } else if cfg.clicked() {
                                state.open_mailbox_config_by_id(&row.id);
                            }
                        });
                    });
                });
                ui.add_space(8.0);
            }
        }
    }

    /// Footer right column — action buttons (SPEC-001 §1.3): Close
    /// (quits the app), right-aligned within the column (the footer panel
    /// sets up the right-to-left layout). The left log column stays empty
    /// here.
    pub fn show_action_buttons(ui: &mut egui::Ui, state: &mut AppState) {
        let btn_close_s = tr("config.btn_close");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add(egui::Button::new(&btn_close_s).min_size(egui::vec2(110.0, 32.0)))
                .clicked()
            {
                state.request_close(ui.ctx());
            }
        });
    }
}
