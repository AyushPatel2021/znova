//! The only `unsafe` code in znova (CLAUDE.md rule 13; inventory in the crate docs). Three unsafe
//! blocks, each wrapped in a safe function whose contract makes the call sound.
#![allow(unsafe_code)]

use rquickjs::module::Declared;
use rquickjs::{CString, Ctx, Module, TypedArray, Value};

use crate::engine::Bytecode;

/// Loads a module from bytecode.
pub(super) fn load_module<'js>(
    ctx: Ctx<'js>,
    code: &Bytecode,
) -> rquickjs::Result<Module<'js, Declared>> {
    // SAFETY: QuickJS-ng's bytecode reader trusts its input: malformed or hostile bytecode is memory
    // corruption, so the precondition is TRUSTED bytecode for this exact engine build. A `Bytecode` has a
    // crate-private constructor and is made only by `QuickJs::compile`, which wrote these bytes with
    // `Module::write` from the same statically linked QuickJS-ng in this process, and the caller checked
    // `code.engine()` first. The bytes need not outlive the call: rquickjs passes
    // `JS_READ_OBJ_ROM_DATA`, which is 0 (obsolete) in this QuickJS-ng, so the reader copies everything.
    // `Bytecode` must never gain `Deserialize` or any other way to be built from stored or received bytes.
    unsafe { Module::load(ctx, code.bytes()) }
}

/// A number type a typed array holds.
pub(super) trait Element: Copy {
    /// Copies the elements of `value` into a new `Vec`; `None` when `value` is not a typed array of
    /// exactly this element type and exactly `len` elements (checked before anything is copied), or
    /// its buffer is detached.
    fn copy_from(value: Value<'_>, len: usize) -> Option<Vec<Self>>;
}

macro_rules! element {
    ($($t:ty),*) => {$(
        impl Element for $t {
            fn copy_from(value: Value<'_>, len: usize) -> Option<Vec<Self>> {
                let array = TypedArray::<$t>::from_value(value).ok()?;
                // SAFETY: `as_bytes` borrows memory the engine owns, valid only while no JavaScript
                // runs. The slice lives only inside this function, which runs no JavaScript and calls
                // nothing that could: it decodes the bytes into an owned `Vec` (element by element, so
                // alignment does not matter) before returning. `as_bytes` returns `None` for a detached
                // buffer and applies the view's offset and length.
                let bytes = unsafe { array.as_bytes() }?;
                if bytes.len() != len.checked_mul(std::mem::size_of::<$t>())? {
                    return None;
                }
                bytes
                    .chunks_exact(std::mem::size_of::<$t>())
                    .map(|b| b.try_into().ok().map(<$t>::from_ne_bytes))
                    .collect()
            }
        }
    )*};
}
element!(f64, i32, i64, u8);

/// The bytes of an engine string converted to UTF-8 by the engine, borrowed from `text`. Unlike
/// `CString::as_str` these are not assumed to be valid UTF-8: QuickJS-ng writes an unpaired surrogate as
/// a 3-byte sequence that is not, so callers validate (or convert lossily) before making a `str`.
pub(super) fn cstring_bytes<'a>(text: &'a CString<'_>) -> &'a [u8] {
    // SAFETY: a `CString` owns the buffer `JS_ToCStringLen` returned: `as_ptr` is non-null and points
    // to `len` initialized bytes, which stay allocated and unchanged until the `CString` is dropped
    // (it frees them in `Drop`, and nothing else writes to them). The returned slice borrows `text`,
    // so it cannot outlive that buffer. `u8` has no alignment or validity requirements.
    unsafe { std::slice::from_raw_parts(text.as_ptr().cast::<u8>(), text.len()) }
}
