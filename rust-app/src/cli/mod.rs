//! CLI face — the agent interface (SPEC-006 §6.4).
//!
//! JSON-first: success payloads on stdout as single-line JSON, errors as
//! `{"error": "<stable_code>", "message": "..."}` on stderr with a
//! non-zero exit. No command may ever print secrets.

mod config_cmd;
mod conversations;
mod daemon_cmd;
mod fetch_cmd;
mod field_cmd;
mod mailbox_cmd;
pub(crate) mod provider_cli;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

pub use field_cmd::FieldName;

/// mail-assistant-pro — self-contained Gmail assistant
///
/// SPEC-008 §8.5: the version line carries the build-profile stamp,
/// e.g. `mail-assistant-pro 0.3.0 (free)`.
#[derive(Parser, Debug)]
#[command(
    name = "mail-assistant-pro",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("MAIL_TIER"), ")"),
    about
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Run the headless fetch daemon (agent-internal).
    #[arg(long, hide = true)]
    pub daemon: bool,

    /// Render a view offscreen to a PNG and exit (visual verification).
    #[arg(long)]
    pub screenshot: Option<PathBuf>,

    /// View to render with --screenshot.
    #[arg(long, value_enum)]
    pub view: Option<crate::ui::ViewName>,

    /// State to render with --screenshot.
    #[arg(long, value_enum)]
    pub state: Option<crate::ui::StateName>,

    /// Theme to render with --screenshot (defaults to light).
    #[arg(long, value_enum)]
    pub theme: Option<crate::ui::ThemeName>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Read or update the mailbox configuration
    Config {
        /// Open the GUI deep-link to a single-field config view (agent-guided)
        #[arg(long, value_name = "FIELD")]
        field: Option<String>,
        #[command(subcommand)]
        command: Option<ConfigSub>,
    },
    /// Run fetch cycles
    #[command(subcommand)]
    Fetch(FetchCommand),
    /// Smart fetch: widen each mailbox's retro window on the fly to cover
    /// everything since its last successful fetch (SPEC-011). One-shot —
    /// the config is never written.
    FetchSmart,
    /// Manage the headless fetch daemon
    #[command(subcommand)]
    Daemon(DaemonCommand),
    /// Show daemon + fetch state
    Status,
    /// List or show conversation files
    #[command(subcommand)]
    Conversations(ConversationsCommand),
    /// Manage mailboxes (SPEC-009 — quota-gated in free builds)
    #[command(subcommand)]
    Mailbox(MailboxCommand),
}

#[derive(Subcommand, Debug)]
pub enum MailboxCommand {
    /// List configured mailboxes (gated ones marked)
    List,
    /// Add a mailbox (paid plan may add more than one)
    Add {
        #[arg(long)]
        email: String,
        /// App password read from stdin (preferred secret-input channel)
        #[arg(long)]
        app_password_stdin: bool,
        /// DEPRECATED: pass the app password directly. Accepted for one
        /// release with a warning; use --app-password-stdin instead.
        #[arg(long)]
        app_password: Option<String>,
        /// Provider registry id; inferred from the email domain when omitted
        /// (SPEC-012 §12.5)
        #[arg(long)]
        provider: Option<String>,
        /// Fetch cadence in fractional hours (>= 0.05, SPEC-001 §1.3)
        #[arg(long)]
        interval: Option<f64>,
        /// Retro window in fractional hours (>= 0.05, SPEC-001 §1.3)
        #[arg(long)]
        retro: Option<f64>,
    },
    /// Edit a mailbox (blank app-password preserves the stored secret)
    Edit {
        /// Mailbox id (from `mailbox list`)
        id: String,
        #[arg(long)]
        email: Option<String>,
        /// App password read from stdin (preferred secret-input channel)
        #[arg(long)]
        app_password_stdin: bool,
        /// DEPRECATED: pass the app password directly. Accepted for one
        /// release with a warning; use --app-password-stdin instead.
        #[arg(long)]
        app_password: Option<String>,
        /// Fetch cadence in fractional hours (>= 0.05, SPEC-001 §1.3)
        #[arg(long)]
        interval: Option<f64>,
        /// Retro window in fractional hours (>= 0.05, SPEC-001 §1.3)
        #[arg(long)]
        retro: Option<f64>,
        #[arg(long)]
        enabled: Option<bool>,
        /// Provider registry id; inferred from the email domain when omitted
        /// (SPEC-012 §12.5)
        #[arg(long)]
        provider: Option<String>,
    },
    /// Remove a mailbox from the config (data files are left in place)
    Remove {
        /// Mailbox id (from `mailbox list`)
        id: String,
    },
    /// Test connectivity + credentials for a saved mailbox (no state change)
    Test {
        /// Mailbox id (from `mailbox list`)
        id: String,
    },
}

