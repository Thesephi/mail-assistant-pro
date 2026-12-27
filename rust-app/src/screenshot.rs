//! Hidden `--screenshot` mode (SPEC-006 x6.9): render a view offscreen at
//! a fixed 800x800 viewport with the selected theme, write a PNG, exit 0.
//!
//! Mirrors the live app's UI exactly -- no fake title bar, no traffic lights.
//! The live app uses eframe with `titlebar_shown(false)`, so we render
//! the same raw egui content.

use eframe::egui::{self, Color32, ColorImage};
use eframe::epaint;

use crate::state::AppState;
use crate::ui::{ConfigView, MailboxesView, StateName, ThemeName, ViewName, ViewState};

/// Fixed offscreen viewport -- 800x800 (SPEC-006 x6.9).
const VIEWPORT: egui::Vec2 = egui::vec2(800.0, 800.0);

pub fn render(
    path: &std::path::Path,
    view: ViewName,
    state_name: StateName,
    theme: ThemeName,
) -> i32 {
    // SPEC-004 §4.9.6: fixed test machine key — renders never depend on the
    // real machine identifier and snapshot fixtures stay stable.
    crate::backend::crypto::set_machine_key_override(Some("screenshot-test-machine-key"));
    let data_dir = match isolated_data_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "error": "backend_error",
                    "message": e,
                    "hint": "see message for details"
                })
            );
            return 1;
        }
    };
    let mut state = AppState::new(data_dir.clone());

    // Force English after construction so neither rendered strings nor the
    // Config locale combo can follow the real config or host OS locale.
    crate::i18n::set_locale("en");
    state.cfg_locale = "en".to_owned();

    // The empty Mailbox snapshot represents an explicit fresh install, even
    // when the local dev target happens to contain a real config.
    if matches!(view, ViewName::Mailboxes) && matches!(state_name, StateName::Empty) {
        state.mailbox_rows.clear();
    }

    match view {
        ViewName::Mailboxes => state.view = ViewState::Mailboxes,
        ViewName::Config => state.view = ViewState::Config,
    }
    match state_name {
        StateName::Empty => {}
        StateName::Filled => fill_form(&mut state, &view, &data_dir),
        StateName::Fetching => {
            // Config-only state: form populated, fetch in flight.
            fill_form(&mut state, &view, &data_dir);
            state.fetching = true;
        }
        StateName::Error => {
            fill_form(&mut state, &view, &data_dir);
            state.toast(crate::i18n::translate("config.toast_no_config"), true);
            if matches!(view, ViewName::Config) {
                state.last_result = Some(crate::backend::fetcher::FetchResult {
                    fetched: 0,
                    new_conversations: 0,
                    // Realistic long IMAP failure: exercises the footer
                    // log area's wrapping + scrolling (SPEC-001 §1.3).
                    errors: vec!["thesephi@gmail.com: IMAP BAD: Too many arguments provided — the server rejected the FETCH command ('UID FETCH 1:* FLAGS ENVELOPE INTERNALDATE') during the last sync; check the mailbox sync settings and try again later.".to_owned()],
                    touched: Vec::new(),
                    mailbox_succeeded: false,
                });
            }
            // Mailboxes + error: show a second, gated mailbox row
            // (free build) to capture the gated UI (SPEC-009 §9.3).
            if matches!(view, ViewName::Mailboxes) {
                state.mailbox_rows = demo_rows(2);
            }
        }
        StateName::Saved => {
            fill_form(&mut state, &view, &data_dir);
            if matches!(view, ViewName::Config) {
                // Config "saved" state: transient ✓ on the Save button
                // (SPEC-001 §1.3), frozen far in the future for capture.
                state.save_check_until = Some(f64::INFINITY);
                state.last_result = Some(crate::backend::fetcher::FetchResult {
                    fetched: 3,
                    new_conversations: 1,
                    errors: Vec::new(),
                    touched: Vec::new(),
                    mailbox_succeeded: true,
                });
            } else {
                state.toast(crate::i18n::translate("config.toast_saved"), false);
            }
        }
        StateName::AddForm => {
            fill_form(&mut state, &view, &data_dir);
            // Mailboxes view: open the add-mailbox form with demo values.
            // No detection call: the drop-down opens unselected with the
            // "Detect from email…" placeholder (SPEC-012 §12.3/§12.8).
            state.mailbox_rows = demo_rows(1);
            state.open_add_form();
            state.mb_form_email = "second@gmail.com".to_owned();
            state.mb_form_password = "abcdefgh".repeat(2);
            state.mb_form_interval = "2".to_owned();
            state.mb_form_retro = "48".to_owned();
        }
        // SPEC-012 §12.8: the selection is produced by the production
        // heuristic (`update_add_form_detection`) — never hard-coded — so
        // the snapshot actually proves the detection logic.
        StateName::AddFormDetected => {
            fill_form(&mut state, &view, &data_dir);
            seed_add_form(&mut state, "second@gmail.com");
        }
        StateName::AddFormUnknown => {
            fill_form(&mut state, &view, &data_dir);
            seed_add_form(&mut state, "someone@mycompany.com");
        }
        StateName::AddFormUnsupported => {
            fill_form(&mut state, &view, &data_dir);
            seed_add_form(&mut state, "someone@outlook.com");
        }
        StateName::ConfigProviderLark => {
            // Same seam as `load_config_form()`: the view renders from state
            // (`cfg_provider`), never from the on-disk config.
            fill_form(&mut state, &view, &data_dir);
            state.cfg_provider = "lark".to_owned();
            state.cfg_provider_touched = false;
            state.cfg_email = "user@larksuite.com".to_owned();
            state.mailbox_rows = demo_lark_rows();
        }
    }

    let exit_code = match run_headless(&mut state, theme) {
        Ok(image) => {
            let pixels: Vec<u8> = image
                .pixels()
                .iter()
                .flat_map(|p| [p.r(), p.g(), p.b(), p.a()])
                .collect();
            if let Some(img) = image::ImageBuffer::<image::Rgba<u8>, _>::from_vec(
                image.resolution()[0] as u32,
                image.resolution()[1] as u32,
                pixels,
            ) {
                let upscaled = image::imageops::resize(
                    &img,
                    img.width() * 4,
                    img.height() * 4,
                    image::imageops::FilterType::Lanczos3,
                );
                if upscaled.save(path).is_ok() {
                    0
                } else {
                    eprintln!("write failed");
                    1
                }
            } else {
                eprintln!("image conversion failed");
                1
            }
        }
        Err(e) => {
            eprintln!(
                "{}",
                serde_json::json!({
                    "error": "backend_error",
                    "message": format!("render failed: {e}"),
                    "hint": "see message for details"
                })
            );
            1
        }
    };
    let _ = std::fs::remove_dir_all(&data_dir);
    exit_code
}

