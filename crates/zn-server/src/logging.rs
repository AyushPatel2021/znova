//! Process logging for the binaries (`zn-server`, `zn`). The only place `tracing-subscriber` is
//! configured.
//!
//! - [`init`]: plain lines on stderr, no target, at one level (the `zn` command line).
//! - [`start`]: the server's logs (docs/decisions.md section 8 "Observability"): `ZN_LOG_FORMAT`
//!   `text` (the default, for a terminal) or `json` (one object per line: `ts`, `level`, `msg`,
//!   `code` when the message starts with one, `trace` and `span` of the request being served, then
//!   the event's fields). Every line goes through a bounded [`LineQueue`] drained by one thread into
//!   stderr, so a slow log collector never blocks a request; a full queue drops the line, counts it
//!   and writes one `ZN-V904` notice per 10 s at most.
//! - [`request`]: the one line per request (and later per job): ids, route, method, status, code,
//!   channel, tenant, company and user ids, time and the database counts. Never the path, the query,
//!   headers, bodies, record values or the client address.
//!
//! Second line of rule 11 behind typed fields: both formats (JSON, and text through [`text_fields`])
//! write `[redacted]` for any field whose name contains `password`, `token`, `secret`,
//! `authorization`, `cookie`, `credential` or `key`, in any case.
//!
//! The request line is written by hand (digits, hex and the date cached per second): it runs once per
//! request, and the formatting machinery costs several times more.

use std::cell::Cell;
use std::fmt::{self, Write as _};
use std::io::Write;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::field::MakeExt as _;
use tracing_subscriber::field::delimited::Delimited;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::format::{FieldFn, Writer};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};
use tracing_subscriber::registry::LookupSpan;
use zn_obs::{Aggregates, Ids, LineQueue, Sandbox, Stats, Walk};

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
        .fmt_fields(text_fields())
        .try_init();
}

/// Writes one field of a text line: the message as it is, a redacted name as `name=[redacted]`,
/// any other as `name=value`.
type TextField = fn(&mut Writer<'_>, &Field, &dyn fmt::Debug) -> fmt::Result;

fn text_field(w: &mut Writer<'_>, field: &Field, value: &dyn fmt::Debug) -> fmt::Result {
    match field.name() {
        "message" => write!(w, "{value:?}"),
        name if redacted(name) => write!(w, "{name}=[redacted]"),
        name => write!(w, "{name}={value:?}"),
    }
}

/// The text format's fields, space separated, with the same redaction as the JSON format.
#[must_use]
pub fn text_fields() -> Delimited<&'static str, FieldFn<TextField>> {
    tracing_subscriber::fmt::format::debug_fn(text_field as TextField).delimited(" ")
}

/// The shape of a log line (`ZN_LOG_FORMAT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Format {
    /// Human-readable lines (the default).
    #[default]
    Text,
    /// One JSON object per line.
    Json,
}

/// Field names whose values are never written.
const REDACTED: [&str; 7] = [
    "password",
    "token",
    "secret",
    "authorization",
    "cookie",
    "credential",
    "key",
];

/// How long [`Logs::flush`] waits at shutdown.
pub const SHUTDOWN_FLUSH: Duration = Duration::from_secs(2);

struct Sink {
    queue: LineQueue,
    format: Format,
}

static SINK: OnceLock<Sink> = OnceLock::new();

/// The running log writer.
#[derive(Debug, Clone)]
pub struct Logs {
    queue: LineQueue,
}

impl Logs {
    /// Waits at most `wait` for every queued line to be written.
    #[must_use]
    pub fn flush(&self, wait: Duration) -> bool {
        self.queue.flush(wait)
    }

    /// The queue behind the logs.
    #[must_use]
    pub fn queue(&self) -> &LineQueue {
        &self.queue
    }
}

/// Lines dropped since start because the log queue was full (0 before [`start`]).
#[must_use]
pub fn dropped() -> u64 {
    SINK.get().map_or(0, |s| s.queue.dropped())
}

/// Lines waiting to be written now (0 before [`start`]).
#[must_use]
pub fn queued() -> usize {
    SINK.get().map_or(0, |s| s.queue.len())
}

/// The `ZN-V904` notice the drain thread writes, in the running format.
fn notice(n: u64) -> Vec<u8> {
    notice_in(SINK.get().map_or(Format::Text, |s| s.format), n)
}

/// The `ZN-V904` notice for `n` dropped lines in `format`.
fn notice_in(format: Format, n: u64) -> Vec<u8> {
    let message = format!("ZN-V904: {n} log lines were dropped: the log queue was full");
    let mut line = String::with_capacity(160);
    match format {
        Format::Json => {
            line.push_str("{\"ts\":\"");
            let _ = timestamp(&mut line, SystemTime::now());
            let _ = writeln!(
                line,
                "\",\"level\":\"WARN\",\"msg\":\"{message}\",\"code\":\"ZN-V904\",\"dropped\":{n}}}"
            );
        }
        Format::Text => {
            let _ = timestamp(&mut line, SystemTime::now());
            let _ = writeln!(line, "  WARN {message}");
        }
    }
    line.into_bytes()
}