/// Subcommands of `config`. The `--field` option lives on the `config`
/// variant itself (SPEC-006 §6.3/§6.13 documented syntax: `config --field
/// <field-name>`); the hidden `field` subcommand is a legacy alias.
#[derive(Subcommand, Debug)]
pub enum ConfigSub {
    /// Mailbox config as JSON (secrets redacted)
    Get,
    /// Update mailbox config (blank app-password preserves the stored secret)
    Set {
        #[arg(long)]
        email: String,
        /// App password read from stdin (preferred secret-input channel)
        #[arg(long)]
        app_password_stdin: bool,
        /// DEPRECATED: pass the app password directly. Accepted for one
        /// release with a warning; use --app-password-stdin instead.
        #[arg(long)]
        app_password: Option<String>,
        /// Fetch cadence in fractional hours (>= 0.05, SPEC-001 §1.3)
        #[arg(long)]
        interval: Option<f64>,
        /// Retro window in fractional hours (>= 0.05, SPEC-001 §1.3)
        #[arg(long)]
        retro: Option<f64>,
        /// Provider registry id; inferred from the email domain when omitted
        /// (SPEC-012 §12.5)
        #[arg(long)]
        provider: Option<String>,
    },
    /// Open the GUI deep-link to a single-field config view (hidden alias of
    /// `config --field`)
    #[command(hide = true)]
    Field {
        /// Configuration field to edit
        field: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum FetchCommand {
    /// Run one fetch cycle now
    Run,
}

#[derive(Subcommand, Debug)]
pub enum DaemonCommand {
    /// Start the headless fetch loop
    Start,
    /// Stop the fetch loop
    Stop,
}

#[derive(Subcommand, Debug)]
pub enum ConversationsCommand {
    /// List conversation files
    List,
    /// Print one conversation's markdown in full
    Show {
        /// File name (with or without .md) or conversation summary text
        name: String,
    },
}

/// Stable error codes (SPEC-006 §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliError {
    /// generic backend I/O / protocol failure
    Backend,
    /// command exists but its tier feature is not in this build (SPEC-008 §8.4)
    PaidPlanRequired,
    /// unsupported deep-link field name (SPEC-006 §6.13.1)
    InvalidField,
    /// stored credential could not be decrypted — the user must re-enter it
    /// (SPEC-004 §4.9.5)
    CredentialReentry,
    /// Provider is absent from the registry or cannot be inferred
    /// (SPEC-012 §12.5)
    UnsupportedProvider,
    /// Explicit provider contradicts the email domain (SPEC-012 §12.5)
    ProviderMismatch,
}

impl CliError {
    pub fn code(self) -> &'static str {
        match self {
            CliError::Backend => "backend_error",
            CliError::PaidPlanRequired => "paid_plan_required",
            CliError::InvalidField => "invalid_field",
            CliError::CredentialReentry => "credential_reentry_required",
            CliError::UnsupportedProvider => "unsupported_provider",
            CliError::ProviderMismatch => "provider_mismatch",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            CliError::Backend => "see message for details",
            CliError::PaidPlanRequired => "upgrade to the paid plan to use this command",
            CliError::InvalidField => "run: mail-assistant-pro config --help",
            CliError::CredentialReentry => {
                "re-enter the credential via the masked field: mail-assistant-pro config --field app-password"
            }
            CliError::UnsupportedProvider => {
                "pass --provider <id> or use an email from a supported provider"
            }
            CliError::ProviderMismatch => "use the provider that matches the email domain",
        }
    }
}

pub fn fail(error: CliError, message: String) -> ! {
    let payload = serde_json::json!({
        "error": error.code(),
        "message": message,
        "hint": error.hint(),
    });
    eprintln!("{}", serde_json::to_string(&payload).unwrap_or_default());
    std::process::exit(1);
}

pub fn ok(value: &serde_json::Value) {
    match serde_json::to_string(value) {
        Ok(line) => println!("{line}"),
        Err(e) => fail(
            CliError::Backend,
            format!("response serialization failed: {e}"),
        ),
    }
}

pub fn ok_text(text: &str) {
    // Raw text output (conversations show) — the markdown itself.
    println!("{text}");
}

/// Resolve `data/` from the binary location; `MAIL_ASSISTANT_DATA` overrides
/// for tests (the daemon is spawned with it).
pub fn data_dir() -> Result<PathBuf, String> {
    if let Some(override_dir) = std::env::var("MAIL_ASSISTANT_DATA")
        .ok()
        .filter(|d| !d.is_empty())
    {
        return Ok(PathBuf::from(override_dir));
    }
    crate::backend::data_dir()
}

/// Resolve the app data directory (SPEC-006 §6.2/§6.4). No session gate:
/// every command operates directly against `data/`; a missing
/// `data/config.json` is a fresh install, not an error.
pub fn resolve_data_dir() -> PathBuf {
    let data_dir = match data_dir() {
        Ok(d) => d,
        Err(e) => fail(CliError::Backend, e),
    };
    let _ = crate::backend::ensure_data_dir();
    data_dir
}

/// Validate a `--field` value per SPEC-006 §6.13.1: unsupported names return
/// the documented `invalid_field` JSON error instead of a clap usage error,
/// so agents get a parseable, actionable payload.
fn field_name_or_fail(name: &str) -> FieldName {
    match name {
        "email" => FieldName::Email,
        "app-password" => FieldName::AppPassword,
        other => fail(
            CliError::InvalidField,
            format!("invalid field \"{other}\"; supported fields: email, app-password"),
        ),
    }
}

