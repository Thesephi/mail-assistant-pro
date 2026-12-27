//! Tray / menu-bar adapter (SPEC-010).
//!
//! One icon per full-GUI process. The menu is exactly four plain-language
//! action items: Configure, Fetch mails, Start/Stop auto-fetch, Quit. This module
//! is the projection of existing GUI/CLI operations — it owns no business
//! logic and never panics on platform failures: `install` returns `None`
//! and the app keeps running with its failover behavior (Close = quit).

/// User intent emitted by the tray menu. The app resolves each action
/// through the existing backend functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Configure,
    FetchMails,
    StartAutoFetch,
    StopAutoFetch,
    Quit,
}

#[cfg(feature = "tray")]
pub use imp::Tray;

/// Feature-disabled builds: no tray, same surface (SPEC-010 §10.3).
#[cfg(not(feature = "tray"))]
pub struct Tray;

#[cfg(not(feature = "tray"))]
impl Tray {
    pub fn install(_ctx: &egui::Context) -> Option<Self> {
        None
    }

    pub fn poll(&mut self) -> Vec<TrayAction> {
        Vec::new()
    }

    pub fn set_fetching(&mut self, _fetching: bool) {}

    pub fn set_auto_fetch_running(&mut self, _running: bool) {}
}

#[cfg(feature = "tray")]
mod imp {
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, channel};

    use egui::Context;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

    use super::TrayAction;
    use crate::i18n;

    /// Monochrome envelope glyph, used as a macOS template image and as the
    /// notification-area/SNI icon elsewhere (SPEC-010 §10.10).
    const ICON_BYTES: &[u8] = include_bytes!("../../assets/tray-template.png");

    /// A second installation in the same process is unsound: tray-icon's
    /// event handlers are process-global.
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    enum Event {
        Action(TrayAction),
    }

    pub struct Tray {
        _icon: TrayIcon,
        fetch_item: MenuItem,
        auto_item: MenuItem,
        fetching: bool,
        auto_running: Option<bool>,
        rx: Receiver<Event>,
    }

    impl Tray {
        /// Best-effort install. `None` on any platform/menu/icon failure.
        pub fn install(ctx: &Context) -> Option<Self> {
            if INSTALLED.swap(true, Ordering::SeqCst) {
                return None;
            }

            let (tx, rx) = channel::<Event>();
            let sender = Arc::new(Mutex::new(tx));

            // Menu events -> channel + repaint (so a hidden/idle window
            // still wakes up immediately).
            let menu_sender = sender.clone();
            let menu_ctx = ctx.clone();
            MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
                if let Some(action) = action_for_id(&event.id.0) {
                    if let Ok(tx) = menu_sender.lock() {
                        let _ = tx.send(Event::Action(action));
                    }
                    menu_ctx.request_repaint();
                }
            })));

            // Windows double-click opens the window (SPEC-010 §10.5).
            let icon_sender = sender.clone();
            let icon_ctx = ctx.clone();
            TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
                if matches!(event, TrayIconEvent::DoubleClick { .. }) {
                    if let Ok(tx) = icon_sender.lock() {
                        let _ = tx.send(Event::Action(TrayAction::Configure));
                    }
                    icon_ctx.request_repaint();
                }
            }));

            let menu = Menu::new();
            // Identity chrome only: native header semantics on macOS 14+ and
            // a disabled item on older systems; it never sends a menu event.
            // The divider separates it from the four action items.
            let title = i18n::translate("app_name");
            let app_name = PredefinedMenuItem::section_header(&title);
            let divider = PredefinedMenuItem::separator();
            menu.append(&app_name).ok()?;
            menu.append(&divider).ok()?;
            let configure =
                MenuItem::with_id("configure", i18n::translate("tray.configure"), true, None);
            let fetch = MenuItem::with_id(
                "fetch_mails",
                i18n::translate("tray.fetch_mails"),
                true,
                None,
            );
            let auto = MenuItem::with_id(
                "toggle_auto_fetch",
                i18n::translate("tray.start_auto_fetch"),
                true,
                None,
            );
            let quit = MenuItem::with_id("quit", i18n::translate("tray.quit"), true, None);
            menu.append(&configure).ok()?;
            menu.append(&fetch).ok()?;
            menu.append(&auto).ok()?;
            menu.append(&quit).ok()?;

            let icon = load_icon()?;
            let tray = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip(i18n::translate("app_name"))
                .with_icon_templated(icon)
                .build()
                .ok()?;

            Some(Self {
                _icon: tray,
                fetch_item: fetch,
                auto_item: auto,
                fetching: false,
                auto_running: None,
                rx,
            })
        }

        /// Non-blocking drain. The toggle is resolved against the last known
        /// auto-fetch state; the app still re-checks the live daemon PID
        /// before acting, so a stale label can never spawn a second daemon.
        pub fn poll(&mut self) -> Vec<TrayAction> {
            let mut actions = Vec::new();
            while let Ok(event) = self.rx.try_recv() {
                let Event::Action(action) = event;
                let action = match action {
                    // Sentinel: resolve here where the label state lives.
                    TrayAction::StartAutoFetch if self.auto_running == Some(true) => {
                        TrayAction::StopAutoFetch
                    }
                    other => other,
                };
                actions.push(action);
            }
            actions
        }

        pub fn set_fetching(&mut self, fetching: bool) {
            if self.fetching == fetching {
                return;
            }
            self.fetching = fetching;
            self.fetch_item.set_enabled(!fetching);
        }

        pub fn set_auto_fetch_running(&mut self, running: bool) {
            if self.auto_running == Some(running) {
                return;
            }
            self.auto_running = Some(running);
            let key = if running {
                "tray.stop_auto_fetch"
            } else {
                "tray.start_auto_fetch"
            };
            self.auto_item.set_text(i18n::translate(key));
        }
    }

    /// Map a menu id to an action. Unknown ids are ignored (forward-compat).
    fn action_for_id(id: &str) -> Option<TrayAction> {
        match id {
            "configure" => Some(TrayAction::Configure),
            "fetch_mails" => Some(TrayAction::FetchMails),
            // Sentinel: `poll` swaps this for Stop when auto-fetch is live.
            "toggle_auto_fetch" => Some(TrayAction::StartAutoFetch),
            "quit" => Some(TrayAction::Quit),
            _ => None,
        }
    }

    fn load_icon() -> Option<Icon> {
        let image = image::load_from_memory(ICON_BYTES).ok()?.into_rgba8();
        let (width, height) = image.dimensions();
        Icon::from_rgba(image.into_raw(), width, height).ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn menu_ids_map_to_actions() {
            assert_eq!(action_for_id("configure"), Some(TrayAction::Configure));
            assert_eq!(action_for_id("fetch_mails"), Some(TrayAction::FetchMails));
            assert_eq!(
                action_for_id("toggle_auto_fetch"),
                Some(TrayAction::StartAutoFetch)
            );
            assert_eq!(action_for_id("quit"), Some(TrayAction::Quit));
            assert_eq!(action_for_id("unknown"), None);
            // Identity chrome has no event ID and therefore never maps to
            // a TrayAction.
            assert_eq!(action_for_id("app_name"), None);
        }

        #[test]
        fn icon_asset_is_a_valid_png() {
            let img = image::load_from_memory(ICON_BYTES).expect("tray-template.png");
            assert_eq!(img.width(), 36);
            assert_eq!(img.height(), 36);
        }
    }
}
