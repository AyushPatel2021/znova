//! `zn-server`: configuration from the environment (see `zn_server::config::Config`), logs to stderr.

use std::process::ExitCode;

fn main() -> ExitCode {
    let config = match zn_server::config::Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    zn_server::logging::init(Some(&config.log), tracing::Level::INFO);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "ZN-H433: cannot start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(zn_server::serve(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %e, "stopped");
            ExitCode::FAILURE
        }
    }
}
