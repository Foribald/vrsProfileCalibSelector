//! Logging setup: daily rolling file under [`paths::logs_dir`], plus stderr in console mode.
//!
//! Lines are written to the file directly (not through a background writer), so the last lines
//! before a crash inside a vendor DLL are not lost.

use tracing_subscriber::{EnvFilter, fmt, prelude::*};

use super::paths;

pub fn init(console: bool) {
    let file = tracing_appender::rolling::daily(paths::logs_dir(), "vrs-selector.log");
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let file_layer = fmt::layer().with_ansi(false).with_writer(file);
    let console_layer = console.then(|| fmt::layer().with_writer(std::io::stderr));

    // Ignore the error: a second init (e.g. in tests) is harmless.
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(console_layer)
        .try_init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        "VrsProfileCalibSelector starting"
    );
}
