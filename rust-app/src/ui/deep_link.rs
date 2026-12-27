//! Deep-link single-field config views (SPEC-006 §6.13).
//!
//! When the agent runs `config --field <field>`, the GUI opens a compact
//! window (~300×170) with a single input, a "Confirm & close" button,
//! and no decoration chrome. On success the window closes immediately.

use eframe::egui;

use crate::backend::config as config_backend;
use crate::i18n;
use crate::ui::DeepLinkField;

/// Renders a single-field deep-link config view.
///
/// `input_text` is a mutable reference to the caller's persistent text
/// buffer — already initialised to the correct prefill value by the caller
/// before the first call. On subsequent frames it carries forward the
/// user's typed value.
///
/// `show_password` is a mutable reference to the caller's state so the
/// show/hide toggle persists across frames for the app-password view.
///
/// `want_focus` gives the input initial keyboard focus exactly once
/// (SPEC-006 §6.13.2 item 9): the caller sets it to `true` for the first
/// frame and the view flips it back. Requesting focus every frame would
/// steal the focus Tab just moved to the confirm button.
///
/// `error` is the caller-owned, frame-persistent inline-error slot
/// (SPEC-012 §12.4: on rejection the view stays open **and shows the inline
/// error**). It is set on a failed submit, cleared when the user edits the
/// input, and rendered every frame while set.
///
/// Returns `Some(true)` on success (value confirmed and saved), `Some(false)` on
/// error (error shown, keep open), or `None` while waiting for user input.
pub fn show(
    ui: &mut egui::Ui,
    field: DeepLinkField,
    data_dir: &std::path::Path,
    show_password: &mut bool,
    input_text: &mut String,
    error: &mut Option<String>,
    want_focus: bool,
) -> Option<bool> {
    match field {
        DeepLinkField::Email => {
            let title = i18n::translate("deep_link.email_title");
            let hint = i18n::translate("deep_link.email_hint");
            let btn = i18n::translate("deep_link.confirm_close");

            ui.heading(title);
            ui.label(egui::RichText::new(hint).size(13.0).weak());
            ui.add_space(4.0);

            let resp = ui.add(
                egui::TextEdit::singleline(input_text)
                    .desired_width(f32::INFINITY)
                    .hint_text("user@gmail.com"),
            );
            if want_focus {
                resp.request_focus();
            }
            // Editing the address invalidates a previously shown rejection.
            if resp.changed() {
                *error = None;
            }

            if let Some(err) = error.as_ref() {
                ui.label(
                    egui::RichText::new(err)
                        .color(egui::Color32::from_rgb(200, 60, 60))
                        .size(12.0),
                );
            }

            ui.add_space(4.0);
            if ui
                .add(egui::Button::new(btn).min_size(egui::vec2(140.0, 32.0)))
                .clicked()
            {
                let email = input_text.trim().to_owned();
                if email.is_empty() {
                    *error = Some(i18n::translate("deep_link.email_required"));
                } else if !email.contains('@') {
                    *error = Some(i18n::translate("deep_link.email_invalid"));
                } else {
                    // `update_email` owns the §12.4 re-detection; map the
                    // shared resolution error to the same inline texts as
                    // the GUI (SPEC-012 §12.4/§12.7).
                    match config_backend::update_email(data_dir, &email) {
                        Ok(_) => return Some(true),
                        Err(e) => *error = Some(crate::state::provider_error_text(&e)),
                    }
                }
            }
        }
        DeepLinkField::AppPassword => {
            let title = i18n::translate("deep_link.password_title");
            let hint = i18n::translate("deep_link.password_hint");
            let btn = i18n::translate("deep_link.confirm_close");

            ui.heading(title);
            ui.label(egui::RichText::new(hint).size(13.0).weak());
            ui.add_space(4.0);

            // Input row: text field + show/hide button side by side.
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(input_text)
                        .password(!*show_password)
                        .desired_width(210.0),
                );
                if want_focus {
                    resp.request_focus();
                }
                // Editing the value invalidates a previously shown rejection.
                if resp.changed() {
                    *error = None;
                }

                // Show/hide toggle — state lives in MailApp (passed in via &mut).
                if ui
                    .add(egui::Button::new("👁").sense(egui::Sense::click()))
                    .clicked()
                {
                    toggle_visibility(show_password);
                }
            });

            if let Some(err) = error.as_ref() {
                ui.label(
                    egui::RichText::new(err)
                        .color(egui::Color32::from_rgb(200, 60, 60))
                        .size(12.0),
                );
            }

            ui.add_space(4.0);
            if ui
                .add(egui::Button::new(btn).min_size(egui::vec2(140.0, 32.0)))
                .clicked()
            {
                // Persist verbatim (SPEC-001 §1.3); only a blank entry is
                // rejected. Trailing/leading spaces cannot occur in Gmail
                // app passwords, and interior spaces are significant.
                let app_password = input_text.clone();
                if app_password.trim().is_empty() {
                    *error = Some(i18n::translate("deep_link.password_required"));
                } else {
                    match config_backend::update_app_password(data_dir, &app_password) {
                        Ok(_) => return Some(true),
                        Err(e) => *error = Some(e),
                    }
                }
            }
        }
    }

    if error.is_some() {
        Some(false) // error shown; keep open for user to correct
    } else {
        None // still waiting
    }
}

