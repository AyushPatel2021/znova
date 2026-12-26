//! The contract constants (docs/decisions.md 7.24 part 5). Constants, not settings: a template that
//! passes `zn check` on one server must pass on every other. Each is tested at the limit and one past
//! it, and the SDK's copies are compared with these by its tests.

/// Bytes of one template file (a mail body, its text part, a report layout, a partial, a patch).
pub const MAX_TEMPLATE_BYTES: usize = 256 * 1024;
/// Elements and text runs of one template file.
pub const MAX_TEMPLATE_NODES: usize = 10_000;
/// Elements nested inside each other in one template file.
pub const MAX_TEMPLATE_DEPTH: usize = 32;
/// Loops nested inside each other, across includes.
pub const MAX_LOOP_DEPTH: usize = 3;
/// The largest `z-limit` of one loop.
pub const MAX_LOOP_LIMIT: u32 = 1_000;
/// The product of the `z-limit`s along a chain of nested HTML loops, across includes.
pub const MAX_LOOP_ROWS: u64 = 10_000;
/// Includes nested inside each other.
pub const MAX_INCLUDE_DEPTH: usize = 4;
/// Distinct field paths one template reads.
pub const MAX_TEMPLATE_PATHS: usize = 256;
/// Nodes of one expression.
pub const MAX_EXPR_NODES: usize = 64;
/// Bytes of a mail's stylesheet.
pub const MAX_CSS_BYTES: usize = 64 * 1024;
/// Characters of a subject, as written and as rendered.
pub const MAX_SUBJECT_CHARS: usize = 250;
/// Bytes of a file name before its extension, as written and as rendered.
pub const MAX_FILENAME_BYTES: usize = 200;
/// Fields one path may chain from the template's model, loop sources included (mail's `ZN-E300` bound).
pub const MAX_PATH_STEPS: usize = 4;
/// Levels of nodes nested inside each other in a template once its patches apply (a top-level node
/// at 1, a text inside it at 2): a patch adds to a tree that one file's [`MAX_TEMPLATE_DEPTH`] no
/// longer bounds, and every check walks it.
pub const MAX_MERGED_DEPTH: usize = 64;
/// Nodes of a template once its patches apply.
pub const MAX_MERGED_NODES: usize = 50_000;
/// Files of one module's `partials/` folder, and separately of its `patches/` folder.
pub const MAX_TEMPLATE_FILES: usize = 128;
/// Images of one report's `assets/` folder.
pub const MAX_REPORT_ASSETS: usize = 64;
