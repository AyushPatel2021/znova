//! How fast an upload must arrive (docs/decisions.md 7.8 "Limits"): at least
//! `ZN_FILES_UPLOAD_MIN_RATE` bytes a second over each 30 s window, and the whole request within
//! `ZN_FILES_UPLOAD_TIMEOUT_MS`; slower is `408 ZN-F235`. A pure clock-driven state, so the edges are
//! tested with made-up instants and the server awaits each body frame until [`Pace::deadline`].

use std::time::{Duration, Instant};

use crate::error::FilesError;
use crate::settings::{RATE_WINDOW, Settings};

/// One upload's pace.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    window: Duration,
    /// Bytes each whole window must bring.
    need: u64,
    window_start: Instant,
    window_bytes: u64,
    ends: Instant,
}

impl Pace {
    /// The pace of an upload that started at `start` under `settings`.
    #[must_use]
    pub fn new(start: Instant, settings: &Settings) -> Self {
        Self::with(
            start,
            RATE_WINDOW,
            settings
                .upload_min_rate
                .saturating_mul(RATE_WINDOW.as_secs()),
            settings.upload_timeout,
        )
    }

    /// A pace over windows of `window`, each needing `need` bytes, ending `timeout` after `start`.
    #[must_use]
    pub fn with(start: Instant, window: Duration, need: u64, timeout: Duration) -> Self {
        Self {
            window,
            need,
            window_start: start,
            window_bytes: 0,
            ends: start + timeout,
        }
    }

    /// When the next frame must have come by: the end of this window or of the request, whichever
    /// is first. Waiting longer than that decides nothing new.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        (self.window_start + self.window).min(self.ends)
    }

    /// Closes every window that ended by `now`.
    fn roll(&mut self, now: Instant) -> Result<(), FilesError> {
        if now >= self.ends {
            return Err(FilesError::TooSlow {
                setting: "ZN_FILES_UPLOAD_TIMEOUT_MS",
            });
        }
        while now >= self.window_start + self.window {
            if self.window_bytes < self.need {
                return Err(FilesError::TooSlow {
                    setting: "ZN_FILES_UPLOAD_MIN_RATE",
                });
            }
            self.window_start += self.window;
            self.window_bytes = 0;
        }
        Ok(())
    }

    /// `n` bytes arrived at `now`.
    ///
    /// # Errors
    /// `ZN-F235` when a window that ended before `now` brought too little, or the request's time is
    /// up.
    pub fn arrived(&mut self, now: Instant, n: u64) -> Result<(), FilesError> {
        self.roll(now)?;
        self.window_bytes = self.window_bytes.saturating_add(n);
        Ok(())
    }

    /// The deadline passed at `now` with no frame.
    ///
    /// # Errors
    /// As [`Pace::arrived`].
    pub fn waited(&mut self, now: Instant) -> Result<(), FilesError> {
        self.roll(now)
    }

    /// When the whole request's time is up (`ZN_FILES_UPLOAD_TIMEOUT_MS` after the start): the bound
    /// of every spool step, not only of the body's frames.
    #[must_use]
    pub fn ends(&self) -> Instant {
        self.ends
    }

    /// The body is asked for from `now` on: the first window opens then, since a client is not slow while
    /// the server still waits for its own spool disk. The end of the whole request stays.
    pub fn opened(&mut self, now: Instant) {
        self.window_start = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: Duration = Duration::from_secs(30);

    fn slow(r: Result<(), FilesError>) -> &'static str {
        match r {
            Err(FilesError::TooSlow { setting }) => setting,
            other => panic!("expected ZN-F235, got {other:?}"),
        }
    }

    #[test]
    fn each_window_must_bring_its_bytes_at_the_edge() {
        let t0 = Instant::now();
        let mut p = Pace::with(t0, W, 100, Duration::from_secs(3600));
        assert_eq!(p.deadline(), t0 + W);
        assert!(p.arrived(t0 + Duration::from_secs(1), 60).is_ok());
        assert!(p.arrived(t0 + Duration::from_secs(29), 40).is_ok());
        // Exactly 100 in the first window: the next one opens.
        assert!(p.arrived(t0 + W, 99).is_ok());
        assert_eq!(p.deadline(), t0 + 2 * W);
        // 99 in the second window: one short when it ends.
        assert_eq!(slow(p.waited(t0 + 2 * W)), "ZN_FILES_UPLOAD_MIN_RATE");
    }

    #[test]
    fn a_window_with_nothing_fails_when_the_next_frame_or_the_wait_comes() {
        let t0 = Instant::now();
        let mut p = Pace::with(t0, W, 1, Duration::from_secs(3600));
        assert!(p.waited(t0 + Duration::from_secs(29)).is_ok());
        assert_eq!(
            slow(p.arrived(t0 + W + Duration::from_secs(1), 10)),
            "ZN_FILES_UPLOAD_MIN_RATE"
        );
        let mut p = Pace::with(t0, W, 1, Duration::from_secs(3600));
        assert_eq!(slow(p.waited(t0 + W)), "ZN_FILES_UPLOAD_MIN_RATE");
    }

    #[test]
    fn the_whole_request_ends_at_its_timeout() {
        let t0 = Instant::now();
        let mut p = Pace::with(t0, W, 0, Duration::from_secs(45));
        assert!(p.arrived(t0 + Duration::from_secs(44), 1).is_ok());
        assert_eq!(p.deadline(), t0 + Duration::from_secs(45));
        assert_eq!(p.ends(), t0 + Duration::from_secs(45));
        assert_eq!(
            slow(p.arrived(t0 + Duration::from_secs(45), 1)),
            "ZN_FILES_UPLOAD_TIMEOUT_MS"
        );
    }

    #[test]
    fn the_first_window_opens_with_the_body_and_the_end_stays() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut p = Pace::with(t0, W, 100, Duration::from_secs(80));
        // The spool file took 29 s: a client that sent at once still has its whole window.
        p.opened(at(29));
        assert_eq!(p.deadline(), at(59));
        assert!(p.arrived(at(31), 100).is_ok(), "two seconds into it");
        assert!(p.waited(at(59)).is_ok());
        // The next window would end at 89 s, past the request's end, which did not move.
        assert_eq!((p.deadline(), p.ends()), (at(80), at(80)));
        assert_eq!(slow(p.waited(at(80))), "ZN_FILES_UPLOAD_TIMEOUT_MS");
        // The window is held to its bytes as before.
        let mut p = Pace::with(t0, W, 100, Duration::from_secs(80));
        p.opened(at(29));
        assert!(p.arrived(at(31), 99).is_ok());
        assert_eq!(slow(p.waited(at(59))), "ZN_FILES_UPLOAD_MIN_RATE");
    }

    #[test]
    fn the_settings_give_thirty_seconds_at_the_minimum_rate() {
        let t0 = Instant::now();
        let s = Settings::default();
        let mut p = Pace::new(t0, &s);
        assert_eq!(p.deadline(), t0 + W);
        assert!(p.arrived(t0, 65_536 * 30).is_ok());
        assert!(p.waited(t0 + W).is_ok());
        assert_eq!(slow(p.waited(t0 + 2 * W)), "ZN_FILES_UPLOAD_MIN_RATE");
    }
}
