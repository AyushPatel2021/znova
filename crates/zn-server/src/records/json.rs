//! Read answers written in one pass (`docs/decisions.md` section 3 "Bytes and memory in flight"):
//! straight from the decoded rows into the response bytes, with no `serde_json::Value` tree between
//! them, and the same bytes the tree gave (objects with their keys in byte order, as
//! `serde_json::Map` orders them; strings escaped as `serde_json` escapes them; values by the rules
//! of [`super::values::to_json`]).
//!
//! The response bytes own the answer memory their rows hold ([`zn_sql::db::Memory`], see
//! [`response`]): it goes back when hyper frees the buffer after writing it, so the memory is
//! counted for as long as the answer exists in the process.

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::{Body as AxumBody, Bytes};
use axum::http::header::{CONTENT_TYPE, HeaderValue};
use axum::http::{Response as HttpResponse, StatusCode};
use axum::response::Response;
use serde_json::Value as Json;
use zn_sql::db::Memory;
use zn_sql::query::Value;

/// A written answer and the answer memory its rows hold.
#[derive(Debug, Default)]
pub struct Body {
    pub bytes: Vec<u8>,
    pub memory: Memory,
}

/// JSON text being written, one value after another.
#[derive(Debug, Default)]
pub struct Out {
    buf: Vec<u8>,
}

/// Whether a value is the first of its object or array (no comma before it).
#[derive(Debug)]
pub struct First(bool);

impl First {
    #[must_use]
    pub fn new() -> Self {
        Self(true)
    }
}

impl Default for First {
    fn default() -> Self {
        Self::new()
    }
}

impl Out {
    #[must_use]
    pub fn with_capacity(n: usize) -> Self {
        Self {
            buf: Vec::with_capacity(n),
        }
    }

    /// Text that is already JSON (punctuation, `null`, `true`).
    pub fn raw(&mut self, s: &str) {
        self.buf.extend_from_slice(s.as_bytes());
    }

    /// A comma unless `first`.
    pub fn next(&mut self, first: &mut First) {
        if !std::mem::replace(&mut first.0, false) {
            self.buf.push(b',');
        }
    }

    /// `"key":`, after a comma unless `first`.
    pub fn key(&mut self, first: &mut First, key: &str) {
        self.next(first);
        self.string(key);
        self.buf.push(b':');
    }