/// Create a throwaway data directory so snapshot capture cannot load or
/// decrypt the real user's config/credentials.
fn isolated_data_dir() -> Result<std::path::PathBuf, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!(
        "mail-assistant-pro-screenshot-{}-{}",
        std::process::id(),
        nanos
    ));
    let mut ensured = std::fs::create_dir_all(&dir).map_err(|e| e.to_string());
    #[cfg(unix)]
    {
        if ensured.is_ok() {
            use std::os::unix::fs::PermissionsExt;
            ensured = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string());
        }
    }
    if let Err(e) = ensured {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(dir)
}

fn fill_form(state: &mut AppState, view: &ViewName, _data_dir: &std::path::Path) {
    state.cfg_email = "user@gmail.com".to_owned();
    // The Config view's Mailbox type row renders the registry label from
    // this seam (SPEC-012 §12.9), so the default config states show "Gmail".
    state.cfg_provider = "gmail".to_owned();
    state.cfg_provider_touched = false;
    state.cfg_form_error = None;
    state.cfg_interval = "1".to_owned();
    state.cfg_retro = "24".to_owned();
    state.cfg_app_password = "abcdefgh".repeat(2);
    state.cfg_show_password = true;
    if matches!(view, ViewName::Mailboxes) {
        // Seed the mailbox list in memory only — screenshots never write
        // to data/. The `error` state adds a second, gated row (free
        // builds); paid builds render it ungated (SPEC-009 §9.3).
        let count = match state.view {
            ViewState::Mailboxes => 1,
            _ => 0,
        };
        state.mailbox_rows = demo_rows(count);
    }
}

/// Open the add-mailbox form with demo values and run the production
/// domain heuristic on the seeded email (SPEC-012 §12.8).
fn seed_add_form(state: &mut AppState, email: &str) {
    state.mailbox_rows = demo_rows(1);
    state.open_add_form();
    state.mb_form_email = email.to_owned();
    state.mb_form_password = "abcdefgh".repeat(2);
    state.mb_form_interval = "2".to_owned();
    state.mb_form_retro = "48".to_owned();
    state.update_add_form_detection();
}

