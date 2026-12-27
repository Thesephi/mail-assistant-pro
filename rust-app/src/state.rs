//! Shared UI<->backend state and command/result channels (SPEC-006 §6.1).
//!
//! Mailbox management (SPEC-001 §1.2, SPEC-009): the app opens directly at
//! the Mailboxes view (no auth gate, SPEC-001 §1.1); navigation is
//! Mailboxes → Config. The Mailboxes view lists every configured mailbox;
//! over-quota mailboxes in free builds are `gated` (visible, never
//! fetched/edited/removed).

use std::sync::mpsc;

use crate::backend::{config, fetcher, provider};
use crate::i18n;
use crate::ui::{Toast, ViewState};

/// Window-close decision (SPEC-010 §10.7): hiding is allowed only while a
/// tray icon exists — otherwise the window would be unrecoverable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    Hide,
    Quit,
}

pub fn close_outcome(tray_active: bool) -> CloseOutcome {
    if tray_active {
        CloseOutcome::Hide
    } else {
        CloseOutcome::Quit
    }
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    FetchFinished(fetcher::FetchResult),
}

/// One row of the Mailbox Management view (SPEC-001 §1.2).
#[derive(Debug, Clone)]
pub struct MailboxRow {
    pub id: String,
    pub email: String,
    pub provider: String,
    pub enabled: bool,
    /// True when this build may not use the mailbox (SPEC-009 §9.1).
    pub gated: bool,
    /// Human-readable fetch status, e.g. "never fetched" or a timestamp.
    pub substatus: String,
}

