//! Internationalization (i18n) support for mail-assistant-pro.
//!
//! Three built-in locales: Vietnamese (`vi`), English (`en`), German (`de`).
//! All catalogs are embedded at compile time via `include_str!` so they
//! work in both dev and release builds.
//!
//! Runtime catalogs in `i18n/<locale>/` (next to the binary) are loaded
//! to allow user-supplied overrides, but the built-in catalogs always
//! serve as the base.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

// ── Embedded catalogs ───────────────────────────────────────────────

const ENGLISH_YAML: &str = include_str!("../i18n/en/messages.yaml");
const VIETNAMESE_YAML: &str = include_str!("../i18n/vi/messages.yaml");
const GERMAN_YAML: &str = include_str!("../i18n/de/messages.yaml");

fn parse_yaml_catalog(yaml: &str) -> HashMap<&'static str, String> {
    let mut entries: Vec<(&'static str, String)> = Vec::new();
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim().trim_matches('"').trim_matches('\'');
        entries.push((Box::leak(key.to_string().into_boxed_str()), val.to_owned()));
    }
    entries.into_iter().collect()
}

static ENGLISH_CATALOG: LazyLock<HashMap<&'static str, String>> =
    LazyLock::new(|| parse_yaml_catalog(ENGLISH_YAML));
static VIETNAMESE_CATALOG: LazyLock<HashMap<&'static str, String>> =
    LazyLock::new(|| parse_yaml_catalog(VIETNAMESE_YAML));
static GERMAN_CATALOG: LazyLock<HashMap<&'static str, String>> =
    LazyLock::new(|| parse_yaml_catalog(GERMAN_YAML));

fn parse_runtime_yaml_catalog(yaml: &str) -> HashMap<String, String> {
    let mut entries = HashMap::new();
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let val = val.trim().trim_matches('"').trim_matches('\'');
        entries.insert(key.trim().to_owned(), val.to_owned());
    }
    entries
}

fn get_builtin_catalog(locale: &str) -> &'static HashMap<&'static str, String> {
    match locale {
        "vi" | "vie" => &VIETNAMESE_CATALOG,
        "de" | "ger" => &GERMAN_CATALOG,
        _ => &ENGLISH_CATALOG,
    }
}

// ── Locale ──────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locale {
    Vi,
    En,
    De,
}

impl Locale {
    pub const ALL: [Self; 3] = [Self::Vi, Self::En, Self::De];

    pub fn code(&self) -> &'static str {
        match self {
            Self::Vi => "vi",
            Self::En => "en",
            Self::De => "de",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Vi => "Tiếng Việt",
            Self::En => "English",
            Self::De => "Deutsch",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code.to_lowercase().as_str() {
            "vi" | "vie" => Some(Self::Vi),
            "en" | "eng" => Some(Self::En),
            "de" | "ger" => Some(Self::De),
            _ => None,
        }
    }

    fn from_system() -> Self {
        let sys_lang = get_system_locale().map(|s| {
            let parts: Vec<&str> = s.split(['-', '_']).collect();
            parts.first().map(|&p| p.to_lowercase()).unwrap_or_default()
        });

        match sys_lang.as_deref() {
            Some("vi") => Self::Vi,
            Some("de") => Self::De,
            _ => Self::En,
        }
    }
}

pub fn resolve_locale() -> Locale {
    if let Ok(code) = std::env::var("CODEX_LOCALE")
        && let Some(loc) = Locale::from_code(&code)
    {
        return loc;
    }
    Locale::from_system()
}

pub fn locale_from_config(config_locale: Option<&str>) -> Locale {
    if let Some(code) = config_locale
        && let Some(loc) = Locale::from_code(code)
    {
        return loc;
    }
    resolve_locale()
}

/// Current locale code — mutable global state updated by the GUI.
static CURRENT_LOCALE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

pub fn set_locale(locale_code: &str) {
    let mut loc = CURRENT_LOCALE.lock().unwrap();
    *loc = locale_code.to_owned();
}

/// Lookup a translated string for the currently active locale.
///
/// Resolution order: runtime overrides (from `i18n/<locale>/` next to the
/// binary) → built-in catalog → English fallback → key literal.
/// The executable's directory, resolved once per process: the binary does
/// not move while running, so runtime-override packs are looked up against
/// a cached root instead of a `current_exe()` syscall per string.
static EXE_DIR: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
});

pub fn translate(key: &str) -> String {
    let locale_code = CURRENT_LOCALE.lock().unwrap().clone();
    translate_with_override_dir(key, &locale_code, EXE_DIR.as_deref())
}

