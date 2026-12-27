//! mail-assistant-pro library (shared backend + CLI + GUI modules).

//! mail-assistant-pro — entry point and mode dispatch (SPEC-006 §6.1).
//!
//! No args → frameless egui GUI. Subcommand → CLI (JSON). `--daemon` →
//! headless fetch loop. `--screenshot` → offscreen PNG render (hidden flag).

pub mod app;
pub mod backend;
pub mod cli;
pub mod hooks;
pub mod i18n;
pub mod platform;
pub mod screenshot;
pub mod state;
pub mod ui;

use clap::Parser;

/// SPEC-008 §8.5 — build stamp: active profile tier, set by build.rs.
pub const BUILD_TIER: &str = env!("MAIL_TIER");

// SPEC-008 §8.2 — fail loudly: a build with no selected profile is a
// developer mistake, never a silently ungated binary.
#[cfg(not(any(feature = "profile-free", feature = "profile-paid")))]
compile_error!(
    "no build profile selected — use `make build-free` / `make build-paid`      (or: cargo build --no-default-features --features profile-free|profile-paid).      See SPEC-008 §8.2."
);

pub fn real_main() {
    // Panic hook: keep panics out of the terminal noise of GUI launches.
    let args = cli::Cli::parse();

    if let Some(path) = &args.screenshot {
        std::process::exit(screenshot::render(
            path,
            args.view.unwrap_or(ui::ViewName::Mailboxes),
            args.state.unwrap_or(ui::StateName::Empty),
            args.theme.unwrap_or(ui::ThemeName::Light),
        ));
    }
    if args.daemon {
        let data_dir = match cli::data_dir() {
            Ok(d) => d,
            Err(e) => {
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "error": "backend_error",
                        "message": e,
                        "hint": "see message for details"
                    })
                );
                std::process::exit(1);
            }
        };
        let _ = backend::ensure_data_dir();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(backend::fetcher::run_daemon(&data_dir));
    }
    match &args.command {
        Some(command) => cli::dispatch(command),
        None => {
            if let Err(e) = app::run_gui() {
                eprintln!("GUI error: {e}");
                std::process::exit(1);
            }
        }
    }
}