/// Starts the server's logs at [`level`]`(spec, fallback)` in `format`, through a queue of `lines`
/// lines and `bytes` bytes drained into `sink`. A second call keeps the first writer.
///
/// # Errors
/// `ZN-V901` for queue bounds outside their range, or the operating system's error when the writer
/// thread cannot start (both as text).
pub fn start(
    spec: Option<&str>,
    fallback: Level,
    format: Format,
    lines: usize,
    bytes: usize,
    sink: Box<dyn Write + Send>,
) -> Result<Logs, String> {
    if let Some(s) = SINK.get() {
        return Ok(Logs {
            queue: s.queue.clone(),
        });
    }
    let queue = LineQueue::new(lines, bytes).map_err(|e| e.to_string())?;
    let sink_entry = Sink {
        queue: queue.clone(),
        format,
    };
    if SINK.set(sink_entry).is_err() {
        // Another thread started first: use its writer.
        return Ok(Logs {
            queue: SINK.get().map_or(queue, |s| s.queue.clone()),
        });
    }
    queue
        .drain(sink, notice)
        .map_err(|e| format!("cannot start the log writer: {e}"))?;
    let writer = QueueWriter {
        queue: queue.clone(),
    };
    let max = level(spec, fallback);
    let _ = match format {
        Format::Text => tracing_subscriber::fmt()
            .with_max_level(max)
            .with_writer(writer)
            .with_target(false)
            .fmt_fields(text_fields())
            .try_init(),
        Format::Json => tracing_subscriber::fmt()
            .with_max_level(max)
            .with_writer(writer)
            .event_format(JsonEvent)
            .try_init(),
    };
    Ok(Logs { queue })
}

/// Hands each formatted event to the queue as one line.
#[derive(Clone)]
struct QueueWriter {
    queue: LineQueue,
}

/// One event's bytes, queued when dropped.
struct Line {
    queue: LineQueue,
    bytes: Vec<u8>,
}

impl Write for Line {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if !self.bytes.is_empty() {
            self.queue.push(std::mem::take(&mut self.bytes));
        }
    }
}

impl<'a> MakeWriter<'a> for QueueWriter {
    type Writer = Line;

    fn make_writer(&'a self) -> Self::Writer {
        Line {
            queue: self.queue.clone(),
            bytes: Vec::new(),
        }
    }
}

/// The JSON event format.
struct JsonEvent;

impl<S, N> FormatEvent<S, N> for JsonEvent
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        json_event(&mut writer, event, SystemTime::now(), zn_obs::current())
    }
}

/// Writes `event` as one JSON line.
fn json_event(
    out: &mut impl fmt::Write,
    event: &Event<'_>,
    now: SystemTime,
    ids: Option<Ids>,
) -> fmt::Result {
    out.write_str("{\"ts\":\"")?;
    timestamp(out, now)?;
    out.write_str("\",\"level\":\"")?;
    out.write_str(event.metadata().level().as_str())?;
    out.write_char('"')?;
    if let Some(ids) = ids {
        write!(
            out,
            ",\"trace\":\"{}\",\"span\":\"{}\"",
            ids.trace, ids.span
        )?;
    }
    let mut visitor = JsonFields {
        out,
        result: Ok(()),
        derive_code: event.metadata().fields().field("code").is_none(),
    };
    event.record(&mut visitor);
    visitor.result?;
    out.write_str("}\n")
}

/// Whether a field named `name` is never written (a word of [`REDACTED`] in it, in any case).
fn redacted(name: &str) -> bool {
    let name = name.as_bytes();
    REDACTED.iter().any(|r| {
        name.windows(r.len())
            .any(|w| w.eq_ignore_ascii_case(r.as_bytes()))
    })
}

/// Writes each field as `,"name":value`.
struct JsonFields<'w, W: fmt::Write> {
    out: &'w mut W,
    result: fmt::Result,
    derive_code: bool,
}

impl<W: fmt::Write> JsonFields<'_, W> {
    /// `,"name":` with the message field named `msg`; `false` when the value must be redacted (then
    /// `"[redacted]"` is written already).
    fn key(&mut self, field: &Field) -> Result<bool, fmt::Error> {
        let name = match field.name() {
            "message" => "msg",
            n => n,
        };
        self.out.write_str(",\"")?;
        escape(self.out, name)?;
        self.out.write_str("\":")?;
        if name != "msg" && redacted(name) {
            self.out.write_str("\"[redacted]\"")?;
            return Ok(false);
        }
        Ok(true)
    }

    fn put(&mut self, field: &Field, value: impl FnOnce(&mut W) -> fmt::Result) {
        if self.result.is_err() {
            return;
        }
        self.result = self
            .key(field)
            .and_then(|open| if open { value(self.out) } else { Ok(()) });
    }
}