/// Toggles password visibility (SPEC-006 §6.13.2 item 5, SPEC-004 §4.2).
///
/// The input buffer only ever holds text typed in the current session:
/// flipping visibility flips the mask flag and never loads the stored secret.
fn toggle_visibility(show_password: &mut bool) {
    *show_password = !*show_password;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mail-assistant-pro-test-toggle-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn save_password(dir: &std::path::Path, password: &str) {
        // SPEC-004 AC #17: fixed test machine key, never the real one.
        crate::backend::crypto::set_machine_key_override(Some("deeplink-test-machine"));
        let cfg = config_backend::AppConfig {
            locale: None,
            mailboxes: vec![config_backend::ImapMailboxConfig::new(
                "gmail",
                "user@gmail.com",
                password,
            )],
        };
        config_backend::save(dir, &cfg).unwrap();
    }

    /// Regression: hiding a typed password used to overwrite the buffer with
    /// a bullet placeholder, so "Confirm & close" rejected the value that was
    /// still on screen. Visibility must never mutate the buffer.
    #[test]
    fn toggling_hidden_keeps_typed_value() {
        let dir = temp_dir("typed");
        save_password(&dir, "stored-secret");
        let mut show = false;
        let text = "typed-secret".to_owned();

        toggle_visibility(&mut show); // hide -> show
        assert!(show);
        assert_eq!(text, "typed-secret");

        toggle_visibility(&mut show); // show -> hide
        assert!(!show);
        assert_eq!(text, "typed-secret");
        assert!(!text.trim().is_empty(), "confirm guard must accept it");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// First reveal of an untouched field never loads the stored secret
    /// (SPEC-004 §4.2, SPEC-006 §6.13.2 item 3).
    #[test]
    fn first_reveal_never_loads_stored_password() {
        let dir = temp_dir("reveal");
        save_password(&dir, "stored-secret");
        let mut show = false;
        let text = String::new();

        toggle_visibility(&mut show);
        assert!(show);
        assert!(text.is_empty(), "stored secret must not be loaded");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A full app-password deep-link frame never populates the buffer from
    /// stored config, even before the user types or toggles visibility.
    #[test]
    fn app_password_frame_never_prefills_stored_secret() {
        let dir = temp_dir("frame-reveal");
        save_password(&dir, "stored-secret");
        let ctx = egui::Context::default();
        let mut show_password = false;
        let mut text = String::new();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(300.0, 170.0),
            )),
            time: Some(0.0),
            ..Default::default()
        };
        let mut error = None;
        let out = ctx.run_ui(raw, |ui| {
            let _ = super::show(
                ui,
                DeepLinkField::AppPassword,
                &dir,
                &mut show_password,
                &mut text,
                &mut error,
                false,
            );
        });
        out.drop_without_applying_deltas();
        assert!(text.is_empty(), "stored secret must not be prefilled");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Hiding must not fabricate a placeholder value that could be persisted
    /// or mistaken for user input.
    #[test]
    fn hiding_never_injects_placeholder() {
        let dir = temp_dir("placeholder");
        let mut show = true;
        let text = String::new();

        toggle_visibility(&mut show);
        assert!(!show);
        assert!(text.is_empty());

        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod focus_tests {
    //! Keyboard-focus traversal for the deep-link views (SPEC-006 §6.13.2
    //! item 9): Tab/Shift+Tab move focus between the input and the buttons,
    //! and Enter on a focused button is equivalent to clicking it. These
    //! tests drive real egui frames with synthetic key events, proving the
    //! built-in focus system works with the one-shot focus flag in `show`.

    use super::*;
    use eframe::egui::{Event, Key, Modifiers, RawInput};

    const VIEWPORT: egui::Vec2 = egui::vec2(300.0, 170.0);

    /// One egui frame of the email deep-link view against a temp data dir.
    /// `error` is the caller-owned inline-error slot (as in the live app);
    /// returns `(focused_widget_id, show_result)`.
    fn frame(
        ctx: &egui::Context,
        events: Vec<Event>,
        data_dir: &std::path::Path,
        input_text: &mut String,
        error: &mut Option<String>,
        want_focus: bool,
    ) -> (Option<egui::Id>, Option<bool>) {
        // Monotonic time: egui skips idle frames, and a skipped frame would
        // consume the Tab event without running the UI (the focus
        // transition needs the pass that renders the widgets).
        static TIME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let t = TIME.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as f64 / 60.0;
        let raw = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), VIEWPORT)),
            time: Some(t),
            events,
            ..Default::default()
        };
        let mut show_result = None;
        let out = ctx.run_ui(raw, |ui| {
            show_result = show(
                ui,
                DeepLinkField::Email,
                data_dir,
                &mut false,
                input_text,
                error,
                want_focus,
            );
        });
        out.drop_without_applying_deltas();
        // egui applies next-frame focus at the START of a pass: settle each
        // key event with an extra idle frame before reading the result.
        let idle = RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), VIEWPORT)),
            time: Some(t + 1.0 / 60.0),
            ..Default::default()
        };
        let out2 = ctx.run_ui(idle, |ui| {
            let _ = show(
                ui,
                DeepLinkField::Email,
                data_dir,
                &mut false,
                input_text,
                error,
                false,
            );
        });
        out2.drop_without_applying_deltas();
        let focused = ctx.memory(|mem| mem.focused());
        (focused, show_result)
    }

    fn key_event(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed,
            modifiers,
            repeat: false,
        }
    }

    fn tab() -> Event {
        key_event(Key::Tab, true, Modifiers::NONE)
    }
    fn shift_tab() -> Event {
        key_event(
            Key::Tab,
            true,
            Modifiers {
                shift: true,
                ..Modifiers::NONE
            },
        )
    }
    fn enter() -> Event {
        key_event(Key::Enter, true, Modifiers::NONE)
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mail-assistant-pro-test-focus-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn tab_moves_focus_from_input_to_confirm_button() {
        let dir = temp_dir("tab");
        let ctx = egui::Context::default();
        let mut text = String::new();
        let mut error = None;

        // Frame 0: the view opens; the one-shot focus request lands on the
        // input (the email view has no other widgets before it).
        let (focused0, _) = frame(&ctx, vec![], &dir, &mut text, &mut error, true);
        let input_id = focused0.expect("input must start focused");

        // Frame 1: Tab moves focus off the input — the view must not steal
        // it back (regression guard for per-frame request_focus()).
        let (focused1, _) = frame(&ctx, vec![tab()], &dir, &mut text, &mut error, false);
        assert!(focused1.is_some());
        assert_ne!(
            focused1,
            Some(input_id),
            "Tab must move focus off the input"
        );

        // The next focusable widget in declaration order is the confirm
        // button; with no input the save errors inline, so verify focus
        // then Tab once more to confirm traversal wraps back to the input.
        let (focused2, _) = frame(&ctx, vec![tab()], &dir, &mut text, &mut error, false);
        assert_eq!(
            focused2,
            Some(input_id),
            "Tab from the last focusable widget must wrap to the input"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn shift_tab_walks_backwards_to_the_input() {
        let dir = temp_dir("shift-tab");
        let ctx = egui::Context::default();
        let mut text = String::new();
        let mut error = None;

        let (focused0, _) = frame(&ctx, vec![], &dir, &mut text, &mut error, true);
        let input_id = focused0.expect("input must start focused");

        // Shift+Tab with the input focused wraps to the last focusable
        // widget (the confirm button), then back to the input.
        let (focused1, _) = frame(&ctx, vec![shift_tab()], &dir, &mut text, &mut error, false);
        assert_ne!(focused1, Some(input_id));
        let (focused2, _) = frame(&ctx, vec![shift_tab()], &dir, &mut text, &mut error, false);
        assert_eq!(
            focused2,
            Some(input_id),
            "Shift+Tab from the first widget must wrap to the input"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// SPEC-012 §12.4 regression: a rejected submit must keep the inline
    /// error visible across frames. The error used to be a per-frame local
    /// that was reset before the label rendered, so rejections were silent.
    #[test]
    fn rejected_submit_keeps_inline_error_visible() {
        // Deterministic English assertion + no machine-key leak to whichever
        // test reuses this thread (thread-local override seam).
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        crate::i18n::set_locale("en");
        crate::backend::crypto::set_machine_key_override(Some("deeplink-error-test"));
        let dir = temp_dir("err");
        let ctx = egui::Context::default();
        let mut text = String::new(); // empty -> submit rejected
        let mut error = None;

        // Focus the input, Tab to the confirm button, Enter to click it.
        let (focused0, _) = frame(&ctx, vec![], &dir, &mut text, &mut error, true);
        let input_id = focused0.expect("input starts focused");
        let (focused1, _) = frame(&ctx, vec![tab()], &dir, &mut text, &mut error, false);
        assert_ne!(focused1, focused0);
        let (_, result) = frame(&ctx, vec![enter()], &dir, &mut text, &mut error, false);
        assert_eq!(result, Some(false), "empty email must be rejected");
        let err = error.clone().expect("rejection must set the inline error");
        assert!(err.contains("email"), "unexpected error text: {err}");

        // The error survives the next frame (window stays open, label shown).
        let (_, result2) = frame(&ctx, vec![], &dir, &mut text, &mut error, false);
        assert_eq!(result2, Some(false));
        assert_eq!(error.as_deref(), Some(err.as_str()), "error must persist");

        // Focus wraps from the confirm button back to the input, and a typed
        // character (a real widget edit — external buffer mutation does not
        // trigger `changed()`) clears the stale rejection.
        let (focused_wrap, _) = frame(&ctx, vec![tab()], &dir, &mut text, &mut error, false);
        assert_eq!(focused_wrap, Some(input_id), "Tab must wrap to the input");
        let _ = frame(
            &ctx,
            vec![Event::Text("user@".to_owned())],
            &dir,
            &mut text,
            &mut error,
            false,
        );
        assert!(error.is_none(), "editing the input must clear the error");

        crate::backend::crypto::set_machine_key_override(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enter_on_focused_confirm_button_saves() {
        crate::backend::crypto::set_machine_key_override(Some("deeplink-test-machine"));
        let dir = temp_dir("enter");
        let cfg = config_backend::AppConfig {
            locale: None,
            mailboxes: vec![config_backend::ImapMailboxConfig::new(
                "gmail",
                "user@gmail.com",
                "secret",
            )],
        };
        config_backend::save(&dir, &cfg).unwrap();
        let ctx = egui::Context::default();
        let mut text = "new-focus-test@gmail.com".to_owned();
        let mut error = None;

        // Frame 0 grants the input focus; Tab hands it to the confirm
        // button.
        let (focused0, _) = frame(&ctx, vec![], &dir, &mut text, &mut error, true);
        assert!(focused0.is_some());
        let (focused1, _) = frame(&ctx, vec![tab()], &dir, &mut text, &mut error, false);
        assert_ne!(focused1, focused0);

        // Enter on the focused button must act as a click: the value saves
        // and the view reports success.
        let (focused2, result) = frame(&ctx, vec![enter()], &dir, &mut text, &mut error, false);
        assert_eq!(
            result,
            Some(true),
            "Enter with the confirm button focused must save"
        );
        let _ = focused2;

        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap())
                .unwrap();
        let email = saved["mailboxes"][0]["email"].as_str().unwrap();
        assert_eq!(email, "new-focus-test@gmail.com");

        std::fs::remove_dir_all(&dir).ok();
    }
}
