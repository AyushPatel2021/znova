//! `zn`: the znova command line. Logs go to stderr at `ZN_LOG` (`warn` by default); `zn serve` logs
//! like the server binary, at `info` by default through the log queue (`ZN_LOG_FORMAT`,
//! `ZN_LOG_QUEUE`, `ZN_LOG_QUEUE_BYTES`), flushed before the process exits. Command output goes
//! to stdout.

use std::io::Write;
use std::process::ExitCode;

use zn_server::logging::{self, SHUTDOWN_FLUSH};

fn main() -> ExitCode {
    // A panic logs where it happened, never its message (CLAUDE.md rule 11).
    logging::panic_hook();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr();
    let env = match zn_cli::Env::from_process() {
        Ok(env) => env,
        Err(e) => {
            let _ = writeln!(stderr, "{e}");
            return ExitCode::from(e.status());
        }
    };
    // `zn serve` logs like the server binary (`zn_cli::serve_logs`). Bad settings fall back to
    // plain lines: `zn serve` reads the same settings again (cheap, and the same answer) and
    // reports the error with its code. A log queue that cannot start stops the process, as in the
    // server binary: no silent switch to unbounded logging.
    let logs = if let Ok(Some(config)) = zn_cli::serve_logs(&args, &env) {
        let o = &config.observe;
        match logging::start(
            Some(&config.log),
            tracing::Level::INFO,
            o.format,
            o.queue_lines,
            o.queue_bytes,
            Box::new(std::io::LineWriter::new(std::io::stderr())),
        ) {
            Ok(logs) => Some(logs),
            Err(e) => {
                let _ = writeln!(stderr, "{e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        let fallback = if args.first().is_some_and(|c| c == "serve") {
            tracing::Level::INFO
        } else {
            tracing::Level::WARN
        };
        logging::init(env.var("ZN_LOG").as_deref(), fallback);
        None
    };
    // The blocking pool's size, as the server binary sizes it (`zn serve` checks it against the
    // filestore's settings again with the rest).
    let blocking = match zn_server::config::blocking_threads(&|k: &str| env.var(k)) {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(stderr, "{e}");
            return ExitCode::FAILURE;
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .max_blocking_threads(blocking)
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(stderr, "ZN-C705: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut io = zn_cli::Io {
        out: &mut stdout,
        err: &mut stderr,
    };
    let (status, ended) = runtime.block_on(zn_cli::run_to_end(&args, &env, &mut io));
    let _ = stdout.flush();
    // Before the log queue is flushed, so the last tasks' lines are written too.
    match ended {
        Some(ended) => ended.close(runtime),
        None => drop(runtime),
    }
    if let Some(logs) = logs
        && !logs.flush(SHUTDOWN_FLUSH)
    {
        let _ = writeln!(
            stderr,
            "ZN-V906: log lines still queued at exit were lost: the log writer did not drain them within {} s",
            SHUTDOWN_FLUSH.as_secs()
        );
    }
    ExitCode::from(status)
}
