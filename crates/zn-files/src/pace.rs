//! How fast an upload must arrive (docs/decisions.md 7.8 "Limits"): at least
//! `ZN_FILES_UPLOAD_MIN_RATE` bytes a second over each 30 s window, and the whole request within
//! `ZN_FILES_UPLOAD_TIMEOUT_MS`; slower is `408 ZN-F235`.
//!
//! Only the time spent waiting for the client's bytes counts in a window. What the server does itself
//! between two frames (the spool file made, a chunk written, the sniff) runs through [`Pace::step`],
//! which takes its time out of the window, so a busy disk is never blamed on the client. It does count
//! toward the whole request's time, so a stalled disk never holds an upload for longer than that.
//!
//! The windows are a pure clock-driven state, so the edges are tested with made-up instants; the server
//! awaits each body frame until [`Pace::deadline`].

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
    /// of every step of the server's ([`Pace::step`]), not only of the body's frames.
    #[must_use]
    pub fn ends(&self) -> Instant {
        self.ends
    }

    /// Runs `step`, the server's own work between two frames: its time, the wait for a file step
    /// included, is not the client's and does not count in the window.
    ///
    /// # Errors
    /// `ZN-F235` naming `ZN_FILES_UPLOAD_TIMEOUT_MS` when the whole request's time is up first; `step`'s
    /// own error.
    pub async fn step<T>(
        &mut self,
        step: impl Future<Output = Result<T, FilesError>>,
    ) -> Result<T, FilesError> {
        let from = Instant::now();
        let done = tokio::time::timeout_at(tokio::time::Instant::from_std(self.ends), step).await;
        self.held_up(from, Instant::now());
        done.map_err(|_| FilesError::TooSlow {
            setting: "ZN_FILES_UPLOAD_TIMEOUT_MS",
        })?
    }

    /// The server kept the client waiting between `from` and `until`: the window moves by that time, the
    /// end of the whole request stays.
    fn held_up(&mut self, from: Instant, until: Instant) {
        self.window_start += until.saturating_duration_since(from);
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
    fn time_the_server_takes_is_not_the_clients_and_the_end_stays() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut p = Pace::with(t0, W, 100, Duration::from_secs(150));
        // Making the spool file took 29 s: a client that sent at once still has its whole window.
        p.held_up(at(0), at(29));
        assert_eq!(p.deadline(), at(59));
        assert!(p.arrived(at(31), 60).is_ok());
        // Writing that took longer than a window: the client still has the 28 s it had left.
        p.held_up(at(31), at(71));
        assert_eq!(p.deadline(), at(99));
        assert!(
            p.arrived(at(98), 40).is_ok(),
            "100 bytes in 29 s of its own"
        );
        assert!(p.waited(at(99)).is_ok());
        // A wait that would move the window past the request's end does not move that end.
        p.held_up(at(99), at(140));
        assert_eq!((p.deadline(), p.ends()), (at(150), at(150)));
        assert_eq!(slow(p.waited(at(150))), "ZN_FILES_UPLOAD_TIMEOUT_MS");
    }

    #[test]
    fn a_slow_client_is_refused_however_long_the_server_took() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut p = Pace::with(t0, W, 100, Duration::from_secs(3600));
        // Nine rounds of 3 s of waiting for the client, each followed by 50 s of writing its 9 bytes.
        for round in 0..9 {
            let came = at(round * 53 + 3);
            assert!(p.arrived(came, 9).is_ok(), "round {round}");
            p.held_up(came, at(round * 53 + 53));
        }
        // 81 bytes in 27 s of its own, and nothing in the next three.
        assert_eq!(p.deadline(), at(9 * 53 + 3));
        assert_eq!(slow(p.waited(at(9 * 53 + 3))), "ZN_FILES_UPLOAD_MIN_RATE");
    }

    #[test]
    fn a_step_answers_its_own_result_until_the_requests_time_is_up() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        rt.block_on(async {
            let mut p = Pace::with(Instant::now(), W, 0, Duration::from_secs(3600));
            assert_eq!(p.step(async { Ok(7) }).await.ok(), Some(7));
            let failed = p.step(async { Err::<(), _>(FilesError::SpoolFull) }).await;
            assert!(matches!(failed, Err(FilesError::SpoolFull)), "{failed:?}");
            // A disk that never answers: the whole request's time bounds it.
            let mut p = Pace::with(Instant::now(), W, 0, Duration::ZERO);
            assert_eq!(
                slow(p.step(std::future::pending()).await),
                "ZN_FILES_UPLOAD_TIMEOUT_MS"
            );
        });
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
