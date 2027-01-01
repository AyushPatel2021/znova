//! `zn-server`: configuration from the environment (see `zn_server::config::Config`), logs to stderr
//! through the log queue (`zn_server::logging::start`: `ZN_LOG_FORMAT`, `ZN_LOG_QUEUE`,
//! `ZN_LOG_QUEUE_BYTES`), flushed before the process exits.

use std::process::ExitCode;

use zn_server::logging::{self, SHUTDOWN_FLUSH};
use zn_server::stop::Ended;

fn main() -> ExitCode {
    // A panic logs where it happened, never its message (CLAUDE.md rule 11); a request that
    // panics answers `500 ZN-H499` (`zn_server::harden::caught`).
    logging::panic_hook();
    let config = match zn_server::config::Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let o = &config.observe;
    let logs = match logging::start(
        Some(&config.log),
        tracing::Level::INFO,
        o.format,
        o.queue_lines,
        o.queue_bytes,
        Box::new(std::io::LineWriter::new(std::io::stderr())),
    ) {
        Ok(logs) => logs,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let code = run(config);
    if !logs.flush(SHUTDOWN_FLUSH) {
        eprintln!(
            "ZN-V906: log lines still queued at exit were lost: the log writer did not drain them within {} s",
            SHUTDOWN_FLUSH.as_secs()
        );
    }
    code
}

fn run(config: zn_server::config::Config) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(config.blocking_threads)
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "ZN-H433: cannot start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    let (code, ended) = match runtime.block_on(zn_server::serve(config)) {
        Ok(ended) => (ExitCode::SUCCESS, ended),
        Err(e) => {
            tracing::error!(error = %e, "stopped");
            (ExitCode::FAILURE, Ended::Starting)
        }
    };
    // Before the caller flushes the log queue, so the last tasks' lines are written too.
    ended.close(runtime);
    code
}
