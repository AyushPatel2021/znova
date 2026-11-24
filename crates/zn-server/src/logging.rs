//! Process logging for the binaries (`zn-server`, `zn`): plain lines on stderr, no target, at one
//! level. The only place `tracing-subscriber` is configured.

use tracing::Level;
use tracing_subscriber::filter::LevelFilter;

/// The level `spec` names (`off`, `error`, `warn`, `info`, `debug`, `trace`, any case), else
/// `fallback`.
#[must_use]
pub fn level(spec: Option<&str>, fallback: Level) -> LevelFilter {
    spec.and_then(|s| s.parse::<LevelFilter>().ok())
        .unwrap_or_else(|| LevelFilter::from_level(fallback))
}

/// Sends the process's logs to stderr at [`level`]`(spec, fallback)`. Call once, at the start of
/// `main`; a second call leaves the first subscriber in place.
pub fn init(spec: Option<&str>, fallback: Level) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(level(spec, fallback))
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_level_wins_else_the_fallback() {
        assert_eq!(level(Some("debug"), Level::INFO), LevelFilter::DEBUG);
        assert_eq!(level(Some("OFF"), Level::INFO), LevelFilter::OFF);
        assert_eq!(level(Some("loud"), Level::WARN), LevelFilter::WARN);
        assert_eq!(level(None, Level::INFO), LevelFilter::INFO);
    }

    #[test]
    fn a_second_init_is_harmless() {
        init(Some("warn"), Level::INFO);
        init(None, Level::INFO);
    }
}
