//! The module logic bridge (docs/decisions.md section 2.1). Runs module business logic, written in
//! TypeScript and stripped to plain JavaScript preserving positions, in QuickJS-ng behind the
//! engine-neutral [`LogicEngine`] trait.
//!
//! - [`Batch`]: records cross as columns (typed arrays, validity bitmaps, offsets for one-to-many).
//! - [`Call`] / [`Expect`] / [`Output`]: computes and onchange-style calls return columns, constraints
//!   return violations, actions return a [`WriteSet`]. Every result is checked; a wrong shape is
//!   `logic.contract`.
//! - [`Limits`]: a CPU deadline per call, a memory limit and a stack limit per runtime.
//! - [`Pool`]: runtimes per (tenant, module) on dedicated engine threads, hot reload from bytecode, idle
//!   eviction.
//! - [`QuickJs`]: the tier-1 adapter. Every adapter passes the suite in `tests/conformance`.
//!
//! Logic sees only the globals in [`GLOBALS`]: no `Date` or `Math.random` (dates cross as numbers and
//! `now` arrives in the params, so a call is deterministic and can be retried), no `Intl` (formatting is
//! the host's), no `Promise` or job queue (logic is synchronous), no `eval`. The realm is frozen before
//! the bundle loads (every built-in and global, `quickjs/realm.js`), so module code can change neither
//! what the SDK libraries in its bundle nor what the host reads (docs/decisions.md 2.1).
//!
//! # Unsafe inventory
//!
//! This is the only crate allowed `unsafe` (CLAUDE.md rule 13). It denies `unsafe_code` everywhere and
//! allows it in one file, `src/quickjs/raw.rs`, which holds exactly three blocks, each with its SAFETY note:
//!
//! 1. `raw::load_module`: `rquickjs::Module::load` reads bytecode, which the engine trusts. Sound
//!    because a [`Bytecode`] is made only by [`QuickJs`]'s own compile in this process and can never be
//!    built from stored or received bytes.
//! 2. `raw::Element::copy_from` (one macro body, instantiated for `f64`, `i32`, `i64`, `u8`):
//!    `TypedArray::as_bytes` borrows engine memory to copy an output column into a `Vec`, with no
//!    JavaScript running while the borrow lives. The safe alternative, one property read per element,
//!    costs about 1 ms per 10k-row column. The length is checked before anything is copied.
//! 3. `raw::cstring_bytes`: borrows the bytes of an `rquickjs::CString` (a buffer it owns) as `&[u8]`.
//!    Needed because `CString::as_str` assumes valid UTF-8, which QuickJS-ng does not guarantee (an
//!    unpaired surrogate is written as an invalid 3-byte sequence); the bytes are validated, or
//!    converted lossily for error text, before they become a `str`.
//!
//! `tools/check_repo.py` fails if `unsafe` appears in any other file, and clippy's
//! `undocumented_unsafe_blocks` is denied here.
#![deny(unsafe_code)]

mod batch;
mod call;
mod engine;
mod error;
mod pool;
mod quickjs;
mod source_map;

pub use batch::{
    Batch, Children, Column, ColumnType, Values, bitmap_len, get_bit, is_field_name, set_bit,
};
pub use call::{
    Call, ColumnSpec, Expect, IdRef, Labels, Limits, MAX_ADDRESS, MAX_MAIL_EXTRA, MAX_MAIL_KEY,
    Output, Violation, WriteOp, WriteSet, is_address, is_format, violations_from_json,
    write_set_from_json,
};
pub use engine::{Bytecode, LogicEngine, LogicInstance, Source};
pub use error::{
    Frame, LogicCode, LogicError, MAX_FRAMES, MAX_MESSAGE, MAX_NAME, MAX_STACK, parse_stack,
};
pub use pool::{
    ANSWER_GRACE, LOAD_BACKOFF, MAX_LOAD_BACKOFF, ModuleKey, Pool, PoolConfig, PoolStats, Reply,
    Timing,
};
pub use quickjs::{Instance as QuickJsInstance, QuickJs};
pub use source_map::SourceMap;

/// The global names logic may see, sorted: ES2023 standard objects minus the nondeterministic,
/// asynchronous and code-from-string ones, plus our host set (`host`). Part of the engine-neutral
/// contract: every adapter must expose exactly these.
pub const GLOBALS: &[&str] = &[
    "AggregateError",
    "Array",
    "ArrayBuffer",
    "BigInt",
    "BigInt64Array",
    "BigUint64Array",
    "Boolean",
    "DataView",
    "Error",
    "EvalError",
    "Float32Array",
    "Float64Array",
    "Function",
    "Infinity",
    "Int16Array",
    "Int32Array",
    "Int8Array",
    "JSON",
    "Map",
    "Math",
    "NaN",
    "Number",
    "Object",
    "Proxy",
    "RangeError",
    "ReferenceError",
    "Reflect",
    "RegExp",
    "Set",
    "String",
    "Symbol",
    "SyntaxError",
    "TypeError",
    "URIError",
    "Uint16Array",
    "Uint32Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "WeakMap",
    "WeakSet",
    "decodeURI",
    "decodeURIComponent",
    "encodeURI",
    "encodeURIComponent",
    "globalThis",
    "host",
    "isFinite",
    "isNaN",
    "parseFloat",
    "parseInt",
    "undefined",
];
