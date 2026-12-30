// The view contract's limits the SDK checks before `zn check` does (decisions 4.2 part 11): copies of the
// constants of `crates/zn-engine/src/manifest/view.rs`, which is the contract; the SDK's tests compare them.

/** Views in one module. */
export const MAX_VIEWS = 512;
/** Bytes of one view file, the template language's bound on a template file. */
export const MAX_VIEW_BYTES = 256 * 1024;
/** Nodes of one view's template tree. */
export const MAX_VIEW_NODES = 10_000;
/** Depth of one view's template tree. */
export const MAX_VIEW_DEPTH = 32;
/** Terms of a view's default grouping, rows and columns together: the default of `ZN_GROUP_TERMS`. */
export const MAX_GROUP_DEFAULT_TERMS = 8;
/** The largest size a view may set (`page`, `columns`, `lanes`, `lane-page`, `rows`). */
export const MAX_VIEW_PAGE = 10_000;
/** Characters of a view option's text value (part 12). */
export const MAX_VIEW_OPTION_TEXT = 64;
/** Bytes of one attribute value, directive expression or interpolation's expression (decisions 4.4 part 2). */
export const MAX_VIEW_ATTR_BYTES = 4096;
/** Attributes and directives of one element, a `set` op's keys included. */
export const MAX_VIEW_ATTRS = 64;
/** Bytes of an explicit element id. */
export const MAX_VIEW_ID_BYTES = 63;
/** Steps of one patch target path. */
export const MAX_TARGET_STEPS = 8;
/** Patch files of one module, counted apart from `MAX_VIEWS`. */
export const MAX_VIEW_PATCHES = 512;
/** Ops of one patch file. */
export const MAX_PATCH_OPS = 256;
/** Nodes of a view with every patch of the module set applied. */
export const MAX_MERGED_VIEW_NODES = 50_000;
/** Depth of a view with every patch of the module set applied. */
export const MAX_MERGED_VIEW_DEPTH = 64;
