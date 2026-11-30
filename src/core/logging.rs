//! Logging setup: daily rolling file under [`paths::logs_dir`], plus stderr in console mode.

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

use super::paths;

/// Keep the returned guard alive for the whole program, or buffered log lines are lost.
pub fn init(console: bool) -> WorkerGuard {
    let file = tracing_appender::rolling::daily(paths::logs_dir(), "vrs-selector.log");
    let (file, guard) = tracing_appender::non_blocking(file);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    let file_layer = fmt::layer().with_ansi(false).with_writer(file);
    let console_layer = console.then(|| fmt::layer().with_writer(std::io::stderr));

    // Ignore the error: a second init (e.g. in tests) is harmless.
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(console_layer)
        .try_init();
    guard
}
