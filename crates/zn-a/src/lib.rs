// ZN-E101
// an `unsafe { }` block in a comment is fine
#![deny(unsafe_code)]
#[allow(
    dead_code,
)]
fn x() {}
/* unsafe { } and
 no_mangle */
fn y<'a>(a: &'a str) { let q = '"'; let s = "unsafe { } \" no_mangle"; let r = r#"unsafe fn "#; }