pub struct AppState {
    pub data_dir: std::path::PathBuf,
    pub view: ViewState,
    pub toasts: Vec<Toast>,
    // ── Mailbox management (SPEC-001 §1.2) ──
    pub mailbox_rows: Vec<MailboxRow>,
    /// Index into `config.mailboxes` edited by the Config view.
    pub editing_index: usize,
    /// Stable id of the mailbox whose Config form is open. Config-form
    /// mutations resolve this id again so an externally-shifted
    /// `editing_index` cannot write to the wrong mailbox.
    pub editing_mailbox_id: Option<String>,
    /// Add-mailbox form open (modal in the Mailboxes view).
    pub mb_add_open: bool,
    /// Selected provider id; `None` = unselected (SPEC-012 §12.3).
    pub mb_form_provider: Option<String>,
    /// True while the selection came from the email-domain heuristic; any
    /// explicit pick flips it to `false` (SPEC-012 §12.3).
    pub mb_form_provider_auto: bool,
    /// Inline add-form error (rendered above Add; blocks the button).
    /// Already translated/substituted — `translate()` does no interpolation.
    pub mb_form_error: Option<String>,
    pub mb_form_email: String,
    pub mb_form_password: String,
    pub mb_form_show_password: bool,
    pub mb_form_interval: String,
    pub mb_form_retro: String,
    pub mb_form_enabled: bool,
    // ── Mailbox config form (Config view, SPEC-001 §1.3, SPEC-012 §12.9) ──
    /// Provider id of the mailbox being edited (renders the Mailbox type row).
    pub cfg_provider: String,
    /// True once the user picks a provider in the Config drop-down; an
    /// untouched stored value is never an explicit resolution override.
    pub cfg_provider_touched: bool,
    /// Inline Config-view save error (SPEC-012 §12.4); never disables Save.
    pub cfg_form_error: Option<String>,
    pub cfg_email: String,
    pub cfg_app_password: String,
    pub cfg_show_password: bool,
    pub cfg_interval: String,
    pub cfg_retro: String,
    pub cfg_locale: String,
    pub fetching: bool,
    pub last_result: Option<fetcher::FetchResult>,
    /// True while a tray icon is installed (set by the app each frame).
    /// Read-only for views: it selects Close = hide vs. failover quit
    /// (SPEC-010 §10.7).
    pub tray_active: bool,
    /// Unix-secs deadline of the transient Save-button checkmark
    /// (SPEC-001 §1.3); `None` when the checkmark is not showing.
    pub save_check_until: Option<f64>,
    pub tx: mpsc::Sender<UiEvent>,
    pub rx: mpsc::Receiver<UiEvent>,
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl AppState {
    pub fn new(data_dir: std::path::PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        // No auth gate (SPEC-001 §1.1): the Mailboxes view is the entry
        // point; a stored locale wins, otherwise the OS default.
        let cfg_locale = match config::load(&data_dir) {
            Some(cfg) => i18n::locale_from_config(cfg.locale.as_deref())
                .code()
                .to_owned(),
            None => i18n::resolve_locale().code().to_owned(),
        };

        // Activate the locale so translate() uses it immediately.
        i18n::set_locale(&cfg_locale);

        let mut state = Self {
            view: ViewState::Mailboxes,
            toasts: Vec::new(),
            mailbox_rows: Vec::new(),
            editing_index: 0,
            editing_mailbox_id: None,
            mb_add_open: false,
            mb_form_provider: None,
            mb_form_provider_auto: false,
            mb_form_error: None,
            mb_form_email: String::new(),
            mb_form_password: String::new(),
            mb_form_show_password: false,
            mb_form_interval: format_schedule_hours(config::DEFAULT_INTERVAL_HOURS),
            mb_form_retro: format_schedule_hours(config::DEFAULT_RETRO_HOURS),
            mb_form_enabled: true,
            cfg_provider: String::new(),
            cfg_provider_touched: false,
            cfg_form_error: None,
            cfg_email: String::new(),
            cfg_app_password: String::new(),
            cfg_show_password: false,
            cfg_interval: format_schedule_hours(config::DEFAULT_INTERVAL_HOURS),
            cfg_retro: format_schedule_hours(config::DEFAULT_RETRO_HOURS),
            cfg_locale,
            fetching: false,
            last_result: None,
            tray_active: false,
            save_check_until: None,
            data_dir,
            tx,
            rx,
        };

        // SPEC-001 §1.2: the first Mailbox Management frame must reflect the
        // persisted catalog, not an empty in-memory list.
        state.load_mailbox_rows();
        state
    }

    pub fn toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            is_error,
            born: now_secs(),
        });
        if self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
    }

    pub fn expire_toasts(&mut self) {
        let now = now_secs();
        self.toasts.retain(|t| now - t.born < 4.0);
    }

    pub fn poll_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                UiEvent::FetchFinished(result) => {
                    self.fetching = false;
                    // No toast: the Config-view status line already shows
                    // the fetch result or error; a second notification is
                    // redundant (and the toast strip renders poorly).
                    if let Some(err) = result.errors.first() {
                        eprintln!("[fetch] {err}");
                    }
                    self.last_result = Some(result);
                }
            }
        }
    }

    /// Whether the Save-button checkmark window is active (SPEC-001 §1.3).
    pub fn save_check_active(&self) -> bool {
        self.save_check_until.is_some_and(|t| now_secs() < t)
    }

    /// Kick off one fetch cycle on a background thread. `smart` selects the
    /// backend: `true` runs the smart widened-window cycle (SPEC-011, used by
    /// the tray "Fetch mails"), `false` the plain configured-window cycle
    /// (the config-view "Fetch now" button). The re-entry guard and the
    /// `FetchFinished` event are shared by both paths.
    pub fn start_fetch(&mut self, smart: bool) {
        if self.fetching {
            return;
        }
        // Set synchronously so the UI can disable the Fetch button and
        // swap in the spinner immediately (SPEC-001 §1.3); cleared by
        // the FetchFinished event below.
        self.fetching = true;
        // Clear any stale fetch result (incl. errors from a previous
        // mailbox or click) so the status line never misattributes it.
        self.last_result = None;
        let tx = self.tx.clone();
        let data_dir = self.data_dir.clone();
        std::thread::spawn(move || {
            // Panic guard: the `fetching` flag is only cleared by the
            // FetchFinished event, so a panicking cycle must still report —
            // otherwise the Fetch button stays disabled until restart.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => {
                        if smart {
                            rt.block_on(fetcher::run_cycle_smart(&data_dir))
                                .into_fetch_result()
                        } else {
                            rt.block_on(fetcher::run_cycle(&data_dir))
                        }
                    }
                    Err(e) => fetcher::FetchResult {
                        fetched: 0,
                        new_conversations: 0,
                        errors: vec![e.to_string()],
                        touched: Vec::new(),
                        mailbox_succeeded: false,
                    },
                }
            }))
            .unwrap_or_else(|_| fetcher::FetchResult {
                fetched: 0,
                new_conversations: 0,
                errors: vec!["fetch task failed".to_owned()],
                touched: Vec::new(),
                mailbox_succeeded: false,
            });
            let _ = tx.send(UiEvent::FetchFinished(result));
        });
    }

    /// Kick off one fetch cycle for **only the mailbox being edited** in the
    /// Config view (SPEC-001 §1.3, v0.24): `fetcher::run_cycle_one` connects
    /// to the selected mailbox alone — no other mailbox is fetched and no
    /// other fetch index is touched. Same re-entry guard, synchronous
    /// `fetching` flag, and `FetchFinished` event as [`Self::start_fetch`]
    /// (which remains the all-mailbox path used by the tray).
    pub fn start_fetch_selected(&mut self) {
        if self.fetching {
            return;
        }
        // Re-resolve the selected mailbox by its stable id. If it disappeared
        // since the Config view was opened, never hit whatever row now sits
        // at the old index.
        let Some(index) = self.resolve_selected_mailbox() else {
            return;
        };
        self.fetching = true;
        // Clear any stale fetch result (incl. errors from a previous
        // mailbox or click) so the status line never misattributes it.
        self.last_result = None;
        let tx = self.tx.clone();
        let data_dir = self.data_dir.clone();
        std::thread::spawn(move || {
            // Panic guard: same re-entry contract as [`Self::start_fetch`].
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt.block_on(fetcher::run_cycle_one(&data_dir, index)),
                    Err(e) => fetcher::FetchResult {
                        fetched: 0,
                        new_conversations: 0,
                        errors: vec![e.to_string()],
                        touched: Vec::new(),
                        mailbox_succeeded: false,
                    },
                }
            }))
            .unwrap_or_else(|_| fetcher::FetchResult {
                fetched: 0,
                new_conversations: 0,
                errors: vec!["fetch task failed".to_owned()],
                touched: Vec::new(),
                mailbox_succeeded: false,
            });
            let _ = tx.send(UiEvent::FetchFinished(result));
        });
    }

    /// Footer Close (SPEC-006 §6.5, SPEC-010 §10.7): hide the window when
    /// a tray icon is active; otherwise quit through the unified shutdown
    /// sequence (bounded auto-fetch stop, then exit).
    pub fn request_close(&self, ctx: &egui::Context) {
        match close_outcome(self.tray_active) {
            CloseOutcome::Hide => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            CloseOutcome::Quit => self.request_quit(ctx),
        }
    }

    /// Unified exit path (SPEC-010 §10.7): stop auto-fetch (bounded ≤ 3 s
    /// total), then close all viewports. Never hangs, even if the daemon
    /// cannot be stopped.
    pub fn request_quit(&self, ctx: &egui::Context) {
        let _ = fetcher::stop_daemon_wait(&self.data_dir, std::time::Duration::from_secs(2));
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    // ── Mailbox management (SPEC-001 §1.2) ─────────────────────────

    /// Reload the Mailbox Management rows from `data/config.json`.
    pub fn load_mailbox_rows(&mut self) {
        self.mailbox_rows.clear();
        let cfg = match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => cfg,
            config::LoadStatus::Missing => return,
            config::LoadStatus::Quarantined(path) => {
                let message = format!("config was corrupt and quarantined at {}", path.display());
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), message),
                    true,
                );
                return;
            }
            config::LoadStatus::Error(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return;
            }
        };
        for (i, mb) in cfg.mailboxes.iter().enumerate() {
            let index = fetcher::mailbox_status(&self.data_dir, &mb.id);
            let substatus = match index.last_fetch {
                Some(ts) => {
                    let tmpl = i18n::translate("mailboxes.last_fetch");
                    tmpl.replace("{}", &ts)
                }
                None => i18n::translate("mailboxes.never_fetched"),
            };
            self.mailbox_rows.push(MailboxRow {
                id: mb.id.clone(),
                email: mb.email.clone(),
                provider: mb.provider.clone(),
                enabled: mb.enabled,
                gated: cfg.is_gated(i),
                substatus,
            });
        }
    }

    /// Whether the Add mailbox button is enabled in this build/state
    /// (SPEC-009 §9.3): free builds disable it once the quota is reached.
    pub fn add_enabled(&self) -> bool {
        self.mailbox_rows.len() < provider::mailbox_quota()
    }

    pub fn open_add_form(&mut self) {
        self.mb_add_open = true;
        // Opens unselected — detection fills it in from the email
        // (SPEC-012 §12.3; the old hardcoded `gmail` default is gone).
        self.mb_form_provider = None;
        self.mb_form_provider_auto = false;
        self.mb_form_error = None;
        self.mb_form_email.clear();
        self.mb_form_password.clear();
        self.mb_form_show_password = false;
        self.mb_form_interval = "1".to_owned();
        self.mb_form_retro = "24".to_owned();
        self.mb_form_enabled = true;
    }

    pub fn close_add_form(&mut self) {
        self.mb_add_open = false;
    }

    /// Re-run the domain heuristic after an email-field edit in the add
    /// form (SPEC-012 §12.3). Pure state, unit-testable without egui:
    /// - `Supported` → select that provider, `auto = true` (detection wins).
    /// - `KnownUnsupported` → clear ANY selection and set the inline
    ///   "currently unsupported provider" error.
    /// - `Unknown` → keep a manual selection, drop an auto-selected one.
    pub fn update_add_form_detection(&mut self) {
        match provider::detect_provider(&self.mb_form_email) {
            provider::DomainMatch::Supported(spec) => {
                self.mb_form_provider = Some(spec.id.to_owned());
                self.mb_form_provider_auto = true;
                self.mb_form_error = None;
            }
            provider::DomainMatch::KnownUnsupported(domain) => {
                self.mb_form_provider = None;
                self.mb_form_provider_auto = false;
                self.mb_form_error = Some(i18n::fill1(
                    &i18n::translate("provider.unsupported"),
                    domain,
                ));
            }
            provider::DomainMatch::Unknown => {
                if self.mb_form_provider_auto {
                    self.mb_form_provider = None;
                    self.mb_form_provider_auto = false;
                }
                self.mb_form_error = None;
            }
        }
    }

    /// Explicit pick in the add-form drop-down (SPEC-012 §12.3). A
    /// known-unsupported domain stays blocked until the email changes; a
    /// mismatch error is cleared so the user can pick the matching provider.
    pub fn select_add_form_provider(&mut self, id: &str) {
        self.mb_form_provider = Some(id.to_owned());
        self.mb_form_provider_auto = false;
        if !matches!(
            provider::detect_provider(&self.mb_form_email),
            provider::DomainMatch::KnownUnsupported(_)
        ) {
            self.mb_form_error = None;
        }
    }

    /// Explicit pick in the Config-view drop-down (SPEC-012 §12.3/§12.9):
    /// marks the stored provider as an explicit override.
    pub fn select_cfg_provider(&mut self, id: &str) {
        self.cfg_provider = id.to_owned();
        self.cfg_provider_touched = true;
        self.cfg_form_error = None;
    }

    /// Save the add-mailbox form (SPEC-001 §1.3). Quota-gated (SPEC-009).
    pub fn submit_add_mailbox(&mut self) -> bool {
        if !self.add_enabled() {
            self.toast(i18n::translate("mailboxes.quota"), true);
            return false;
        }
        let email = self.mb_form_email.trim().to_owned();
        let password = self.mb_form_password.clone();
        if email.is_empty() {
            self.toast(i18n::translate("mailboxes.email_required"), true);
            return false;
        }
        if password.is_empty() {
            self.toast(i18n::translate("mailboxes.pw_required"), true);
            return false;
        }
        // A known-unsupported domain keeps Add blocked until the email
        // changes (SPEC-012 §12.3).
        if self.mb_form_error.is_some() {
            return false;
        }
        // Shared resolution: no selection falls through to detection; a
        // mismatch/unsupported/invalid outcome becomes the inline error.
        let provider_id = match provider::resolve_provider(&email, self.mb_form_provider.as_deref())
        {
            Ok(spec) => spec.id.to_owned(),
            Err(err) => {
                self.mb_form_error = Some(provider_error_text(&err));
                return false;
            }
        };
        let _lock = match config::lock(&self.data_dir) {
            Ok(l) => l,
            Err(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        let mut cfg = match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => cfg,
            config::LoadStatus::Missing => config::AppConfig::initial(),
            config::LoadStatus::Quarantined(path) => {
                let message = format!("config was corrupt and quarantined at {}", path.display());
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), message),
                    true,
                );
                return false;
            }
            config::LoadStatus::Error(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        let interval = parse_schedule_hours(&self.mb_form_interval, config::DEFAULT_INTERVAL_HOURS);
        let retro = parse_schedule_hours(&self.mb_form_retro, config::DEFAULT_RETRO_HOURS);
        let mut mb = config::ImapMailboxConfig::new(&provider_id, &email, &password);
        mb.fetch_interval_hours = interval;
        mb.fetch_retro_hours = retro;
        mb.enabled = self.mb_form_enabled;
        cfg.mailboxes.push(mb);
        let save_failed_s = i18n::translate("toast_save_failed");
        if let Err(e) = config::save(&self.data_dir, &cfg) {
            self.toast(format!("{} {}", save_failed_s, e), true);
            return false;
        }
        self.mb_add_open = false;
        self.mb_form_error = None;
        self.load_mailbox_rows();
        self.toast(i18n::translate("mailboxes.added"), false);
        true
    }

    /// Remove a mailbox by its immutable id (SPEC-001 §1.2). Gated
    /// mailboxes are read-only in free builds (SPEC-009 §9.3); data files stay.
    /// A stale clickable row can never remove an unrelated mailbox.
    pub fn remove_mailbox_by_id(&mut self, id: &str) -> bool {
        let id = id.to_owned();
        let _lock = match config::lock(&self.data_dir) {
            Ok(l) => l,
            Err(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        let mut cfg = match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => cfg,
            config::LoadStatus::Missing => return false,
            config::LoadStatus::Quarantined(path) => {
                let message = format!("config was corrupt and quarantined at {}", path.display());
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), message),
                    true,
                );
                return false;
            }
            config::LoadStatus::Error(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        if let Some(index) = cfg.mailbox_by_id(&id) {
            if !cfg.is_gated(index) {
                cfg.mailboxes.remove(index);
                let save_failed_s = i18n::translate("toast_save_failed");
                if let Err(e) = config::save(&self.data_dir, &cfg) {
                    self.toast(format!("{} {}", save_failed_s, e), true);
                    return false;
                }
                self.editing_index = self
                    .editing_index
                    .min(cfg.mailboxes.len().saturating_sub(1));
                self.load_mailbox_rows();
                self.toast(i18n::translate("mailboxes.removed"), false);
                return true;
            }
        } else {
            self.load_mailbox_rows();
            self.toast(i18n::translate("mailboxes.gone"), true);
            return false;
        }
        self.toast(i18n::translate("mailboxes.paid_only"), true);
        false
    }

    /// Legacy index-based removal retained for tests and non-view callers;
    /// the Mailboxes view uses [`Self::remove_mailbox_by_id`].
    pub fn remove_mailbox(&mut self, index: usize) -> bool {
        let _lock = match config::lock(&self.data_dir) {
            Ok(l) => l,
            Err(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        let mut cfg = match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => cfg,
            config::LoadStatus::Missing => return false,
            config::LoadStatus::Quarantined(path) => {
                let message = format!("config was corrupt and quarantined at {}", path.display());
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), message),
                    true,
                );
                return false;
            }
            config::LoadStatus::Error(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        if index >= cfg.mailboxes.len() || cfg.is_gated(index) {
            self.toast(i18n::translate("mailboxes.paid_only"), true);
            return false;
        }
        cfg.mailboxes.remove(index);
        let save_failed_s = i18n::translate("toast_save_failed");
        if let Err(e) = config::save(&self.data_dir, &cfg) {
            self.toast(format!("{} {}", save_failed_s, e), true);
            return false;
        }
        self.editing_index = self
            .editing_index
            .min(cfg.mailboxes.len().saturating_sub(1));
        self.load_mailbox_rows();
        self.toast(i18n::translate("mailboxes.removed"), false);
        true
    }

    /// Open the Config view for the mailbox with the given immutable id
    /// (SPEC-001 §1.2). If the sidebar row was stale, the id is resolved
    /// again against the current config, never the snapshot index.
    pub fn open_mailbox_config_by_id(&mut self, id: &str) {
        let Some(cfg) = (match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => Some(cfg),
            config::LoadStatus::Missing => None,
            config::LoadStatus::Quarantined(path) => {
                let message = format!("config was corrupt and quarantined at {}", path.display());
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), message),
                    true,
                );
                None
            }
            config::LoadStatus::Error(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                None
            }
        }) else {
            self.load_mailbox_rows();
            self.toast(i18n::translate("mailboxes.gone"), true);
            return;
        };
        let Some(index) = cfg.mailbox_by_id(id) else {
            self.load_mailbox_rows();
            self.toast(i18n::translate("mailboxes.gone"), true);
            return;
        };
        self.editing_index = index;
        self.editing_mailbox_id = Some(cfg.mailboxes[index].id.clone());
        // Per-mailbox fetch state: never carry a stale result (or a
        // transient save checkmark) over from another mailbox.
        self.last_result = None;
        self.save_check_until = None;
        self.load_config_form();
        self.view = ViewState::Config;
    }

    /// Legacy index-based entry point retained for tests and non-view
    /// callers; the Mailboxes view uses [`Self::open_mailbox_config_by_id`].
    pub fn open_mailbox_config(&mut self, index: usize) {
        let id = match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => cfg.mailboxes.get(index).map(|m| m.id.clone()),
            _ => None,
        };
        match id {
            Some(id) => self.open_mailbox_config_by_id(&id),
            None => {
                self.load_mailbox_rows();
                self.toast(i18n::translate("mailboxes.gone"), true);
            }
        }
    }

    // ── Mailbox config form (Config view) ──────────────────────────

    /// Resolve the Config-form target again from its stable id. This is the
    /// one place where a click-time index may catch up with an externally
    /// changed config file (or fail safely if that mailbox is gone).
    fn resolve_selected_mailbox(&mut self) -> Option<usize> {
        match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => {
                let id = self.editing_mailbox_id.as_deref()?;
                let index = cfg.mailbox_by_id(id)?;
                self.editing_index = index;
                Some(index)
            }
            _ => None,
        }
    }

    pub fn load_config_form(&mut self) {
        let loaded = match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => Some(cfg),
            config::LoadStatus::Missing => None,
            config::LoadStatus::Quarantined(path) => {
                let message = format!("config was corrupt and quarantined at {}", path.display());
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), message),
                    true,
                );
                None
            }
            config::LoadStatus::Error(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                None
            }
        };
        if let Some(cfg) = loaded {
            let idx = self
                .editing_index
                .min(cfg.mailboxes.len().saturating_sub(1));
            if let Some(mb) = cfg.mailboxes.get(idx) {
                // SPEC-012 §12.9: the Mailbox type row renders from state —
                // the view never reads data/config.json itself.
                self.cfg_provider = mb.provider.clone();
                self.cfg_provider_touched = false;
                self.cfg_form_error = None;
                self.cfg_email = mb.email.clone();
                self.cfg_interval = format_schedule_hours(mb.fetch_interval_hours);
                self.cfg_retro = format_schedule_hours(mb.fetch_retro_hours);
                self.cfg_app_password = String::new();
                // SPEC-004 §4.9.5: explain why the credential must be
                // re-entered (the field is empty, exactly like first use).
                if let Some(err) = mb.secret_error {
                    let key = match err {
                        config::SecretError::DifferentMachine => "config.toast_cred_machine",
                        config::SecretError::Corrupted => "config.toast_cred_corrupt",
                    };
                    self.toast(i18n::translate(key), true);
                }
            }
            if let Some(ref stored) = cfg.locale
                && i18n::Locale::from_code(stored).is_some()
            {
                self.cfg_locale = stored.clone();
            }
        }
        // Activate the loaded locale.
        i18n::set_locale(&self.cfg_locale);
    }

    /// Save the Config form into the mailbox being edited
    /// (SPEC-001 §1.3). A blank App Password preserves the stored secret.
    pub fn submit_config(&mut self) -> bool {
        let _lock = match config::lock(&self.data_dir) {
            Ok(l) => l,
            Err(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        let mut cfg = match config::load_status(&self.data_dir) {
            config::LoadStatus::Loaded(cfg) => cfg,
            config::LoadStatus::Missing => {
                self.toast(i18n::translate("config.toast_no_config"), true);
                return false;
            }
            config::LoadStatus::Quarantined(path) => {
                let message = format!("config was corrupt and quarantined at {}", path.display());
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), message),
                    true,
                );
                return false;
            }
            config::LoadStatus::Error(e) => {
                self.toast(
                    format!("{} {}", i18n::translate("toast_save_failed"), e),
                    true,
                );
                return false;
            }
        };
        let Some(mailbox_id) = self.editing_mailbox_id.as_deref() else {
            self.toast(i18n::translate("config.toast_no_config"), true);
            return false;
        };
        let Some(idx) = cfg.mailbox_by_id(mailbox_id) else {
            self.load_mailbox_rows();
            self.toast(i18n::translate("mailboxes.gone"), true);
            return false;
        };
        let Some(mb) = cfg.mailboxes.get(idx) else {
            self.toast(i18n::translate("config.toast_no_config"), true);
            return false;
        };
        let email = self.cfg_email.trim().to_owned();
        let password = self.cfg_app_password.clone();
        if password.is_empty() && mb.app_password.is_empty() {
            self.toast(i18n::translate("config.toast_pw_required"), true);
            return false;
        }
        // SPEC-012 §12.4: re-detect on the new address BEFORE any in-memory
        // mutation. An untouched stored provider is not an explicit override:
        // an `Unknown` domain keeps the stored provider (custom domains stay
        // bound to their explicitly-picked provider), and only an unconfigured
        // mailbox (provider `""`) with no explicit pick is rejected. Shared
        // with the CLI (`resolve_for_mutation`) so every surface agrees.
        let resolve_email = if email.is_empty() {
            mb.email.clone()
        } else {
            email.clone()
        };
        let stored_provider = mb.provider.clone();
        let explicit = self
            .cfg_provider_touched
            .then_some(self.cfg_provider.as_str());
        let provider_id = match crate::cli::provider_cli::resolve_for_mutation(
            &resolve_email,
            explicit,
            Some(stored_provider.as_str()),
        ) {
            Ok(spec) => spec.id.to_owned(),
            Err(err) => {
                self.cfg_form_error = Some(provider_error_text(&err));
                return false;
            }
        };
        let interval = parse_schedule_hours(&self.cfg_interval, config::DEFAULT_INTERVAL_HOURS);
        let retro = parse_schedule_hours(&self.cfg_retro, config::DEFAULT_RETRO_HOURS);
        let Some(mb) = cfg.mailboxes.get_mut(idx) else {
            return false;
        };
        mb.provider = provider_id;
        self.cfg_form_error = None;
        let mut email_changed = false;
        if !email.is_empty() && email != mb.email {
            email_changed = config::set_email_preserving_id(mb, &email);
        }
        if !password.is_empty() {
            mb.app_password = password;
        }
        mb.fetch_interval_hours = interval;
        mb.fetch_retro_hours = retro;
        if i18n::Locale::from_code(&self.cfg_locale).is_some() {
            cfg.locale = Some(self.cfg_locale.clone());
        }
        let save_failed_s = i18n::translate("toast_save_failed");
        if let Err(e) = config::save(&self.data_dir, &cfg) {
            self.toast(format!("{} {}", save_failed_s, e), true);
            return false;
        }
        if email_changed
            && let Err(e) =
                fetcher::reset_dedup_for_email_change(&self.data_dir, &cfg.mailboxes[idx].id)
        {
            self.toast(format!("{} {}", save_failed_s, e), true);
            return false;
        }
        self.cfg_app_password = String::new();
        // Activate the new locale immediately (in case it changed on this save).
        i18n::set_locale(&self.cfg_locale);
        self.load_mailbox_rows();
        // Transient success feedback: checkmark on the Save button for 2s
        // (SPEC-001 §1.3) — no toast.
        self.save_check_until = Some(now_secs() + 2.0);
        true
    }
}

