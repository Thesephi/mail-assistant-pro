//! Config view (SPEC-006 §6.5, SPEC-001 §1.3): per-mailbox Gmail address,
//! App Password, schedule (Grid layout), language combo. The footer's
//! left column (action log: status / last error) and right column (Fetch
//! now, Save, Close) live in the shared bottom footer panel — see
//! `show_status_log` / `show_action_buttons`.

use eframe::egui;

use super::schedule_drag;
use crate::backend::config;
use crate::backend::provider;
use crate::i18n;
use crate::state::AppState;

pub struct ConfigView;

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

fn tr(key: &str) -> String {
    i18n::translate(key)
}

/// Paint a checkmark (✓) centred at `center` as two thick solid-colour
/// strokes. Built as an explicit solid-colour triangle mesh (not
/// `line_segment`) so it renders identically in the live app and the
/// offscreen screenshot rasterizer (SPEC-006 §6.9), which only draws
/// solid triangles and font text.
fn paint_checkmark(ui: &egui::Ui, center: egui::Pos2, color: egui::Color32) {
    let pts = [
        egui::pos2(center.x - 7.0, center.y + 0.5),
        egui::pos2(center.x - 2.0, center.y + 5.5),
        egui::pos2(center.x + 7.5, center.y - 5.0),
    ];
    let half = 1.4;
    let mut mesh = egui::Mesh::default();
    for i in 0..2 {
        let (p0, p1) = (pts[i], pts[i + 1]);
        let dir = (p1 - p0).normalized();
        let n = egui::vec2(-dir.y, dir.x) * half;
        let base = mesh.vertices.len() as u32;
        for v in [&(p0 + n), &(p0 - n), &(p1 - n), &(p1 + n)] {
            mesh.colored_vertex(*v, color);
        }
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// Status-line text for the footer (shared between the live app and the
/// offscreen screenshot renderer).
fn status_text(state: &AppState) -> Option<(String, bool)> {
    if state.fetching {
        return Some((tr("config.status_fetching"), false));
    }
    let result = state.last_result.as_ref()?;
    if result.errors.is_empty() {
        // last_fetch: "Last fetch: {} message(s), {} new conversation(s)"
        let mut msg = tr("config.last_fetch");
        msg = msg.replacen("{", "", 1);
        if let Some(pos) = msg.find('}') {
            msg = format!("{}{}{}", &msg[..pos], result.fetched, &msg[pos + 1..]);
        }
        if let Some(pos) = msg.find('{')
            && let Some(end) = msg[pos + 1..].find('}')
        {
            let end = pos + 1 + end;
            msg = format!(
                "{}{}{}",
                &msg[..pos],
                result.new_conversations,
                &msg[end + 1..]
            );
        }
        Some((msg, false))
    } else {
        let mut msg = tr("config.last_error");
        if let Some(pos) = msg.find('{')
            && let Some(end) = msg[pos + 1..].find('}')
        {
            let end = pos + 1 + end;
            msg = format!(
                "{}{}{}",
                &msg[..pos],
                result.errors.first().unwrap_or(&String::new()),
                &msg[end + 1..]
            );
        }
        Some((msg, true))
    }
}

impl ConfigView {
    /// Scrollable content area (everything above the footer action bar).
    pub fn show(ui: &mut egui::Ui, state: &mut AppState) {
        // Pre-translate all strings needed this frame
        let title_s = tr("config.title");
        let subtitle_s = tr("config.subtitle");
        let first_time_s = tr("config.first_time_hint");
        let btn_back_s = tr("config.btn_back");
        let section_connection_s = tr("config.section_connection");
        let mailbox_type_s = tr("config.mailbox_type");
        let email_address_s = tr("config.email_address");
        let section_auth_s = tr("config.section_auth");
        let app_password_s = tr("config.app_password");
        let btn_hide_s = tr("btn_hide");
        let btn_show_s = tr("btn_show");
        let password_hint_s = tr("config.password_hint");
        let section_schedule_s = tr("config.section_schedule");
        let fetch_interval_s = tr("config.fetch_interval");
        let fetch_retro_s = tr("config.fetch_retro");
        let lang_title_s = tr("lang.title");

        // ── Title ────────────────────────────────────────────────
        if ui.button(format!("← {btn_back_s}")).clicked() {
            state.view = crate::ui::ViewState::Mailboxes;
            state.load_mailbox_rows();
        }
        ui.add_space(4.0);
        ui.heading(&title_s);
        ui.label(egui::RichText::new(&subtitle_s).size(12.0).weak());
        ui.label(egui::RichText::new(&first_time_s).size(11.0).weak());
        ui.add_space(14.0);

        // ── Card 1: Connection ───────────────────────────────────
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading(&section_connection_s);
            ui.add_space(4.0);

            // Mailbox type (SPEC-012 §12.3/§12.9): editable drop-down over
            // the registry, rendered from `cfg_provider` — never read from
            // data/config.json here, so --screenshot stays machine-independent.
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&mailbox_type_s).size(12.0).weak());
                let selected_label = provider::provider_spec(&state.cfg_provider).map_or_else(
                    || tr("provider.unsupported_mailbox"),
                    |spec| spec.label.to_owned(),
                );
                egui::ComboBox::from_id_salt("cfg_provider")
                    .selected_text(selected_label)
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        for spec in provider::registry() {
                            let selected = state.cfg_provider == spec.id;
                            if ui.selectable_label(selected, spec.label).clicked() {
                                state.select_cfg_provider(spec.id);
                            }
                        }
                    });
            });

            // Inline save error (SPEC-012 §12.4): Save is never disabled;
            // a rejected save writes nothing.
            if let Some(err) = &state.cfg_form_error {
                ui.label(
                    egui::RichText::new(err)
                        .color(ui.visuals().error_fg_color)
                        .size(12.0),
                );
            }

            ui.add_space(6.0);

            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&email_address_s).size(12.0).weak());
                ui.add(
                    egui::TextEdit::singleline(&mut state.cfg_email).desired_width(f32::INFINITY),
                );
            });
        });

        ui.add_space(10.0);

        // ── Card 2: Authentication ───────────────────────────────
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading(&section_auth_s);
            ui.add_space(4.0);

            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&app_password_s).size(12.0).weak());
                let input_w = ui.available_width() * 0.72;
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut state.cfg_app_password)
                        .password(!state.cfg_show_password)
                        .desired_width(input_w.max(200.0)),
                );
                let show_hide = ui.button(if state.cfg_show_password {
                    &btn_hide_s
                } else {
                    &btn_show_s
                });
                if show_hide.clicked() {
                    state.cfg_show_password = !state.cfg_show_password;
                }
                if resp.lost_focus() && ui.input_mut(|i| i.key_pressed(egui::Key::Enter)) {
                    state.submit_config();
                }
            });

            ui.add_space(4.0);
            ui.label(egui::RichText::new(&password_hint_s).size(11.0).weak());
        });

        ui.add_space(10.0);

        // ── Card 3: Schedule (Grid: one field per row, aligned) ──
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading(&section_schedule_s);
            ui.add_space(4.0);

            // Grid guarantees one line per field and column alignment at
            // any width — no hand-rolled horizontal wrapping (SPEC-001 §1.3).
            egui::Grid::new("config_schedule_grid")
                .num_columns(2)
                .spacing(egui::vec2(12.0, 8.0))
                .show(ui, |ui| {
                    ui.label(egui::RichText::new(&fetch_interval_s).size(12.0).weak());
                    let mut interval = crate::state::parse_schedule_hours(
                        &state.cfg_interval,
                        config::DEFAULT_INTERVAL_HOURS,
                    );
                    ui.add(schedule_drag(&mut interval));
                    state.cfg_interval = crate::state::format_schedule_hours(interval);
                    ui.end_row();

                    ui.label(egui::RichText::new(&fetch_retro_s).size(12.0).weak());
                    let mut retro = crate::state::parse_schedule_hours(
                        &state.cfg_retro,
                        config::DEFAULT_RETRO_HOURS,
                    );
                    ui.add(schedule_drag(&mut retro));
                    state.cfg_retro = crate::state::format_schedule_hours(retro);
                    ui.end_row();
                });
        });

        ui.add_space(10.0);

        // ── Card 4: Language (combo drop-down) ───────────────────
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.heading(&lang_title_s);
            ui.add_space(4.0);

            egui::ComboBox::from_id_salt("config_locale")
                .selected_text(
                    i18n::Locale::from_code(&state.cfg_locale)
                        .map(|l| l.label())
                        .unwrap_or("English"),
                )
                .width(200.0)
                .show_ui(ui, |ui| {
                    for loc in i18n::Locale::ALL {
                        // Instant-apply: selecting a locale switches the UI
                        // immediately (parity with the previous button list).
                        let resp = ui.selectable_value(
                            &mut state.cfg_locale,
                            loc.code().to_owned(),
                            loc.label(),
                        );
                        if resp.clicked() {
                            i18n::set_locale(loc.code());
                            ui.ctx().request_repaint();
                        }
                    }
                });
        });
    }

    /// Maximum top margin for the log column (SPEC-006 §6.5). The footer
    /// row vertically centres the button column in the panel, so 32px
    /// buttons sit ~(FOOTER_H - 32) / 2 = 14px below the separator. The
    /// log column ignores vertical Align (top_down layouts don't place
    /// vertically), so show_status_log applies a matching computed offset,
    /// clamped to this maximum.
    pub const LOG_V_MAX: f32 = 14.0;

    /// Footer left column — the action log (SPEC-001 §1.3, SPEC-006 §6.5).
    /// The log is vertically placed per frame: short messages get a
    /// computed top margin matching the buttons' centred position; long
    /// messages fill the log area (scrollable) and hug the top so the row
    /// never overflows the panel. Either way the text stays clear of the
    /// separator line and of the action buttons in the right column.
    ///
    /// egui note: `ScrollArea` always claims its full `max_height` (short
    /// content sticks to its top edge) and top_down layouts ignore the
    /// Align argument for vertical placement, so short messages are drawn
    /// as a directly-allocated galley instead of inside a scroll container.
    pub fn show_status_log(ui: &mut egui::Ui, state: &mut AppState) {
        let log_h = crate::ui::FOOTER_LOG_H;
        let width = ui.available_width();

        // Status text + colour (fetching spinner handled separately below).
        let (text, color) = if state.fetching {
            (tr("config.status_fetching"), ui.visuals().weak_text_color())
        } else if let Some((msg, is_error)) = status_text(state) {
            (
                msg,
                if is_error {
                    ui.visuals().error_fg_color
                } else {
                    ui.visuals().weak_text_color()
                },
            )
        } else {
            (tr("config.status_idle"), ui.visuals().weak_text_color())
        };

        if state.fetching {
            // Fetching: spinner + text on one line. Vertically centred
            // in the FOOTER_H strip with the same offset formula as the
            // short-message path below, so the line never hugs the
            // separator (spinner content is 16px tall → 14px margins).
            let offset = ((crate::ui::FOOTER_H - 16.0) / 2.0).clamp(0.0, Self::LOG_V_MAX);
            if offset > 0.0 {
                ui.add_space(offset);
            }
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(6.0);
                ui.label(egui::RichText::new(text).size(12.0).weak());
            });
            return;
        }

        // Pre-measure the wrapped text to pick short vs. long rendering.
        let mut job =
            egui::text::LayoutJob::simple(text, egui::FontId::proportional(12.0), color, width);
        job.wrap.max_width = width;
        let galley = ui.fonts_mut(|f| f.layout_job(job));

        // Vertical placement (SPEC-006 §6.5), computed per frame so short
        // and long messages never crowd the separator line:
        //   content_h = min(galley_h, log_h)
        //   offset    = clamp((FOOTER_H - content_h) / 2, 0, LOG_V_MAX)
        // • The buttons' column is vertically centred in the FOOTER_H strip
        //   by the footer row's Align::Center, i.e. their top edge sits at
        //   (FOOTER_H - 32) / 2. Clamping the offset to LOG_V_MAX keeps
        //   short text at ~that same margin.
        // • A long galley (> log_h) fills the whole log area and starts
        //   near the top of the strip, so offset must not add on top of a
        //   full-height area — otherwise the row overflows the panel and
        //   gets pushed up against the separator (the bug we hit).
        let content_h = galley.rect.height().min(log_h);
        let offset = ((crate::ui::FOOTER_H - content_h) / 2.0).clamp(0.0, Self::LOG_V_MAX);
        if offset > 0.0 {
            ui.add_space(offset);
        }

        if galley.rect.height() <= log_h {
            // Short message: draw exactly the galley.
            let (response, painter) = ui.allocate_painter(galley.rect.size(), egui::Sense::hover());
            painter.galley(response.rect.min, galley, color);
        } else {
            // Long message: scrollable log area, clipped to log_h.
            egui::ScrollArea::vertical()
                .id_salt("footer_status_log")
                .max_height(log_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let (response, painter) =
                        ui.allocate_painter(galley.rect.size(), egui::Sense::hover());
                    painter.galley(response.rect.min, galley, color);
                });
        }
    }

    /// Footer right column — action buttons (SPEC-001 §1.3): Fetch now,
    /// Save, Close, right-aligned within the column (the footer panel
    /// sets up the right-to-left layout, so the first button added lands
    /// right-most). Close quits the app.
    pub fn show_action_buttons(ui: &mut egui::Ui, state: &mut AppState) {
        let btn_save_s = tr("config.btn_save");
        let btn_close_s = tr("config.btn_close");
        let btn_fetch_now_s = tr("config.btn_fetch_now");

        if ui
            .add(egui::Button::new(&btn_close_s).min_size(egui::vec2(110.0, 32.0)))
            .clicked()
        {
            state.request_close(ui.ctx());
        }
        ui.add_space(8.0);
        // Successful saves show a transient checkmark on the button
        // for 2s (SPEC-001 §1.3). The label swaps to a blank (same
        // min_size keeps the layout stable) and the checkmark is
        // painted as a solid-colour mesh — the bundled font has no
        // ✓ glyph, and the headless screenshot rasterizer only
        // draws solid triangles and font text.
        let save_check = state.save_check_active();
        let save_label = if save_check { "  " } else { &btn_save_s };
        let resp = ui.add(egui::Button::new(save_label).min_size(egui::vec2(110.0, 32.0)));
        if save_check {
            paint_checkmark(ui, resp.rect.center(), ui.visuals().strong_text_color());
        }
        if resp.clicked() {
            state.submit_config();
        }
        ui.add_space(8.0);
        // While a fetch is in flight the button is disabled and its label
        // is replaced by the egui spinner (SPEC-001 §1.3): no spam-clicks,
        // immediate visual feedback. The label swaps to a blank (same
        // min_size keeps the layout stable) and the spinner is painted
        // over the button centre — `Spinner::paint_at` requests repaints
        // while visible, so it animates without extra plumbing. On
        // FetchFinished `state.fetching` flips back and the label
        // returns.
        let fetching = state.fetching;
        let fetch_label = if fetching { "  " } else { &btn_fetch_now_s };
        let resp = ui.add_enabled(
            !fetching,
            egui::Button::new(fetch_label).min_size(egui::vec2(110.0, 32.0)),
        );
        if fetching {
            let size = 18.0;
            let rect = egui::Rect::from_center_size(resp.rect.center(), egui::vec2(size, size));
            egui::Spinner::new().paint_at(ui, rect);
        }
        if resp.clicked() {
            // SPEC-001 §1.3 (v0.24): fetch only the mailbox this Config
            // view is editing — never the whole mailbox list.
            state.start_fetch_selected();
        }
    }
}
