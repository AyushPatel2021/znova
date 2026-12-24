// The template contract's limits the SDK checks before `zn check` does (decisions 7.24 part 5): copies of
// the constants of `crates/zn-template/src/limits.rs`, which is the contract; the SDK's tests compare them.

/** Bytes of one template file: a mail body or text part, a layout, a partial, a patch. */
export const MAX_TEMPLATE_BYTES = 256 * 1024;
/** Bytes of a mail's stylesheet. */
export const MAX_CSS_BYTES = 64 * 1024;
/** Characters of a subject, as written. */
export const MAX_SUBJECT_CHARS = 250;
/** Bytes of a file name before its extension, as written. */
export const MAX_FILENAME_BYTES = 200;
/** Images in one report's `assets/`: each a file the layout names with `<z-image asset="...">`. */
export const MAX_REPORT_ASSETS = 64;
/** Files of one module's `partials/` folder, and separately of its `patches/` folder. */
export const MAX_TEMPLATE_FILES = 128;
