//! Process figures from `/proc/self` (Linux only; elsewhere the source writes nothing): CPU time,
//! resident memory, open file descriptors and threads, read at scrape time. Our own code, no crate.

use std::path::Path;

use crate::registry::Family;
use crate::source::{Collect, Source};

const CPU: Family = Family {
    name: "zn_process_cpu_seconds_total",
    help: "User and system CPU time of the process.",
};
const RESIDENT: Family = Family {
    name: "zn_process_resident_bytes",
    help: "Resident memory of the process.",
};
const FDS: Family = Family {
    name: "zn_process_open_fds",
    help: "Open file descriptors of the process.",
};
const THREADS: Family = Family {
    name: "zn_process_threads",
    help: "Threads of the process.",
};

/// The kernel's `USER_HZ`: `/proc` reports CPU times in these ticks, fixed at 100 by the Linux ABI on
/// every architecture we ship.
const USER_HZ: f64 = 100.0;

/// The figures, each absent when it cannot be read.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Figures {
    pub cpu_seconds: Option<f64>,
    pub resident_bytes: Option<u64>,
    pub open_fds: Option<u64>,
    pub threads: Option<u64>,
}

/// User plus system time from the text of `/proc/self/stat` (fields 14 and 15, counted after the
/// command name, which may hold spaces and parentheses).
#[must_use]
pub fn cpu_seconds(stat: &str) -> Option<f64> {
    let after = &stat[stat.rfind(')')? + 1..];
    let mut fields = after.split_whitespace();
    // `after` starts at field 3 (the state): utime is field 14, stime field 15.
    let utime: u64 = fields.nth(11)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    // Exact for any realistic tick count (below 2^53).
    #[allow(clippy::cast_precision_loss)]
    Some((utime + stime) as f64 / USER_HZ)
}

/// `VmRSS` (in bytes) and `Threads` from the text of `/proc/self/status`.
#[must_use]
pub fn status(text: &str) -> (Option<u64>, Option<u64>) {
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse::<u64>().ok())
    };
    (
        field("VmRSS:").map(|kb| kb.saturating_mul(1024)),
        field("Threads:"),
    )
}

/// Reads the figures under `proc` (`/proc/self` in production).
#[must_use]
pub fn read(proc: &Path) -> Figures {
    let cpu_seconds = std::fs::read_to_string(proc.join("stat"))
        .ok()
        .and_then(|s| cpu_seconds(&s));
    let (resident_bytes, threads) = std::fs::read_to_string(proc.join("status"))
        .ok()
        .map_or((None, None), |s| status(&s));
    let open_fds = std::fs::read_dir(proc.join("fd"))
        .ok()
        .map(|d| d.count() as u64);
    Figures {
        cpu_seconds,
        resident_bytes,
        open_fds,
        threads,
    }
}

/// The process figures as a [`Source`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Process;

impl Source for Process {
    // Gauges are exact below 2^53.
    #[allow(clippy::cast_precision_loss)]
    fn collect(&self, out: &mut Collect<'_>) {
        let f = read(Path::new("/proc/self"));
        if let Some(v) = f.cpu_seconds {
            out.counter(CPU, &[], v);
        }
        if let Some(v) = f.resident_bytes {
            out.gauge(RESIDENT, &[], v as f64);
        }
        if let Some(v) = f.open_fds {
            out.gauge(FDS, &[], v as f64);
        }
        if let Some(v) = f.threads {
            out.gauge(THREADS, &[], v as f64);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_and_status_are_parsed() {
        let stat = "4242 (zn (server) x) S 1 4242 4242 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 9 0";
        assert_eq!(cpu_seconds(stat), Some(3.0));
        assert_eq!(cpu_seconds("4242 (x) S 1"), None);
        assert_eq!(cpu_seconds("no parenthesis"), None);
        let text = "Name:\tzn\nVmRSS:\t   2048 kB\nThreads:\t9\n";
        assert_eq!(status(text), (Some(2_097_152), Some(9)));
        assert_eq!(status(""), (None, None));
    }

    #[test]
    fn this_process_is_read_on_linux() {
        let f = read(Path::new("/proc/self"));
        if cfg!(target_os = "linux") {
            assert!(f.cpu_seconds.is_some() && f.resident_bytes.is_some());
            assert!(f.open_fds.is_some_and(|n| n > 0));
            assert!(f.threads.is_some_and(|n| n > 0));
        }
        assert_eq!(read(Path::new("/nonexistent")), Figures::default());
    }
}