impl<W: fmt::Write> Visit for JsonFields<'_, W> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let is_message = field.name() == "message";
        let derive = self.derive_code && is_message;
        let mut code = None;
        self.put(field, |out| {
            out.write_char('"')?;
            let mut esc = Escape {
                out,
                prefix: [0; 7],
                seen: 0,
            };
            write!(esc, "{value:?}")?;
            if derive {
                code = esc.code();
            }
            out.write_char('"')
        });
        if let Some(code) = code
            && self.result.is_ok()
        {
            self.result = self.out.write_str(",\"code\":\"").and_then(|()| {
                // A code is `ZN-` and four ASCII characters: nothing to escape.
                self.out
                    .write_str(std::str::from_utf8(&code).map_err(|_| fmt::Error)?)?;
                self.out.write_char('"')
            });
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, |out| {
            out.write_char('"')?;
            escape(out, value)?;
            out.write_char('"')
        });
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, |out| write!(out, "{value}"));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, |out| write!(out, "{value}"));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, |out| write!(out, "{value}"));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.put(field, |out| {
            if value.is_finite() {
                write!(out, "{value}")
            } else {
                write!(out, "\"{value}\"")
            }
        });
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.record_debug(field, &format_args!("{value}"));
    }
}

/// JSON string escaping while writing; keeps the first 7 bytes to find a leading code.
struct Escape<'w, W: fmt::Write> {
    out: &'w mut W,
    prefix: [u8; 7],
    seen: usize,
}

impl<W: fmt::Write> Escape<'_, W> {
    /// A code (`ZN-`, an uppercase letter, three digits) when the text began with one.
    fn code(&self) -> Option<[u8; 7]> {
        let p = &self.prefix;
        (self.seen >= 7
            && p.starts_with(b"ZN-")
            && p[3].is_ascii_uppercase()
            && p[4..].iter().all(u8::is_ascii_digit))
        .then_some(*p)
    }
}

impl<W: fmt::Write> fmt::Write for Escape<'_, W> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if self.seen < 7 {
                self.prefix[self.seen] = b;
                self.seen += 1;
            } else {
                break;
            }
        }
        escape(self.out, s)
    }
}

/// Writes `text` JSON-escaped (quotes, backslashes and control characters).
fn escape(out: &mut impl fmt::Write, text: &str) -> fmt::Result {
    if !text.bytes().any(|b| b == b'"' || b == b'\\' || b < b' ') {
        return out.write_str(text);
    }
    let mut start = 0;
    for (i, c) in text.char_indices() {
        let escaped = match c {
            '"' => "\\\"",
            '\\' => "\\\\",
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            c if c < ' ' => "",
            _ => continue,
        };
        out.write_str(&text[start..i])?;
        if escaped.is_empty() {
            write!(out, "\\u{:04x}", u32::from(c))?;
        } else {
            out.write_str(escaped)?;
        }
        start = i + c.len_utf8();
    }
    out.write_str(&text[start..])
}

/// Writes `now` as RFC 3339 in UTC with microseconds (`2026-12-12T09:30:00.123456Z`). The text up to
/// the seconds is kept per thread for the second it describes, so most lines only write digits.
fn timestamp(out: &mut impl fmt::Write, now: SystemTime) -> fmt::Result {
    thread_local! {
        static SECOND: Cell<(u64, [u8; 19])> = const { Cell::new((u64::MAX, [0; 19])) };
    }
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let mut text = [0u8; 27];
    let head = SECOND
        .try_with(|c| {
            let (at, head) = c.get();
            if at == secs {
                Some(head)
            } else {
                let head = seconds_text(secs)?;
                c.set((secs, head));
                Some(head)
            }
        })
        .ok()
        .flatten()
        .or_else(|| seconds_text(secs));
    let Some(head) = head else {
        // A year past 9999: written the slow way.
        let (y, m, d) = civil(i64::try_from(secs / 86_400).unwrap_or(0));
        let rem = secs % 86_400;
        return write!(
            out,
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:06}Z",
            rem / 3600,
            rem / 60 % 60,
            rem % 60,
            since.subsec_micros()
        );
    };
    text[..19].copy_from_slice(&head);
    text[19] = b'.';
    digits(&mut text[20..26], u64::from(since.subsec_micros()));
    text[26] = b'Z';
    // ASCII digits and separators only.
    out.write_str(std::str::from_utf8(&text).map_err(|_| fmt::Error)?)
}

/// `YYYY-MM-DDTHH:MM:SS` of `secs` since the epoch; `None` past the year 9999.
fn seconds_text(secs: u64) -> Option<[u8; 19]> {
    let (y, m, d) = civil(i64::try_from(secs / 86_400).ok()?);
    let y = u64::try_from(y).ok().filter(|y| *y <= 9999)?;
    let rem = secs % 86_400;
    let mut t = *b"0000-00-00T00:00:00";
    digits(&mut t[0..4], y);
    digits(&mut t[5..7], u64::from(m));
    digits(&mut t[8..10], u64::from(d));
    digits(&mut t[11..13], rem / 3600);
    digits(&mut t[14..16], rem / 60 % 60);
    digits(&mut t[17..19], rem % 60);
    Some(t)
}