/// Substitute the first `{}` placeholder in `template` with `value`.
/// `translate()` performs no interpolation; the views call this helper
/// (SPEC-012 §12.7, mirroring the manual `status_text` pattern).
pub fn fill1(template: &str, value: &str) -> String {
    template.replacen("{}", value, 1)
}

/// Substitute two `{}` placeholders in order (SPEC-012 §12.7, same manual
/// pattern as `config.last_fetch`).
pub fn fill2(template: &str, first: &str, second: &str) -> String {
    fill1(&fill1(template, first), second)
}

/// Shared translation resolution with an injectable override root. This is
/// used by `translate()` with the executable directory and by unit tests with
/// a temporary directory.
fn translate_with_override_dir(
    key: &str,
    locale_code: &str,
    override_dir: Option<&Path>,
) -> String {
    // An empty locale is the default/English locale and its override pack is
    // therefore looked up in `i18n/en`.
    let override_locale = if locale_code.is_empty() {
        "en"
    } else {
        locale_code
    };
    if let Some(value) = lookup_runtime_override(override_dir, key, override_locale) {
        return value;
    }

    get_builtin_catalog(locale_code)
        .get(key)
        .cloned()
        .or_else(|| ENGLISH_CATALOG.get(key).cloned())
        .unwrap_or_else(|| key.to_owned())
}

/// Override packs are installed alongside the executable and do not change
/// while the process runs, so the first access caches the parsed catalog.
/// Missing or unreadable packs are cached as an empty catalog. Tests can use
/// `reset_runtime_override_cache()` to inject a different pack.
static RUNTIME_OVERRIDE_CATALOGS: LazyLock<
    std::sync::Mutex<HashMap<PathBuf, HashMap<String, String>>>,
> = LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn lookup_runtime_override(override_dir: Option<&Path>, key: &str, locale: &str) -> Option<String> {
    let override_dir = override_dir?;
    let catalog_path = override_dir.join("i18n").join(locale).join("messages.yaml");

    let mut catalogs = RUNTIME_OVERRIDE_CATALOGS.lock().unwrap();
    catalogs
        .entry(catalog_path.clone())
        .or_insert_with(|| {
            std::fs::read_to_string(catalog_path.as_path()).map_or_else(
                |_| HashMap::new(),
                |content| parse_runtime_yaml_catalog(&content),
            )
        })
        .get(key)
        .cloned()
}

#[macro_export]
macro_rules! t {
    ($key:literal) => {
        $crate::i18n::translate($key)
    };
}

fn get_system_locale() -> Option<String> {
    for var in &["LANG", "LANGUAGE", "LC_ALL"] {
        if let Ok(val) = std::env::var(var)
            && !val.is_empty()
        {
            return Some(val);
        }
    }

    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::prelude::OsStringExt;

        let mut locale_buf: [u16; 85] = [0; 85];
        let len = unsafe {
            windows_sys::Win32::Globalization::GetUserDefaultLocaleName(
                locale_buf.as_mut_ptr(),
                locale_buf.len() as i32,
            )
        };

        if len > 0 {
            let s = OsString::from_wide(&locale_buf[..len as usize])
                .to_string_lossy()
                .into_owned();
            return Some(s);
        }
    }

    None
}