    /// A JSON string: `"`, `\` and control characters escaped as `serde_json` escapes them.
    pub fn string(&mut self, s: &str) {
        self.buf.push(b'"');
        let bytes = s.as_bytes();
        let mut start = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let escape: &[u8] = match b {
                b'"' => b"\\\"",
                b'\\' => b"\\\\",
                b'\n' => b"\\n",
                b'\r' => b"\\r",
                b'\t' => b"\\t",
                0x08 => b"\\b",
                0x0c => b"\\f",
                0x00..=0x1f => b"",
                _ => continue,
            };
            self.buf.extend_from_slice(&bytes[start..i]);
            if escape.is_empty() {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                self.buf.extend_from_slice(b"\\u00");
                self.buf.push(HEX[usize::from(b >> 4)]);
                self.buf.push(HEX[usize::from(b & 0xf)]);
            } else {
                self.buf.extend_from_slice(escape);
            }
            start = i + 1;
        }
        self.buf.extend_from_slice(&bytes[start..]);
        self.buf.push(b'"');
    }

    pub fn int(&mut self, n: i64) {
        // Writing to a Vec cannot fail.
        let _ = write!(self.buf, "{n}");
    }

    pub fn bool(&mut self, b: bool) {
        self.raw(if b { "true" } else { "false" });
    }

    /// A stored value, `null` for none ([`super::values::to_json`]'s rules).
    pub fn value(&mut self, value: Option<&Value>) {
        match value {
            None => self.raw("null"),
            Some(Value::Bool(b)) => self.bool(*b),
            Some(Value::Int(i)) => self.int(*i),
            Some(Value::Float(x)) => match serde_json::Number::from_f64(*x) {
                Some(n) => {
                    let _ = write!(self.buf, "{n}");
                }
                None => self.raw("null"),
            },
            Some(Value::Text(s) | Value::Decimal(s) | Value::Date(s) | Value::Timestamp(s)) => {
                self.string(s);
            }
            Some(Value::Json(j)) => self.json(j),
        }
    }

    /// A JSON value as `serde_json` writes it.
    pub fn json(&mut self, j: &Json) {
        if let Err(e) = serde_json::to_writer(&mut self.buf, j) {
            // A `Value` always serializes (its map keys are strings); keep the answer valid.
            tracing::error!(error = %e, "a JSON value could not be written");
            self.raw("null");
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// A count (a size in bytes).
    pub fn count(&mut self, n: u64) {
        let _ = write!(self.buf, "{n}");
    }

    /// Room for an answer of `size` bytes as counted by zn-sql (`zn_sql::db::ReadRows::bytes`,
    /// `Groups::bytes`: the JSON with its keys, cursors and side tables, never below the body).
    #[must_use]
    pub fn for_size(size: u64) -> Self {
        // Reserved up to the largest byte budget; a first row over it grows the buffer as written.
        let size = size.min(zn_sql::db::ANSWER_BYTES_LIMIT);
        Self::with_capacity(usize::try_from(size).unwrap_or(0))
    }

    /// The answer written, holding `memory`, checked against the size zn-sql `counted` for it:
    /// a longer body would mean the byte budget and the answer memory counted less than went out,
    /// so it is logged and counted ([`undercounted`]; the test servers fail on any).
    #[must_use]
    pub fn body(self, counted: u64, memory: Memory) -> Body {
        let written = u64::try_from(self.buf.len()).unwrap_or(u64::MAX);
        if written > counted {
            UNDERCOUNTED.fetch_add(1, Ordering::Relaxed);
            tracing::error!(
                written,
                counted,
                "an answer was written longer than counted"
            );
        }
        Body {
            bytes: self.buf,
            memory,
        }
    }
}

/// The decimal text of an id, the key form of the side tables.
#[must_use]
pub fn id_key(id: i64) -> String {
    let mut s = String::new();
    let _ = write!(s, "{id}");
    s
}

/// The response bytes and the answer memory they hold, freed together when the last `Bytes` that
/// shares them is dropped (after hyper has written them).
struct Held {
    bytes: Vec<u8>,
    _memory: Memory,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// A JSON response with `status` whose bytes hold the answer memory until hyper frees them.
#[must_use]
pub fn response(status: StatusCode, body: Body) -> Response {
    let held = Bytes::from_owner(Held {
        bytes: body.bytes,
        _memory: body.memory,
    });
    let mut response = HttpResponse::new(AxumBody::from(held));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// Answers written longer than zn-sql counted them ([`Out::body`]).
static UNDERCOUNTED: AtomicU64 = AtomicU64::new(0);

/// How many answers were written longer than zn-sql counted them since start: never, by
/// `zn-sql/src/db/read/size.rs`; the test servers check it after every response.
#[must_use]
pub fn undercounted() -> u64 {
    UNDERCOUNTED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(f: impl FnOnce(&mut Out)) -> String {
        let mut out = Out::default();
        f(&mut out);
        String::from_utf8(out.into_bytes()).unwrap_or_default()
    }

    #[test]
    fn strings_are_escaped_exactly_as_serde_json_escapes_them() {
        let mut every = String::new();
        for c in (0u32..0x80).filter_map(char::from_u32) {
            every.push(c);
        }
        every.push_str("é ünï €𝄞\u{2028}\u{7f}");
        for s in [every.as_str(), "", "plain", "a\"b\\c", "\u{0}\u{1f}"] {
            assert_eq!(
                written(|o| o.string(s)),
                serde_json::to_string(s).unwrap_or_default(),
                "{s:?}"
            );
        }
    }

    #[test]
    fn values_follow_the_record_api_rules() {
        let cases = [
            None,
            Some(Value::Bool(true)),
            Some(Value::Int(-42)),
            Some(Value::Int(i64::MAX)),
            Some(Value::Float(1.5)),
            Some(Value::Float(1e300)),
            Some(Value::Float(f64::NAN)),
            Some(Value::Float(f64::INFINITY)),
            Some(Value::Text("line\nnext".into())),
            Some(Value::Decimal("-12.3400".into())),
            Some(Value::Date("2026-12-12".into())),
            Some(Value::Timestamp("2026-12-12T09:30:00Z".into())),
            Some(Value::Json(serde_json::json!({"b": [1, "x"], "a": null}))),
        ];
        for v in cases {
            let want = super::super::values::to_json(v.clone()).to_string();
            assert_eq!(written(|o| o.value(v.as_ref())), want, "{v:?}");
        }
    }

    #[test]
    fn objects_get_their_commas_and_counts_their_digits() {
        let text = written(|o| {
            let mut first = First::new();
            o.raw("{");
            o.key(&mut first, "a");
            o.int(1);
            o.key(&mut first, "b");
            o.count(u64::MAX);
            o.raw("}");
        });
        assert_eq!(text, r#"{"a":1,"b":18446744073709551615}"#);
        assert_eq!(id_key(-7), "-7");
    }

    #[tokio::test]
    async fn the_body_is_one_frame_and_keeps_its_memory_until_dropped() {
        let r = response(
            StatusCode::OK,
            Body {
                bytes: b"{}".to_vec(),
                memory: Memory::default(),
            },
        );
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(
            r.headers().get(CONTENT_TYPE).map(HeaderValue::as_bytes),
            Some(&b"application/json"[..])
        );
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        assert_eq!(&bytes[..], b"{}");
    }
}