/// Writes the last `out.len()` decimal digits of `n` into `out`, zero padded.
fn digits(out: &mut [u8], mut n: u64) {
    for b in out.iter_mut().rev() {
        *b = b'0' + u8::try_from(n % 10).unwrap_or(0);
        n /= 10;
    }
}

/// The proleptic Gregorian date of a day count since 1970-01-01 (H. Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

/// The request line's fields (one per request; later one per job).
#[derive(Debug, Clone, Copy)]
pub struct RequestLine<'a> {
    pub ids: Ids,
    /// The route template (`POST /api/v1/models/{model}/search`, `unmatched`), never the path.
    pub route: &'static str,
    pub method: &'static str,
    /// The answer's status; `None` when the client went away first (class `cut`).
    pub status: Option<u16>,
    pub class: &'static str,
    /// The error answer's code.
    pub code: Option<&'a str>,
    pub channel: &'static str,
    pub tenant: Option<i64>,
    pub company: Option<i64>,
    pub user: Option<i64>,
    pub elapsed: Duration,
    pub stats: Stats,
    /// Its module logic calls (written only when there were some).
    pub sandbox: Sandbox,
    /// Slower than `ZN_LOG_SLOW_MS` (written at `warn`).
    pub slow: bool,
    /// Its aggregate reads at the aggregate share (written only when there were some:
    /// `aggregate_wait_ms`, and `aggregate_refused` when one was refused; #606).
    pub aggregates: Aggregates,
    /// Its delete walks (written only when there were some: `walk_rows` past their roots and
    /// `walk_pages`; #743).
    pub walk: Walk,
}

/// Writes `d` in milliseconds with three decimals (`1.500`), by integer arithmetic: float
/// formatting with a precision costs far more instructions per line.
fn millis(out: &mut String, d: Duration) {
    let us = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
    zn_obs::text::push_u64(out, us / 1000);
    let mut frac = *b".000";
    digits(&mut frac[1..], us % 1000);
    out.push_str(std::str::from_utf8(&frac).unwrap_or(".000"));
}

/// Writes the 32 hex digits of a trace id.
fn push_trace(out: &mut String, ids: &Ids) {
    out.push_str(std::str::from_utf8(&ids.trace.hex()).unwrap_or_default());
}

