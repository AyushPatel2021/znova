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
