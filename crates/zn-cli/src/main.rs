//! `zn`: the znova command line. Logs go to stderr at `ZN_LOG` (`warn` by default, `info` for
//! `zn serve`); command output goes to stdout.

use std::io::Write;
use std::process::ExitCode;

fn main() -> ExitCode {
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
    let fallback = if args.first().is_some_and(|c| c == "serve") {
        tracing::Level::INFO
    } else {
        tracing::Level::WARN
    };
    zn_server::logging::init(env.var("ZN_LOG").as_deref(), fallback);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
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
    let status = runtime.block_on(zn_cli::run(&args, &env, &mut io));
    let _ = stdout.flush();
    ExitCode::from(status)
}