impl RequestLine<'_> {
    fn level(&self) -> Level {
        if self.slow || self.status.is_none_or(|s| s >= 500) {
            Level::WARN
        } else {
            Level::INFO
        }
    }

    /// The line in `format`, ending with a newline.
    fn write(&self, format: Format, now: SystemTime, out: &mut String) {
        let s = self.stats;
        let _ = match format {
            Format::Json => self.json(now, s, out),
            Format::Text => self.text(now, s, out),
        };
    }

    fn json(&self, now: SystemTime, s: Stats, out: &mut String) -> fmt::Result {
        use zn_obs::text::{push_i64, push_u64};
        out.push_str("{\"ts\":\"");
        timestamp(out, now)?;
        out.push_str("\",\"level\":\"");
        out.push_str(self.level().as_str());
        out.push_str("\",\"msg\":\"request\",\"trace\":\"");
        push_trace(out, &self.ids);
        out.push_str("\",\"span\":\"");
        out.push_str(std::str::from_utf8(&self.ids.span.hex()).unwrap_or_default());
        out.push_str("\",\"route\":\"");
        escape(out, self.route)?;
        out.push_str("\",\"method\":\"");
        escape(out, self.method)?;
        out.push('"');
        if let Some(status) = self.status {
            out.push_str(",\"status\":");
            push_u64(out, u64::from(status));
        }
        out.push_str(",\"class\":\"");
        escape(out, self.class)?;
        out.push('"');
        if let Some(code) = self.code {
            out.push_str(",\"code\":\"");
            escape(out, code)?;
            out.push('"');
        }
        out.push_str(",\"channel\":\"");
        escape(out, self.channel)?;
        out.push('"');
        for (name, id) in [
            (",\"tenant\":", self.tenant),
            (",\"company\":", self.company),
            (",\"user\":", self.user),
        ] {
            if let Some(id) = id {
                out.push_str(name);
                push_i64(out, id);
            }
        }
        out.push_str(",\"ms\":");
        millis(out, self.elapsed);
        out.push_str(",\"statements\":");
        push_u64(out, u64::from(s.statements));
        out.push_str(",\"round_trips\":");
        push_u64(out, u64::from(s.round_trips));
        out.push_str(",\"db_ms\":");
        millis(out, s.db);
        out.push_str(",\"wave_ms\":");
        millis(out, s.slowest_wave);
        let logic = self.sandbox;
        if logic.calls > 0 {
            out.push_str(",\"sandbox_calls\":");
            push_u64(out, u64::from(logic.calls));
            out.push_str(",\"sandbox_ms\":");
            millis(out, logic.ran);
            out.push_str(",\"sandbox_wait_ms\":");
            millis(out, logic.waited);
        }
        let a = self.aggregates;
        if a.any() {
            out.push_str(",\"aggregate_wait_ms\":");
            millis(out, a.waited);
            if a.refused() {
                out.push_str(",\"aggregate_refused\":");
                push_u64(
                    out,
                    u64::from(a.refused_tenant) + u64::from(a.refused_total),
                );
            }
        }
        let w = self.walk;
        if w.walks > 0 {
            out.push_str(",\"walk_rows\":");
            push_u64(out, w.rows);
            out.push_str(",\"walk_pages\":");
            push_u64(out, u64::from(w.pages));
        }
        if self.slow {
            out.push_str(",\"slow\":true");
        }
        out.push_str("}\n");
        Ok(())
    }

    fn text(&self, now: SystemTime, s: Stats, out: &mut String) -> fmt::Result {
        use zn_obs::text::{push_i64, push_u64};
        timestamp(out, now)?;
        out.push_str(if self.level() == Level::WARN {
            "  WARN request trace="
        } else {
            "  INFO request trace="
        });
        push_trace(out, &self.ids);
        out.push_str(" route=\"");
        escape(out, self.route)?;
        out.push_str("\" method=");
        escape(out, self.method)?;
        if let Some(status) = self.status {
            out.push_str(" status=");
            push_u64(out, u64::from(status));
        }
        out.push_str(" class=");
        escape(out, self.class)?;
        if let Some(code) = self.code {
            out.push_str(" code=");
            escape(out, code)?;
        }
        out.push_str(" channel=");
        escape(out, self.channel)?;
        for (name, id) in [
            (" tenant=", self.tenant),
            (" company=", self.company),
            (" user=", self.user),
        ] {
            if let Some(id) = id {
                out.push_str(name);
                push_i64(out, id);
            }
        }
        out.push_str(" ms=");
        millis(out, self.elapsed);
        out.push_str(" statements=");
        push_u64(out, u64::from(s.statements));
        out.push_str(" round_trips=");
        push_u64(out, u64::from(s.round_trips));
        out.push_str(" db_ms=");
        millis(out, s.db);
        out.push_str(" wave_ms=");
        millis(out, s.slowest_wave);
        let logic = self.sandbox;
        if logic.calls > 0 {
            out.push_str(" sandbox_calls=");
            push_u64(out, u64::from(logic.calls));
            out.push_str(" sandbox_ms=");
            millis(out, logic.ran);
            out.push_str(" sandbox_wait_ms=");
            millis(out, logic.waited);
        }
        let a = self.aggregates;
        if a.any() {
            out.push_str(" aggregate_wait_ms=");
            millis(out, a.waited);
            if a.refused() {
                out.push_str(" aggregate_refused=");
                push_u64(
                    out,
                    u64::from(a.refused_tenant) + u64::from(a.refused_total),
                );
            }
        }
        let w = self.walk;
        if w.walks > 0 {
            out.push_str(" walk_rows=");
            push_u64(out, w.rows);
            out.push_str(" walk_pages=");
            push_u64(out, u64::from(w.pages));
        }
        if self.slow {
            out.push_str(" slow=true");
        }
        out.push('\n');
        Ok(())
    }
}

/// Writes the request line: into the log queue once [`start`] ran (if the level lets it through),
/// otherwise as a plain `tracing` event (the `zn` command line's own requests).
pub fn request(line: &RequestLine<'_>) {
    if LevelFilter::current() < line.level() {
        return;
    }
    let now = SystemTime::now();
    let mut out = String::with_capacity(400);
    if let Some(sink) = SINK.get() {
        line.write(sink.format, now, &mut out);
        sink.queue.push(out.into_bytes());
    } else {
        line.write(Format::Text, now, &mut out);
        tracing::info!("{}", out.trim_end());
    }
}

// ── panics print their location only ──