/// Demo Lark mailbox row for `ConfigProviderLark` (SPEC-012 §12.8).
fn demo_lark_rows() -> Vec<crate::state::MailboxRow> {
    vec![crate::state::MailboxRow {
        id: "c41e8a7bd9023f56".to_owned(),
        email: "user@larksuite.com".to_owned(),
        provider: "lark".to_owned(),
        enabled: true,
        gated: false,
        substatus: crate::i18n::translate("mailboxes.never_fetched"),
    }]
}

/// Demo mailbox rows for the Mailboxes view snapshots. The second row's
/// `gated` flag follows the build's quota (SPEC-009 §9.1).
fn demo_rows(count: usize) -> Vec<crate::state::MailboxRow> {
    use crate::state::MailboxRow;
    let mut rows = vec![MailboxRow {
        id: "a3f1c9e07b4d2815".to_owned(),
        email: "user@gmail.com".to_owned(),
        provider: "gmail".to_owned(),
        enabled: true,
        gated: false,
        substatus: "last fetch: 2026-12-05T09:12:00Z".to_owned(),
    }];
    if count > 1 {
        rows.push(MailboxRow {
            id: "7d21be04f9c65a38".to_owned(),
            email: "work@company.com".to_owned(),
            provider: "gmail".to_owned(),
            enabled: true,
            gated: crate::backend::provider::mailbox_is_gated(1),
            substatus: crate::i18n::translate("mailboxes.never_fetched"),
        });
    }
    rows
}

fn run_headless(state: &mut AppState, theme: ThemeName) -> Result<ColorImage, String> {
    let ctx = egui::Context::default();
    let egui_theme = match theme {
        ThemeName::Dark => egui::Theme::Dark,
        ThemeName::Light => egui::Theme::Light,
    };
    ctx.set_theme(egui_theme);

    use egui::FontFamily::Proportional;
    let mut text_styles = egui::style::default_text_styles();
    text_styles.insert(
        egui::TextStyle::Heading,
        egui::FontId::new(32.0, Proportional),
    );
    text_styles.insert(egui::TextStyle::Body, egui::FontId::new(16.0, Proportional));
    text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(16.0, Proportional),
    );
    text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(12.0, Proportional),
    );

    // Use Theme::default_style() which has the correct visuals for this theme,
    // then override only spacing/window_margin to match app.rs.
    let mut style = egui_theme.default_style();
    let panel_fill = style.visuals.panel_fill;
    style.spacing.item_spacing = egui::vec2(10.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.window_margin = egui::Margin::same(0);
    ctx.set_style_of(egui_theme, std::sync::Arc::new(style));

    let raw_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), VIEWPORT)),
        // Fixed animation phase: egui's Spinner derives its arc angle
        // from the input time, and time=0 collapses the arc to a point.
        // sin(π/2)=1 gives the Spinner its widest 240° arc, so the
        // fetching-state baselines show a clearly visible spinner and
        // stay pixel-stable across renders.
        time: Some(std::f64::consts::FRAC_PI_2),
        ..Default::default()
    };

    let mut full_output = ctx.run_pass(raw_input, |ctx| {
        ctx.root_ui(|ui| {
            // Fill entire window background so no macOS edge artifacts show.
            let full_rect = ui.painter().clip_rect();
            ui.painter().rect_filled(full_rect, 0.0, panel_fill);

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::default()
                        .outer_margin(egui::Margin::same(0))
                        .inner_margin(egui::Margin::same(20))
                        .fill(panel_fill)
                        .shadow(egui::epaint::Shadow::NONE)
                        .stroke(egui::Stroke::NONE),
                )
                .show(ui, |ui| {
                    // Footer first (bottom-pinned action bar), then a
                    // scrolling content area — parity with the live app.
                    crate::ui::show_footer_panel(ui, state);
                    egui::ScrollArea::vertical()
                        .id_salt("main_content")
                        .auto_shrink([false, false])
                        .show(ui, |ui| match state.view {
                            ViewState::Mailboxes => MailboxesView::show(ui, state),
                            ViewState::Config => ConfigView::show(ui, state),
                        });
                });
        });
    });

    full_output.textures_delta.clear();
    let font_image = ctx.fonts(|fonts| fonts.image());
    let output = ctx.tessellate(full_output.shapes, full_output.pixels_per_point);

    let mut image = ColorImage::filled(
        [VIEWPORT.x as usize, VIEWPORT.y as usize],
        Color32::TRANSPARENT,
    );
    for px in image.pixels_mut() {
        *px = panel_fill;
    }

    for job in &output {
        if let epaint::Primitive::Mesh(mesh) = &job.primitive {
            let tex_size = if mesh.texture_id == egui::TextureId::default() {
                font_image.resolution()
            } else {
                [0, 0]
            };
            let (tris, _rest) = mesh.indices.as_chunks::<3>();
            for tri_u32 in tris {
                let tri = [
                    tri_u32[0] as usize,
                    tri_u32[1] as usize,
                    tri_u32[2] as usize,
                ];
                draw_triangle(&mut image, &mesh.vertices, tri, &font_image, tex_size);
            }
        }
    }
    Ok(image)
}