/// Serialize locale-changing tests to avoid race conditions. Shared with
/// other modules' tests that indirectly change the locale (e.g.
/// `AppState::new` / `submit_config` call `set_locale`), so every test
/// that can mutate the global locale must hold this lock.
#[cfg(test)]
pub(crate) static LOCALE_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
fn reset_runtime_override_cache() {
    RUNTIME_OVERRIDE_CATALOGS.lock().unwrap().clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::LOCALE_TEST_MUTEX;

    /// Helper to temporarily set locale, with automatic restore on Drop.
    struct LocaleGuard(String);

    impl LocaleGuard {
        fn new(locale: &str) -> Self {
            let previous = CURRENT_LOCALE.lock().unwrap().clone();
            set_locale(locale);
            Self(previous)
        }
    }

    impl Drop for LocaleGuard {
        fn drop(&mut self) {
            set_locale(&self.0);
        }
    }

    #[test]
    fn locale_codes() {
        assert_eq!(Locale::Vi.code(), "vi");
        assert_eq!(Locale::En.code(), "en");
        assert_eq!(Locale::De.code(), "de");
    }

    #[test]
    fn locale_labels() {
        assert_eq!(Locale::Vi.label(), "Tiếng Việt");
        assert_eq!(Locale::En.label(), "English");
        assert_eq!(Locale::De.label(), "Deutsch");
    }

    #[test]
    fn locale_from_code() {
        assert_eq!(Locale::from_code("vi"), Some(Locale::Vi));
        assert_eq!(Locale::from_code("en"), Some(Locale::En));
        assert_eq!(Locale::from_code("de"), Some(Locale::De));
        assert_eq!(Locale::from_code("fr"), None);
        assert_eq!(Locale::from_code("ger"), Some(Locale::De));
    }

    #[test]
    fn locale_from_config_defaults() {
        let loc = locale_from_config(None);
        assert!(matches!(loc, Locale::En | Locale::Vi | Locale::De));
        let loc = locale_from_config(Some("fr"));
        assert!(matches!(loc, Locale::En | Locale::Vi | Locale::De));
        assert_eq!(locale_from_config(Some("vi")), Locale::Vi);
        assert_eq!(locale_from_config(Some("de")), Locale::De);
        assert_eq!(locale_from_config(Some("en")), Locale::En);
    }

    #[test]
    fn all_have_labels() {
        for loc in Locale::ALL {
            let label = loc.label();
            assert!(!label.is_empty(), "label for {:?} is empty", loc);
        }
    }

    #[test]
    fn english_catalog_has_expected_keys() {
        let keys: Vec<_> = ENGLISH_CATALOG.keys().copied().collect();
        assert!(keys.contains(&"config.title"));
        assert!(keys.contains(&"config.first_time_hint"));
        assert!(keys.contains(&"config.btn_close"));
        assert!(keys.contains(&"mailboxes.title"));
        assert!(keys.contains(&"config.last_fetch"));
        assert!(keys.contains(&"lang.title"));
    }

    #[test]
    fn english_catalog_has_expected_values() {
        assert_eq!(
            ENGLISH_CATALOG
                .get("config.title")
                .cloned()
                .unwrap_or_default(),
            "Mailbox configuration",
        );
        assert_eq!(
            ENGLISH_CATALOG
                .get("config.first_time_hint")
                .cloned()
                .unwrap_or_default(),
            "If this is your first time, set your email address and App Password below.",
        );
        assert_eq!(
            ENGLISH_CATALOG
                .get("config.btn_close")
                .cloned()
                .unwrap_or_default(),
            "Close",
        );
        assert_eq!(
            ENGLISH_CATALOG
                .get("lang.title")
                .cloned()
                .unwrap_or_default(),
            "Language",
        );
    }

    #[test]
    fn translate_english_fallback() {
        let _g = LOCALE_TEST_MUTEX.lock().unwrap();
        set_locale("en");
        assert_eq!(translate("config.title"), "Mailbox configuration");
    }

    #[test]
    fn translate_unknown_key_returns_key() {
        assert_eq!(
            translate("this.key.does.not.exist"),
            "this.key.does.not.exist",
        );
    }

    #[test]
    fn vi_translations_load_in_dev() {
        let _g = LOCALE_TEST_MUTEX.lock().unwrap();
        let _guard = LocaleGuard::new("vi");
        assert_eq!(translate("config.title"), "Cấu hình hộp thư");
        assert_eq!(translate("config.btn_save"), "Lưu");
        assert_eq!(translate("lang.title"), "Ngôn ngữ");
        assert_eq!(translate("config.btn_close"), "Đóng");
    }

    #[test]
    fn de_translations_load_in_dev() {
        let _g = LOCALE_TEST_MUTEX.lock().unwrap();
        let _guard = LocaleGuard::new("de");
        assert_eq!(translate("config.title"), "Postfach-Konfiguration");
        assert_eq!(translate("config.btn_save"), "Speichern");
        assert_eq!(translate("lang.title"), "Sprache");
        assert_eq!(translate("config.btn_close"), "Schließen");
    }

    #[test]
    fn tray_keys_exist_in_all_catalogs() {
        let keys = [
            "tray.configure",
            "tray.fetch_mails",
            "tray.start_auto_fetch",
            "tray.stop_auto_fetch",
            "tray.quit",
            "tray.err_already_running",
            "tray.err_unavailable",
            "tray.err_action_failed",
        ];
        for catalog in [&*ENGLISH_CATALOG, &*VIETNAMESE_CATALOG, &*GERMAN_CATALOG] {
            for key in keys {
                assert!(catalog.contains_key(key), "tray catalog is missing `{key}`");
            }
        }
    }

    #[test]
    fn provider_keys_exist_in_all_catalogs() {
        // SPEC-012 §12.7 / AC #11: every new key exists in all three locales.
        let keys = [
            "provider.unsupported",
            "provider.select_hint",
            "provider.detect_placeholder",
            "provider.mismatch",
            "provider.unsupported_mailbox",
            "config.email_address",
        ];
        for catalog in [&*ENGLISH_CATALOG, &*VIETNAMESE_CATALOG, &*GERMAN_CATALOG] {
            for key in keys {
                assert!(
                    catalog.contains_key(key),
                    "provider catalog is missing `{key}`"
                );
            }
        }
    }

    #[test]
    fn provider_value_assertions() {
        // SPEC-012 AC #11: value-level checks catch stale Gmail wording that
        // key-presence alone would miss.
        assert_eq!(
            ENGLISH_CATALOG.get("config.email_address").unwrap(),
            "Email address"
        );
        for catalog in [&*ENGLISH_CATALOG, &*VIETNAMESE_CATALOG, &*GERMAN_CATALOG] {
            for key in [
                "config.subtitle",
                "config.first_time_hint",
                "config.password_hint",
            ] {
                let value = catalog
                    .get(key)
                    .unwrap_or_else(|| panic!("missing `{key}`"));
                assert!(
                    !value.contains("Gmail"),
                    "`{key}` still mentions Gmail: {value}"
                );
            }
            // The hardcoded provider label is replaced by the registry label.
            assert!(
                !catalog.contains_key("config.mailbox_type_value"),
                "config.mailbox_type_value must be deleted"
            );
        }
    }

    #[test]
    fn fill_helpers_substitute_in_order() {
        assert_eq!(fill1("a {} b", "X"), "a X b");
        assert_eq!(fill1("no placeholder", "X"), "no placeholder");
        assert_eq!(
            fill2("'{}' belongs to {}", "gmail.com", "Gmail"),
            "'gmail.com' belongs to Gmail"
        );
    }

    #[test]
    fn switching_locales_works() {
        let _g = LOCALE_TEST_MUTEX.lock().unwrap();
        set_locale("en");
        assert_eq!(translate("lang.title"), "Language");
        set_locale("vi");
        assert_eq!(translate("lang.title"), "Ngôn ngữ");
        set_locale("de");
        assert_eq!(translate("lang.title"), "Sprache");
        set_locale("en");
        assert_eq!(translate("lang.title"), "Language");
    }

    fn unique_override_root() -> PathBuf {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mail-assistant-pro-i18n-{}-{}",
            std::process::id(),
            id
        ));
        std::fs::create_dir_all(&path).expect("create i18n test directory");
        path
    }

    fn write_override(root: &Path, locale: &str, content: &str) {
        let locale_dir = root.join("i18n").join(locale);
        std::fs::create_dir_all(&locale_dir).expect("create locale directory");
        std::fs::write(locale_dir.join("messages.yaml"), content).expect("write messages.yaml");
    }

    #[test]
    fn runtime_override_applies_to_english_and_empty_locale() {
        let _g = LOCALE_TEST_MUTEX.lock().unwrap();
        let root = unique_override_root();
        write_override(&root, "en", "config.title: Runtime English\n");
        reset_runtime_override_cache();

        {
            let _guard = LocaleGuard::new("en");
            assert_eq!(
                translate_with_override_dir("config.title", "en", Some(&root)),
                "Runtime English"
            );
        }

        {
            let _guard = LocaleGuard::new("");
            assert_eq!(
                translate_with_override_dir("config.title", "", Some(&root)),
                "Runtime English"
            );
        }
    }

    #[test]
    fn runtime_override_cache_is_stable_until_reset() {
        // The override cache is process-global: hold the shared test mutex so
        // no concurrently-running i18n test can reset it mid-assertion, and
        // start from a known empty cache.
        let _g = LOCALE_TEST_MUTEX.lock().unwrap();
        reset_runtime_override_cache();
        let root = unique_override_root();
        write_override(&root, "en", "config.title: Initial override\n");
        let initial = lookup_runtime_override(Some(&root), "config.title", "en");
        assert_eq!(initial.as_deref(), Some("Initial override"));

        write_override(&root, "en", "config.title: Updated override\n");
        let cached = lookup_runtime_override(Some(&root), "config.title", "en");
        assert_eq!(cached.as_deref(), Some("Initial override"));

        reset_runtime_override_cache();
        let refreshed = lookup_runtime_override(Some(&root), "config.title", "en");
        assert_eq!(refreshed.as_deref(), Some("Updated override"));
    }

    #[test]
    fn builtin_used_when_runtime_override_is_absent() {
        let _g = LOCALE_TEST_MUTEX.lock().unwrap();
        let root = unique_override_root();
        reset_runtime_override_cache();

        {
            let _guard = LocaleGuard::new("");
            assert_eq!(
                translate_with_override_dir("config.title", "", Some(&root)),
                "Mailbox configuration"
            );
        }

        {
            let _guard = LocaleGuard::new("vi");
            assert_eq!(
                translate_with_override_dir("config.title", "vi", Some(&root)),
                "Cấu hình hộp thư"
            );
        }
    }
}
