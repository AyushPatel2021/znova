// Checks the reference data models share. Plain functions: model files import them, tests call them.

/** Most digits after the decimal point amounts and quantities are rounded to. */
export const MAX_DECIMALS = 6n;

/** `true` when `decimals` is from 0 to 6, else the message saying it is not. */
export function decimalsInRange(decimals: bigint | null): true | string {
  return decimals === null || (decimals >= 0n && decimals <= MAX_DECIMALS) ? true : `${decimals} decimals is outside 0 to ${MAX_DECIMALS}`;
}

// ── Logins in the form sign-in uses (SDK-12) ──

/**
 * Characters with the Unicode White_Space property, the set sign-in trims from both ends of a login
 * (`zn_auth::normalize_login`, Rust's `str::trim`). Spelled out rather than `String.prototype.trim`,
 * which also trims U+FEFF and keeps U+0085, so the two would disagree on those.
 */
const EDGE_SPACE = /^[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+|[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+$/gu;

/** A control character (general category Cc), which sign-in refuses anywhere in a login. */
const CONTROL = /\p{Cc}/u;

/**
 * A code point the engine's Unicode tables do not assign (Cn). Sign-in lower-cases with Rust's
 * tables, which may be a version newer: a character the engine does not know may lower-case there and
 * not here, so it is refused rather than guessed (`crates/zn-cli/tests/login_forms.rs` compares the
 * two over every scalar).
 */
const UNASSIGNED = /\p{Cn}/u;

/** `login` as sign-in looks it up: spaces trimmed from both ends, then lower case. */
export function signInForm(login: string): string {
  return login.replace(EDGE_SPACE, "").toLowerCase();
}

/**
 * `true` when `login` is stored in the form sign-in looks it up, else the message saying why not. A
 * login kept in that form makes the unique index on it case-insensitive for sign-in: two logins
 * differing only in case or surrounding spaces can never both be stored.
 */
export function loginInSignInForm(login: string | null): true | string {
  if (login === null) return true;
  if (CONTROL.test(login)) return "The login holds a control character";
  if (UNASSIGNED.test(login)) return "The login holds a character this version does not know yet";
  const form = signInForm(login);
  if (form === "") return "The login is empty";
  return form === login ? true : `Write the login as ${JSON.stringify(form)}: logins are lower case, without spaces at either end`;
}