fn draw_triangle(
    image: &mut ColorImage,
    vertices: &[epaint::Vertex],
    tri: [usize; 3],
    src: &ColorImage,
    src_size: [usize; 2],
) {
    let a = &vertices[tri[0]];
    let b = &vertices[tri[1]];
    let c = &vertices[tri[2]];
    let x0 = a.pos.x as i32;
    let y0 = a.pos.y as i32;
    let x1 = b.pos.x as i32;
    let y1 = b.pos.y as i32;
    let x2 = c.pos.x as i32;
    let y2 = c.pos.y as i32;
    let w = image.resolution()[0] as i32;
    let h = image.resolution()[1] as i32;
    let bx0 = [x0, x1, x2]
        .iter()
        .map(|&x| x.max(0).min(w))
        .min()
        .unwrap_or(0);
    let by0 = [y0, y1, y2]
        .iter()
        .map(|&y| y.max(0).min(h))
        .min()
        .unwrap_or(0);
    let bx1 = [x0, x1, x2]
        .iter()
        .map(|&x| x.max(bx0).max(bx0 + 1).min(w))
        .max()
        .unwrap_or(bx0 + 1);
    let by1 = [y0, y1, y2]
        .iter()
        .map(|&y| y.max(by0).max(by0 + 1).min(h))
        .max()
        .unwrap_or(by0 + 1);

    let det = ((y1 - y2) * (x0 - x2) + (x2 - x1) * (y0 - y2)) as f32;
    if det.abs() < 0.001 {
        return;
    }
    let is_solid = a.uv.x == 0.0 && a.uv.y == 0.0;
    for y in by0..by1 {
        for x in bx0..bx1 {
            let xf = x as f32;
            let yf = y as f32;
            let dx2 = xf - x2 as f32;
            let dy2 = yf - y2 as f32;
            let v0 = ((y1 as f32 - y2 as f32) * dx2 + (x2 as f32 - x1 as f32) * dy2) / det;
            let v1 = ((y2 as f32 - y0 as f32) * dx2 + (x0 as f32 - x2 as f32) * dy2) / det;
            let v2 = 1.0 - v0 - v1;
            if v0 < -0.001 || v1 < -0.001 || v2 < -0.001 {
                continue;
            }
            let sr = v0 * a.color.r() as f32 + v1 * b.color.r() as f32 + v2 * c.color.r() as f32;
            let sg = v0 * a.color.g() as f32 + v1 * b.color.g() as f32 + v2 * c.color.g() as f32;
            let sb = v0 * a.color.b() as f32 + v1 * b.color.b() as f32 + v2 * c.color.b() as f32;
            let mut alpha =
                v0 * a.color.a() as f32 + v1 * b.color.a() as f32 + v2 * c.color.a() as f32;
            if !is_solid {
                let u = (v0 * a.uv.x + v1 * b.uv.x + v2 * c.uv.x).clamp(0.0, 1.0);
                let vv = (v0 * a.uv.y + v1 * b.uv.y + v2 * c.uv.y).clamp(0.0, 1.0);
                let au = (u * src_size[0] as f32).clamp(0.0, (src_size[0] - 1) as f32) as usize;
                let av = (vv * src_size[1] as f32).clamp(0.0, (src_size[1] - 1) as f32) as usize;
                let coverage = src
                    .pixels()
                    .get(av * src_size[0] + au)
                    .map(|p| p.r() as f32)
                    .unwrap_or(0.0);
                alpha *= coverage / 255.0;
            }
            let alpha = (alpha.min(255.0) / 255.0).max(0.0);
            if alpha <= 0.0 {
                continue;
            }
            let idx = (y as usize) * (w as usize) + (x as usize);
            let dst = image.pixels()[idx];
            let inv = 1.0 - alpha;
            let r = (sr + dst.r() as f32 * inv).min(255.0) as u8;
            let g = (sg + dst.g() as f32 * inv).min(255.0) as u8;
            let bl = (sb + dst.b() as f32 * inv).min(255.0) as u8;
            let a2 = (alpha * 255.0 + dst.a() as f32 * inv).min(255.0) as u8;
            image.pixels_mut()[idx] = egui::Color32::from_rgba_premultiplied(r, g, bl, a2);
        }
    }
}
