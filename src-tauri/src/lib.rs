//! Nutq — Arabic-first local voice typing for Windows.

pub mod app;
pub mod audio;
pub mod engine;
pub mod session;
pub mod settings;
#[cfg(windows)]
pub mod win;

use std::sync::Arc;

use crate::settings::Settings;

/// Build the UI, start the background threads, and run until the user quits.
pub fn run() -> anyhow::Result<()> {
    init_logging();
    crate::win::shell::run(|ui| crate::app::start(ui).map(Arc::new))
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_env("NUTQ_LOG").unwrap_or_else(|_| EnvFilter::new("info"));

    // Logs go to a file: this is a windowed app with no console. Transcripts and audio are never
    // written here — a local dictation tool that logs what you said is not a private one.
    let dir = Settings::config_dir()
        .map(|d| d.join("logs"))
        .unwrap_or_else(|_| std::env::temp_dir().join("nutq"));
    let _ = std::fs::create_dir_all(&dir);

    let writer = tracing_appender::rolling::daily(&dir, "nutq.log");
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init();
}