/// Shared one-release deprecation warning for the legacy secret flag.
pub(crate) const APP_PASSWORD_DEPRECATION_WARNING: &str = "--app-password is deprecated; use --app-password-stdin; it will be removed in the next release";

/// Defensive maximum size for a CLI secret read from stdin.
const APP_PASSWORD_STDIN_MAX_BYTES: u64 = 4096;

/// Resolved CLI secret input plus the deprecation state of the legacy flag.
pub(crate) struct SecretInput {
    pub value: Option<String>,
    pub legacy_flag_used: bool,
}

/// Resolve the CLI app-password secret input.
///
/// `--app-password-stdin` is preferred. The legacy `--app-password <P>` flag is
/// deprecated for one release: it still works, but successful commands include a
/// structured warning. If both are supplied, stdin wins and the warning remains.
fn resolve_app_password(legacy: Option<&str>, use_stdin: bool) -> SecretInput {
    if use_stdin {
        use std::io::Read;
        let mut raw = String::new();
        std::io::stdin()
            .lock()
            .take(APP_PASSWORD_STDIN_MAX_BYTES + 1)
            .read_to_string(&mut raw)
            .unwrap_or_else(|e| fail(CliError::Backend, format!("failed to read stdin: {e}")));
        if raw.len() as u64 > APP_PASSWORD_STDIN_MAX_BYTES {
            fail(
                CliError::Backend,
                format!("app-password stdin exceeds {APP_PASSWORD_STDIN_MAX_BYTES} bytes"),
            );
        }
        // A single trailing newline from a shell pipe is not part of the secret.
        if raw.ends_with('\n') {
            raw.pop();
        }
        if raw.ends_with('\r') {
            raw.pop();
        }
        if raw.chars().any(char::is_control) {
            fail(
                CliError::Backend,
                "app-password contains control characters".to_owned(),
            );
        }
        SecretInput {
            value: if raw.trim().is_empty() {
                None
            } else {
                Some(raw)
            },
            legacy_flag_used: legacy.is_some(),
        }
    } else {
        SecretInput {
            value: legacy.map(|s| s.to_owned()),
            legacy_flag_used: legacy.is_some(),
        }
    }
}

pub fn dispatch(command: &Command) {
    match command {
        Command::Config { field, command } => match (field, command) {
            (Some(name), _) => field_cmd::run(field_name_or_fail(name)),
            (None, Some(ConfigSub::Get)) => config_cmd::get(),
            (
                None,
                Some(ConfigSub::Set {
                    email,
                    app_password_stdin,
                    app_password,
                    interval,
                    retro,
                    provider,
                }),
            ) => {
                let secret = resolve_app_password(app_password.as_deref(), *app_password_stdin);
                config_cmd::set(email, secret, *interval, *retro, provider.as_deref())
            }
            (None, Some(ConfigSub::Field { field })) => field_cmd::run(field_name_or_fail(field)),
            (None, None) => {
                eprintln!(
                    "{{\"error\":\"usage\",\"message\":\"expected one of: get | set | --field <field-name>\"}}"
                );
                std::process::exit(2);
            }
        },
        Command::Fetch(FetchCommand::Run) => fetch_cmd::run(),
        Command::FetchSmart => fetch_cmd::smart(),
        Command::Daemon(DaemonCommand::Start) => daemon_cmd::start(),
        Command::Daemon(DaemonCommand::Stop) => daemon_cmd::stop(),
        Command::Status => status_cmd(),
        Command::Conversations(ConversationsCommand::List) => conversations::list(),
        Command::Conversations(ConversationsCommand::Show { name }) => conversations::show(name),
        // SPEC-009 §9.2: the mailbox tree exists in both profiles; the
        // free build enforces the 1-mailbox quota with paid_plan_required.
        Command::Mailbox(MailboxCommand::List) => mailbox_cmd::list(),
        Command::Mailbox(MailboxCommand::Add {
            email,
            app_password_stdin,
            app_password,
            provider,
            interval,
            retro,
        }) => {
            let secret = resolve_app_password(app_password.as_deref(), *app_password_stdin);
            mailbox_cmd::add(email, secret, provider.as_deref(), *interval, *retro)
        }
        Command::Mailbox(MailboxCommand::Edit {
            id,
            email,
            app_password_stdin,
            app_password,
            interval,
            retro,
            enabled,
            provider,
        }) => {
            let secret = resolve_app_password(app_password.as_deref(), *app_password_stdin);
            mailbox_cmd::edit(
                id,
                email.as_deref(),
                secret,
                *interval,
                *retro,
                *enabled,
                provider.as_deref(),
            )
        }
        Command::Mailbox(MailboxCommand::Remove { id }) => mailbox_cmd::remove(id),
        Command::Mailbox(MailboxCommand::Test { id }) => mailbox_cmd::test(id),
    }
}

/// `status` (SPEC-006 §6.4).
fn status_cmd() {
    let data_dir = resolve_data_dir();
    ok(&crate::backend::fetcher::status(&data_dir));
}
