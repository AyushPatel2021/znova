// Where an opened screen appears (decisions 4.5): the target names an action declares (`target` in a
// `model()` or `extend()` action), mirrored from zn-engine's table (`crates/zn-engine/src/targets.rs`
// `TARGETS`), which is the contract; a zn-engine test reads `TARGET_NAMES` below and fails when the
// two lists differ. No imports, so the client can read the same file.

/**
 * Every target, in the decisions' order. `current`: in the screen in front, adding a crumb. `new`: a
 * dialog over the screen. `main`: a new root, replacing the crumb trail. `pane`: a docked pane beside
 * the main one. `fullscreen`: the screen alone, the shell stepped away. `inline`: inside the calling view.
 */
export const TARGET_NAMES = Object.freeze(["current", "new", "main", "pane", "fullscreen", "inline"] as const);

/** One target name. */
export type Target = (typeof TARGET_NAMES)[number];

/** What a declaration that names no target means (owner, 2026-12-29). */
export const DEFAULT_TARGET: Target = "current";

/** Whether `name` is a target, matched exactly (`"Current"` is none). */
export function isTarget(name: unknown): name is Target {
  return typeof name === "string" && (TARGET_NAMES as readonly string[]).includes(name);
}