/// Translate a shared-resolution error into the inline GUI message
/// (SPEC-012 §12.3/§12.4/§12.7). `translate()` does no interpolation:
/// `provider.unsupported` has one `{}`, `provider.mismatch` has two,
/// substituted in order. Shared by the add form, the Config view, and the
/// deep-link email view.
pub(crate) fn provider_error_text(err: &provider::ProviderError) -> String {
    match err {
        provider::ProviderError::InvalidEmail { .. } => i18n::translate("deep_link.email_invalid"),
        provider::ProviderError::Unsupported { domain } => {
            i18n::fill1(&i18n::translate("provider.unsupported"), domain)
        }
        provider::ProviderError::Mismatch { domain, given } => {
            let label = provider::provider_spec(given).map_or(given.as_str(), |s| s.label);
            i18n::fill2(&i18n::translate("provider.mismatch"), domain, label)
        }
        provider::ProviderError::UnknownProviderId { id } => {
            format!("unsupported provider '{id}'")
        }
        provider::ProviderError::Persistence { message } => {
            format!("{} {}", i18n::translate("toast_save_failed"), message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC-010 §10.7: Close never hides without a tray icon.
    #[test]
    fn close_hides_only_with_tray() {
        assert_eq!(close_outcome(true), CloseOutcome::Hide);
        assert_eq!(close_outcome(false), CloseOutcome::Quit);
    }

    /// SPEC-001 §1.3: the Config view persists the App Password verbatim
    /// (spaces included); only a blank entry preserves the stored secret.
    #[test]
    fn submit_config_persists_app_password_verbatim() {
        // submit_config() sets the global locale; hold the shared locale
        // test lock so it cannot race with i18n's locale assertions.
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        // SPEC-004 AC #17: fixed test machine key, never the real one.
        crate::backend::crypto::set_machine_key_override(Some("state-test-machine"));
        let dir = std::env::temp_dir().join(format!(
            "map-state-pw-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = config::AppConfig::initial();
        cfg.mailboxes.push(config::ImapMailboxConfig::new(
            "gmail",
            "user@gmail.com",
            "oldsecret",
        ));
        config::save(&dir, &cfg).unwrap();

        let mut state = AppState::new(dir.clone());
        state.open_mailbox_config(0);
        state.cfg_email = "user@gmail.com".to_owned();

        // Spaced (display-form) passwords persist unchanged.
        state.cfg_app_password = "  abcd efgh  ".to_owned();
        assert!(state.submit_config());
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes[0].app_password, "  abcd efgh  ");

        // Blank preserves the stored secret.
        state.cfg_app_password = String::new();
        assert!(state.submit_config());
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes[0].app_password, "  abcd efgh  ");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// SPEC-001 §1.3: clicking "Fetch now" sets the fetching flag
    /// synchronously (the button disables + shows a spinner until the
    /// fetch thread reports back). A second click while in flight is a
    /// no-op.
    #[test]
    fn start_fetch_sets_fetching_flag_and_ignores_reentry() {
        // AppState::new() sets the global locale; hold the shared locale
        // test lock so it cannot race with i18n's locale assertions.
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "map-state-fetch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let mut state = AppState::new(dir.clone());
        assert!(!state.fetching);
        state.start_fetch(false);
        assert!(state.fetching, "fetching must be true right after click");
        state.start_fetch(false); // re-entry guard: still fetching
        assert!(state.fetching);
        // Let the spawned fetch thread finish and deliver its event so
        // no stray work outlives the test.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            state.poll_events();
            if !state.fetching || std::time::Instant::now() > deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!state.fetching, "fetching must clear after completion");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// SPEC-001 §1.2: a configured mailbox must be visible in the very
    /// first GUI frame. Regression: startup previously left mailbox rows
    /// empty until some unrelated mutation reloaded them.
    #[test]
    fn startup_surfaces_corrupt_config_quarantine() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("startup-corrupt");
        std::fs::write(dir.join("config.json"), "{ not json").unwrap();

        let state = AppState::new(dir.clone());
        assert!(
            state
                .toasts
                .iter()
                .any(|t| t.is_error && t.text.contains("quarantined")),
            "expected corruption toast, got {:?}",
            state.toasts
        );
        assert!(!dir.join("config.json").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn startup_loads_existing_mailbox_rows() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        // SPEC-004 §4.9.6: fixed test machine key, never the real one.
        crate::backend::crypto::set_machine_key_override(Some("state-test-machine"));
        let dir = std::env::temp_dir().join(format!(
            "map-state-startup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = config::AppConfig::initial();
        cfg.mailboxes.push(config::ImapMailboxConfig::new(
            "gmail",
            "startup@gmail.com",
            "stored-secret",
        ));
        config::save(&dir, &cfg).unwrap();

        let state = AppState::new(dir.clone());
        assert_eq!(state.mailbox_rows.len(), 1);
        let row = &state.mailbox_rows[0];
        assert_eq!(row.email, "startup@gmail.com");
        assert_eq!(row.provider, "gmail");
        assert!(row.enabled);
        assert!(!row.gated);

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    // ── SPEC-012 §12.3/§12.4 GUI unit tests (AC #4, #5) ──────────

    fn spec012_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "map-state-spec012-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn store_mailbox(dir: &std::path::Path, provider: &str, email: &str) {
        crate::backend::crypto::set_machine_key_override(Some("state-test-machine"));
        let mut cfg = config::AppConfig::initial();
        cfg.mailboxes
            .push(config::ImapMailboxConfig::new(provider, email, "pw"));
        config::save(dir, &cfg).unwrap();
    }

    /// AC #4: typing a supported address auto-selects its provider with no
    /// drop-down interaction.
    #[test]
    fn add_form_auto_detects_supported_domain() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("detect");
        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");

        state.open_add_form();
        state.mb_form_email = "user@gmail.com".to_owned();
        state.update_add_form_detection();
        assert_eq!(state.mb_form_provider.as_deref(), Some("gmail"));
        assert!(state.mb_form_provider_auto);
        assert!(state.mb_form_error.is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// AC #4: a known non-IMAP domain clears any selection, sets the inline
    /// error, and Add stays blocked (nothing is written).
    #[test]
    fn add_form_known_unsupported_blocks_add() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("unsupported");
        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");

        state.open_add_form();
        state.mb_form_email = "user@gmail.com".to_owned();
        state.update_add_form_detection();
        assert_eq!(state.mb_form_provider.as_deref(), Some("gmail"));

        state.mb_form_email = "user@outlook.com".to_owned();
        state.update_add_form_detection();
        assert!(state.mb_form_provider.is_none(), "selection must clear");
        let err = state.mb_form_error.clone().expect("inline error");
        assert!(err.contains("outlook.com"), "{err}");

        state.mb_form_password = "pw".to_owned();
        assert!(!state.submit_add_mailbox());
        assert!(config::load(&dir).is_none(), "no config written");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// AC #4: unknown domain keeps a manual pick, drops an auto pick.
    #[test]
    fn add_form_unknown_domain_keeps_manual_selection_only() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("unknown");
        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");

        state.open_add_form();
        state.select_add_form_provider("fastmail");
        state.mb_form_email = "someone@mycompany.com".to_owned();
        state.update_add_form_detection();
        assert_eq!(
            state.mb_form_provider.as_deref(),
            Some("fastmail"),
            "a manual pick survives an unknown domain"
        );
        assert!(!state.mb_form_provider_auto);
        assert!(state.mb_form_error.is_none());

        // An auto-selected value is cleared instead.
        state.mb_form_email = "user@gmail.com".to_owned();
        state.update_add_form_detection();
        assert_eq!(state.mb_form_provider.as_deref(), Some("gmail"));
        state.mb_form_email = "someone@mycompany.com".to_owned();
        state.update_add_form_detection();
        assert!(state.mb_form_provider.is_none());
        assert!(!state.mb_form_provider_auto);
        assert!(state.mb_form_error.is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// AC #4: Add without a selection fails with the unsupported message.
    #[test]
    fn add_form_without_selection_fails_unsupported() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("no-pick");
        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");

        state.open_add_form();
        state.mb_form_email = "someone@mycompany.com".to_owned();
        state.update_add_form_detection();
        state.mb_form_password = "pw".to_owned();
        assert!(!state.submit_add_mailbox());
        let err = state.mb_form_error.clone().expect("inline error");
        assert!(err.contains("mycompany.com"), "{err}");
        assert!(config::load(&dir).is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// AC #4: a supported domain + conflicting manual pick → mismatch error.
    #[test]
    fn add_form_conflicting_pick_shows_mismatch() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("mismatch");
        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");

        state.open_add_form();
        state.mb_form_email = "user@gmail.com".to_owned();
        state.update_add_form_detection();
        state.select_add_form_provider("yahoo");
        state.mb_form_password = "pw".to_owned();
        assert!(!state.submit_add_mailbox());
        let err = state.mb_form_error.clone().expect("inline error");
        assert!(err.contains("gmail.com"), "{err}");
        assert!(err.contains("Yahoo Mail"), "{err}");
        assert!(config::load(&dir).is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// AC #5: changing a stored yahoo mailbox's email to a gmail address
    /// switches its provider on save — an untouched stored value is not an
    /// explicit override.
    #[test]
    fn config_email_change_switches_provider() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("switch");
        store_mailbox(&dir, "yahoo", "old@yahoo.com");

        let old_id = config::load(&dir).unwrap().mailboxes[0].id.clone();
        let index_path = dir.join(format!("fetch-index-{old_id}.json"));
        let index = serde_json::json!({
            "seen_message_ids": ["gui-old-message"],
            "seen_uids": [13],
            "last_success_fetch": "2026-12-26T00:00:00Z",
            "conversation_of": {"gui-old-message": "old.md"},
        });
        std::fs::write(&index_path, serde_json::to_string(&index).unwrap()).unwrap();
        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        state.open_mailbox_config(0);
        assert_eq!(state.cfg_provider, "yahoo");
        assert!(!state.cfg_provider_touched);

        state.cfg_email = "new@gmail.com".to_owned();
        assert!(state.submit_config());
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes[0].provider, "gmail");
        assert_eq!(cfg.mailboxes[0].email, "new@gmail.com");
        assert_eq!(cfg.mailboxes[0].id, old_id);
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
        assert_eq!(after["seen_message_ids"].as_array().unwrap().len(), 0);
        assert_eq!(after["seen_uids"].as_array().unwrap().len(), 0);
        assert_eq!(after["conversation_of"].as_object().unwrap().len(), 0);
        assert!(after["last_success_fetch"].is_null());

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// AC #5: a known-unsupported email is rejected and the config file is
    /// byte-unchanged (detection before mutation, no partial write).
    #[test]
    fn config_email_change_to_unsupported_writes_nothing() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("reject");
        store_mailbox(&dir, "gmail", "user@gmail.com");
        let before = std::fs::read(dir.join("config.json")).unwrap();

        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        state.open_mailbox_config(0);
        state.cfg_email = "user@outlook.com".to_owned();
        assert!(!state.submit_config());
        let err = state.cfg_form_error.clone().expect("inline error");
        assert!(err.contains("outlook.com"), "{err}");
        let after = std::fs::read(dir.join("config.json")).unwrap();
        assert_eq!(before, after, "rejected save must not touch the file");

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// SPEC-012 §12.4: an existing mailbox with a set provider **keeps** it
    /// on an `Unknown` domain — an untouched stored value is not an explicit
    /// override, and an untouched custom-domain save must not be stranded
    /// (the old GUI code rejected it). AC #5: an explicit Fastmail pick
    /// still rebinds the custom domain and persists.
    #[test]
    fn config_custom_domain_untouched_keeps_provider() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("custom");
        store_mailbox(&dir, "gmail", "u@mycompany.com");

        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        state.open_mailbox_config(0);
        // Untouched: the Unknown domain keeps the stored provider, so the
        // save succeeds instead of failing with "unsupported provider".
        assert!(
            state.submit_config(),
            "untouched custom-domain save must succeed (§12.4)"
        );
        assert!(state.cfg_form_error.is_none());
        let cfg = config::load(&dir).unwrap();
        assert_eq!(
            cfg.mailboxes[0].provider, "gmail",
            "stored provider is kept"
        );

        // An explicit pick still rebinds the custom domain (AC #5).
        state.open_mailbox_config(0);
        state.select_cfg_provider("fastmail");
        assert!(state.submit_config());
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes[0].provider, "fastmail");

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// AC #5: a pick that conflicts with the stored domain blocks the save.
    #[test]
    fn config_conflicting_pick_blocks_save() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("conflict");
        store_mailbox(&dir, "gmail", "user@gmail.com");

        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        state.open_mailbox_config(0);
        state.select_cfg_provider("yahoo");
        assert!(!state.submit_config());
        let err = state.cfg_form_error.clone().expect("inline error");
        assert!(err.contains("gmail.com"), "{err}");
        assert!(err.contains("Yahoo Mail"), "{err}");
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes[0].provider, "gmail");

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// SPEC-012 §12.4: a `provider: ""` mailbox cannot be saved until the
    /// user picks one; then the custom domain saves with that provider.
    #[test]
    fn config_placeholder_mailbox_requires_pick() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("placeholder");
        store_mailbox(&dir, "", "");

        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        state.open_mailbox_config(0);
        assert_eq!(state.cfg_provider, "");
        state.cfg_email = "u@mycompany.com".to_owned();
        assert!(!state.submit_config());
        assert!(state.cfg_form_error.is_some());

        state.select_cfg_provider("fastmail");
        assert!(state.submit_config());
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes[0].provider, "fastmail");
        assert_eq!(cfg.mailboxes[0].email, "u@mycompany.com");

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A Mailboxes-view row snapshot can contain a stale index. Removal is
    /// addressed by the immutable mailbox id, so whichever row currently
    /// occupies that index is never removed by mistake.
    #[test]
    fn remove_mailbox_by_id_handles_stale_snapshot_index() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        crate::backend::crypto::set_machine_key_override(Some("state-test-machine"));
        let dir = spec012_dir("remove-by-id-stale");

        let mut cfg = config::AppConfig::initial();
        cfg.mailboxes.push(config::ImapMailboxConfig::new(
            "gmail",
            "first@gmail.com",
            "pw",
        ));
        cfg.mailboxes.push(config::ImapMailboxConfig::new(
            "yahoo",
            "second@yahoo.com",
            "pw",
        ));
        config::save(&dir, &cfg).unwrap();

        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        let snapshot = state.mailbox_rows.clone();
        assert_eq!(snapshot.len(), 2);
        let target_id = snapshot[1].id.clone();

        // Simulate an external reorder between row rendering and the click:
        // the clicked id now has a different index.
        let mut current = config::AppConfig::initial();
        current.mailboxes.push(config::ImapMailboxConfig::new(
            "yahoo",
            "second@yahoo.com",
            "pw",
        ));
        current.mailboxes.push(config::ImapMailboxConfig::new(
            "gmail",
            "first@gmail.com",
            "pw",
        ));
        config::save(&dir, &current).unwrap();

        assert!(state.remove_mailbox_by_id(&target_id));
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes.len(), 1);
        assert_eq!(cfg.mailboxes[0].email, "first@gmail.com");
        assert_ne!(state.mailbox_rows[0].id, target_id);

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// When a clicked id disappeared from the current config, neither
    /// removal nor configuring may mutate whatever mailbox replaced it.
    #[test]
    fn missing_mailbox_id_toasts_and_writes_nothing() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        crate::backend::crypto::set_machine_key_override(Some("state-test-machine"));
        let dir = spec012_dir("missing-id");

        let mut cfg = config::AppConfig::initial();
        cfg.mailboxes.push(config::ImapMailboxConfig::new(
            "gmail",
            "original@gmail.com",
            "pw",
        ));
        config::save(&dir, &cfg).unwrap();

        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        let removed_id = state.mailbox_rows[0].id.clone();
        let mut external = config::AppConfig::initial();
        external.mailboxes.push(config::ImapMailboxConfig::new(
            "yahoo",
            "replacement@yahoo.com",
            "pw",
        ));
        config::save(&dir, &external).unwrap();
        let before = std::fs::read(dir.join("config.json")).unwrap();

        assert!(!state.remove_mailbox_by_id(&removed_id));
        assert!(
            state
                .toasts
                .iter()
                .any(|t| t.is_error && t.text == "Mailbox no longer exists.")
        );
        assert_eq!(state.mailbox_rows.len(), 1);
        assert_eq!(state.mailbox_rows[0].email, "replacement@yahoo.com");
        assert_eq!(
            config::load(&dir).unwrap().mailboxes[0].email,
            "replacement@yahoo.com"
        );

        state.open_mailbox_config_by_id(&removed_id);
        assert!(matches!(state.view, ViewState::Mailboxes));
        assert!(
            state
                .toasts
                .iter()
                .any(|t| t.is_error && t.text == "Mailbox no longer exists.")
        );
        let after = std::fs::read(dir.join("config.json")).unwrap();
        assert_eq!(before, after);

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The Config form retains the edited mailbox's id. If that mailbox was
    /// removed externally, a save must fail instead of clamping onto
    /// whichever entry now occupies the old index.
    #[test]
    fn submit_config_missing_mailbox_id_fails_safely() {
        let _g = crate::i18n::LOCALE_TEST_MUTEX.lock().unwrap();
        let dir = spec012_dir("submit-missing-id");
        store_mailbox(&dir, "gmail", "original@gmail.com");

        let mut state = AppState::new(dir.clone());
        i18n::set_locale("en");
        state.open_mailbox_config(0);
        let _removed_id = state.editing_mailbox_id.clone().expect("editing id");

        let mut external = config::AppConfig::initial();
        external.mailboxes.push(config::ImapMailboxConfig::new(
            "yahoo",
            "replacement@yahoo.com",
            "pw",
        ));
        config::save(&dir, &external).unwrap();
        let before = std::fs::read(dir.join("config.json")).unwrap();

        state.cfg_email = "attacker@gmail.com".to_owned();
        state.cfg_app_password = "new-secret".to_owned();
        assert!(!state.submit_config());
        assert!(
            state
                .toasts
                .iter()
                .any(|t| t.is_error && t.text == "Mailbox no longer exists."),
            "expected missing-mailbox toast, got {:?}",
            state.toasts
        );
        assert_eq!(state.mailbox_rows.len(), 1);
        assert_eq!(state.mailbox_rows[0].email, "replacement@yahoo.com");
        let after = std::fs::read(dir.join("config.json")).unwrap();
        assert_eq!(before, after, "the wrong mailbox must never be written");
        let cfg = config::load(&dir).unwrap();
        assert_eq!(cfg.mailboxes[0].email, "replacement@yahoo.com");

        crate::backend::crypto::set_machine_key_override(None);
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// Parse a schedule field the user typed (SPEC-001 §1.3): fractional hours,
/// clamped into the accepted range; an empty or unparsable field falls back
/// to the field's default.
pub fn parse_schedule_hours(raw: &str, default: f64) -> f64 {
    match raw.trim().parse::<f64>() {
        Ok(n) => config::clamp_schedule_hours(n),
        Err(_) => config::clamp_schedule_hours(default),
    }
}

/// Render a schedule value for a text field: integral values show as `1`
/// and `24`, fractional ones keep up to 2 decimals (`0.25`, `1.5`).
pub fn format_schedule_hours(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        let s = format!("{:.2}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}