thread_local! {
    /// Whether this thread is inside [`panic_hook`]'s hook (a panic while logging one).
    static IN_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// Replaces the process's panic hook with one that logs, through `tracing` at error level, the code
/// `ZN-H499`, the thread's name and where it panicked (`file:line:column`), never the payload: a
/// panic message may carry a value, a token or a statement (CLAUDE.md rule 11), and the default hook
/// would print it to stderr. A panic while that line is written (inside the logging itself) writes
/// a fixed line to stderr instead, and a panic before any subscriber is set writes the same line,
/// plain, to stderr. Call first thing in `main`, before the settings are read (both binaries do);
/// the server's catch layer ([`crate::harden::caught`]) answers the request.
pub fn panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        if IN_HOOK.with(|h| h.replace(true)) {
            let _ = writeln!(
                std::io::stderr(),
                "ZN-H499: a thread panicked while logging a panic"
            );
            return;
        }
        let mut location = String::with_capacity(96);
        match info.location() {
            Some(l) => {
                let _ = write!(location, "{}:{}:{}", l.file(), l.line(), l.column());
            }
            None => location.push_str("unknown"),
        }
        let thread = std::thread::current();
        if !tracing::dispatcher::has_been_set() {
            // Before the logs start (settings still being read): the same line, plain, on stderr.
            let _ = writeln!(
                std::io::stderr(),
                "ZN-H499: a thread panicked at {location}; its message is not logged"
            );
            IN_HOOK.with(|h| h.set(false));
            return;
        }
        tracing::error!(
            location = location.as_str(),
            thread = thread.name().unwrap_or("unnamed"),
            "ZN-H499: a thread panicked; its message is not logged"
        );
        IN_HOOK.with(|h| h.set(false));
    }));
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing_subscriber::layer::SubscriberExt as _;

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

    #[test]
    fn timestamps_are_rfc3339_in_utc() {
        let mut s = String::new();
        let t = UNIX_EPOCH + Duration::from_micros(1_765_531_800_123_456);
        assert!(timestamp(&mut s, t).is_ok());
        assert_eq!(s, "2025-12-12T09:30:00.123456Z");
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(11_016), (2000, 2, 29));
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(20_819), (2027, 1, 1));
    }

    #[test]
    fn escaping_covers_quotes_backslashes_and_controls() {
        let mut s = String::new();
        assert!(escape(&mut s, "a\"b\\c\nd\u{1}é").is_ok());
        assert_eq!(s, "a\\\"b\\\\c\\nd\\u0001é");
    }

    /// Captures JSON lines of events logged inside `f` on this thread.
    fn capture(f: impl FnOnce()) -> String {
        capture_in(Format::Json, f)
    }

    /// Captures the lines of events logged inside `f` on this thread, in `format`.
    fn capture_in(format: Format, f: impl FnOnce()) -> String {
        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf::default();
        let make = {
            let buf = buf.clone();
            move || buf.clone()
        };
        match format {
            Format::Json => {
                let subscriber = tracing_subscriber::registry().with(
                    tracing_subscriber::fmt::layer()
                        .with_writer(make)
                        .event_format(JsonEvent),
                );
                tracing::subscriber::with_default(subscriber, f);
            }
            Format::Text => {
                let subscriber = tracing_subscriber::registry().with(
                    tracing_subscriber::fmt::layer()
                        .with_writer(make)
                        .with_target(false)
                        .with_ansi(false)
                        .fmt_fields(text_fields()),
                );
                tracing::subscriber::with_default(subscriber, f);
            }
        }
        let bytes = buf.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn events_become_json_lines_with_codes_and_redaction() {
        let out = capture(|| {
            tracing::warn!(
                lane = "write",
                waited_ms = 3u64,
                ok = true,
                "ZN-H452: no connection free"
            );
            tracing::info!(code = "ZN-E186", "serving a dev build \"x\"");
            for name in REDACTED {
                tracing::info!(
                    password = "canary-p",
                    token = "canary-t",
                    secret = "canary-s",
                    authorization = "canary-a",
                    cookie = "canary-c",
                    credential = "canary-r",
                    api_key = "canary-k",
                    "{name}"
                );
            }
            tracing::info!(ratio = f64::NAN, n = -4i64, "numbers");
        });
        let lines: Vec<serde_json::Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or(serde_json::Value::Null))
            .collect();
        assert_eq!(lines.len(), 10, "{out}");
        let first = &lines[0];
        assert_eq!(first["level"], "WARN");
        assert_eq!(first["msg"], "ZN-H452: no connection free");
        assert_eq!(first["code"], "ZN-H452");
        assert_eq!(first["lane"], "write");
        assert_eq!(first["waited_ms"], 3);
        assert_eq!(first["ok"], true);
        assert!(first["ts"].as_str().is_some_and(|t| t.ends_with('Z')));
        assert_eq!(
            lines[1]["code"], "ZN-E186",
            "an explicit code is kept, never doubled"
        );
        assert_eq!(lines[1]["msg"], "serving a dev build \"x\"");
        assert!(!out.contains("canary"), "{out}");
        assert_eq!(lines[2]["password"], "[redacted]");
        assert_eq!(lines[2]["api_key"], "[redacted]");
        assert_eq!(lines[9]["ratio"], "NaN");
        assert_eq!(lines[9]["n"], -4);
        // The happy path: the redacted lines were written, with their messages.
        assert_eq!(lines[8]["msg"], "key");
    }

    #[test]
    fn the_request_line_has_ids_and_counts_never_more() {
        let ids = zn_obs::Ids {
            trace: zn_obs::ids::new_trace(),
            span: zn_obs::ids::new_span(),
            sampled: false,
        };
        let line = RequestLine {
            ids,
            route: "POST /api/v1/models/{model}/search",
            method: "POST",
            status: Some(422),
            class: "4xx",
            code: Some("ZN-H422"),
            channel: "http",
            tenant: Some(41),
            company: Some(3),
            user: None,
            elapsed: Duration::from_micros(1500),
            stats: Stats::default(),
            sandbox: Sandbox::default(),
            slow: false,
            aggregates: Aggregates::default(),
            walk: Walk::default(),
        };
        let mut json = String::new();
        line.write(Format::Json, UNIX_EPOCH, &mut json);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(v["trace"], ids.trace.to_string());
        assert_eq!(v["route"], "POST /api/v1/models/{model}/search");
        assert_eq!(
            (v["status"].clone(), v["code"].clone()),
            (422.into(), "ZN-H422".into())
        );
        assert_eq!(
            (v["tenant"].clone(), v["company"].clone()),
            (41.into(), 3.into())
        );
        assert!(v.get("user").is_none(), "an unknown user is left out");
        assert_eq!(v["ms"], 1.5);
        assert_eq!(v["level"], "INFO");
        let mut text = String::new();
        let cut = RequestLine {
            status: None,
            class: "cut",
            code: None,
            slow: true,
            ..line
        };
        cut.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(
            text.starts_with("1970-01-01T00:00:00.000000Z  WARN request trace="),
            "{text}"
        );
        assert!(
            text.contains(" class=cut ") && !text.contains("status="),
            "{text}"
        );
        assert!(text.ends_with(" slow=true\n"), "{text}");
        assert!(
            v.get("sandbox_calls").is_none() && !text.contains("sandbox"),
            "no logic, no logic fields"
        );
        // A request that called module logic carries its engine time and queue wait.
        let mut sandbox = Sandbox::default();
        sandbox.calls = 2;
        sandbox.ran = Duration::from_micros(2500);
        sandbox.waited = Duration::from_micros(250);
        let logic = RequestLine { sandbox, ..line };
        let mut json = String::new();
        logic.write(Format::Json, UNIX_EPOCH, &mut json);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(
            (
                v["sandbox_calls"].clone(),
                v["sandbox_ms"].clone(),
                v["sandbox_wait_ms"].clone()
            ),
            (2.into(), 2.5.into(), 0.25.into()),
            "{json}"
        );
        let mut text = String::new();
        logic.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(
            text.contains(" sandbox_calls=2 sandbox_ms=2.500 sandbox_wait_ms=0.250"),
            "{text}"
        );
    }

    #[test]
    fn the_drop_notice_names_its_code() {
        let n = String::from_utf8(notice(3)).unwrap_or_default();
        assert!(n.contains("ZN-V904: 3 log lines were dropped"), "{n}");
        assert!(n.ends_with('\n'));
        let text = String::from_utf8(notice_in(Format::Text, 3)).unwrap_or_default();
        assert!(text.contains("  WARN ZN-V904: 3 log lines"), "{text}");
        let json = String::from_utf8(notice_in(Format::Json, 5)).unwrap_or_default();
        assert!(json.ends_with("}\n"), "{json}");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(v["level"], "WARN");
        assert_eq!(v["code"], "ZN-V904");
        assert_eq!(v["dropped"], 5);
        assert_eq!(
            v["msg"],
            "ZN-V904: 5 log lines were dropped: the log queue was full"
        );
        assert!(
            v["ts"]
                .as_str()
                .is_some_and(|t| t.len() == 27 && t.ends_with('Z'))
        );
    }

    #[test]
    fn text_lines_redact_the_same_field_names() {
        let out = capture_in(Format::Text, || {
            tracing::info!(
                password = "canary-p",
                token = "canary-t",
                Secret = "canary-s",
                authorization = "canary-a",
                cookie = "canary-c",
                credential = "canary-r",
                api_KEY = "canary-k",
                lane = "write",
                n = 3u64,
                "signed in"
            );
        });
        assert!(!out.contains("canary"), "{out}");
        // The happy path: the line was written with its message and its plain fields.
        assert!(out.contains(" signed in "), "{out}");
        for field in [
            "password=[redacted]",
            "token=[redacted]",
            "Secret=[redacted]",
            "api_KEY=[redacted]",
            "lane=\"write\"",
            "n=3",
        ] {
            assert!(out.contains(field), "{field}: {out}");
        }
        assert_eq!(out.lines().count(), 1, "{out}");
    }

    #[test]
    fn redaction_is_by_any_word_in_any_case_without_more() {
        for name in [
            "password", "PASSWORD", "x_token", "Cookie2", "apiKey", "monkey",
        ] {
            assert!(redacted(name), "{name}");
        }
        for name in ["lane", "message", "pass", "tok", "ke", ""] {
            assert!(!redacted(name), "{name}");
        }
    }

    #[test]
    fn the_cached_second_changes_with_the_clock() {
        let at = |micros: u64| {
            let mut s = String::new();
            assert!(timestamp(&mut s, UNIX_EPOCH + Duration::from_micros(micros)).is_ok());
            s
        };
        assert_eq!(at(1_765_531_800_000_001), "2025-12-12T09:30:00.000001Z");
        assert_eq!(at(1_765_531_800_999_999), "2025-12-12T09:30:00.999999Z");
        assert_eq!(at(1_765_531_801_000_000), "2025-12-12T09:30:01.000000Z");
        assert_eq!(
            at(1_765_531_800_500_000),
            "2025-12-12T09:30:00.500000Z",
            "back"
        );
        assert_eq!(at(951_825_599_000_000), "2000-02-29T11:59:59.000000Z");
        // Past the year 9999: the slow path, same shape.
        assert_eq!(at(253_402_300_800_000_007), "10000-01-01T00:00:00.000007Z");
        assert_eq!(
            seconds_text(253_402_300_799).map(|t| t[..4].to_vec()),
            Some(b"9999".to_vec())
        );
        assert_eq!(seconds_text(253_402_300_800), None);
        let mut d = [0u8; 3];
        digits(&mut d, 7);
        assert_eq!(&d, b"007");
        digits(&mut d, 12_345);
        assert_eq!(&d, b"345", "the last digits");
    }

    #[test]
    fn milliseconds_have_three_decimals() {
        for (d, text) in [
            (Duration::ZERO, "0.000"),
            (Duration::from_nanos(999), "0.000"),
            (Duration::from_micros(1500), "1.500"),
            (Duration::from_micros(2_000_007), "2000.007"),
        ] {
            let mut out = String::new();
            millis(&mut out, d);
            assert_eq!(out, text);
        }
    }

    // ── the aggregate share (#606) ──

    #[test]
    fn the_request_line_names_aggregate_reads_only_when_there_were_some() {
        let line = RequestLine {
            ids: zn_obs::Ids {
                trace: zn_obs::ids::new_trace(),
                span: zn_obs::ids::new_span(),
                sampled: false,
            },
            route: "POST /api/v1/models/{model}/count",
            method: "POST",
            status: Some(503),
            class: "5xx",
            code: Some("ZN-H731"),
            channel: "http",
            tenant: Some(41),
            company: None,
            user: Some(7),
            elapsed: Duration::from_micros(1500),
            stats: Stats::default(),
            sandbox: Sandbox::default(),
            slow: false,
            aggregates: Aggregates::default(),
            walk: Walk::default(),
        };
        // No aggregate read, no aggregate fields; an admitted one carries its wait, a refused one
        // its refusals too (#606).
        let mut json = String::new();
        line.write(Format::Json, UNIX_EPOCH, &mut json);
        let mut text = String::new();
        line.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(
            !json.contains("aggregate") && !text.contains("aggregate"),
            "no aggregate, no aggregate fields"
        );
        let mut aggregates = Aggregates::default();
        aggregates.admitted = 1;
        aggregates.waited = Duration::from_micros(1250);
        let admitted = RequestLine { aggregates, ..line };
        let mut json = String::new();
        admitted.write(Format::Json, UNIX_EPOCH, &mut json);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(v["aggregate_wait_ms"], 1.25, "{json}");
        assert!(v.get("aggregate_refused").is_none(), "{json}");
        aggregates.refused_tenant = 1;
        aggregates.refused_total = 2;
        let refused = RequestLine { aggregates, ..line };
        let mut json = String::new();
        refused.write(Format::Json, UNIX_EPOCH, &mut json);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(
            (
                v["aggregate_wait_ms"].clone(),
                v["aggregate_refused"].clone()
            ),
            (1.25.into(), 3.into()),
            "{json}"
        );
        let mut text = String::new();
        refused.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(
            text.contains(" aggregate_wait_ms=1.250 aggregate_refused=3"),
            "{text}"
        );
        let mut text = String::new();
        admitted.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(
            text.contains(" aggregate_wait_ms=1.250") && !text.contains("aggregate_refused"),
            "{text}"
        );
    }

    // ── the delete walks (#743) ──

    #[test]
    fn a_delete_walk_writes_its_rows_and_pages() {
        let line = RequestLine {
            ids: Ids {
                trace: zn_obs::ids::new_trace(),
                span: zn_obs::ids::new_span(),
                sampled: false,
            },
            route: "DELETE /api/v1/models/{model}/records/{id}",
            method: "DELETE",
            status: Some(204),
            class: "2xx",
            code: None,
            channel: "http",
            tenant: Some(41),
            company: None,
            user: Some(7),
            elapsed: Duration::from_micros(1500),
            stats: Stats::default(),
            sandbox: Sandbox::default(),
            slow: false,
            aggregates: Aggregates::default(),
            walk: Walk::default(),
        };
        // No walk, no walk fields.
        let mut json = String::new();
        line.write(Format::Json, UNIX_EPOCH, &mut json);
        let mut text = String::new();
        line.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(
            !json.contains("walk") && !text.contains("walk"),
            "{json}{text}"
        );
        // A walk that reached nothing past its roots still writes both fields.
        let mut walk = Walk::default();
        walk.walks = 2;
        walk.rows = 249;
        walk.pages = 3;
        let walked = RequestLine { walk, ..line };
        let mut json = String::new();
        walked.write(Format::Json, UNIX_EPOCH, &mut json);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(
            (v["walk_rows"].clone(), v["walk_pages"].clone()),
            (249.into(), 3.into()),
            "{json}"
        );
        let mut text = String::new();
        walked.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(text.contains(" walk_rows=249 walk_pages=3"), "{text}");
        walk.rows = 0;
        walk.pages = 1;
        let mut text = String::new();
        RequestLine { walk, ..line }.write(Format::Text, UNIX_EPOCH, &mut text);
        assert!(text.contains(" walk_rows=0 walk_pages=1"), "{text}");
    }
}
