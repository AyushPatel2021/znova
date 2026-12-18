//! The settings of stored secrets (CLAUDE.md rule 18; docs/decisions.md 7.6 "Limits" and "Key
//! file"), each a named environment variable with a documented default and range:
//!
//! - `ZN_KEY_FILE` (unset): the master key file; unset, no secret can be stored or used
//!   (`ZN-G840`) but the server still starts.
//! - `ZN_KEY_VERSION` (1, 1 to 2,147,483,647): the master key's version, bound into every wrapped
//!   data key and the key check value; rotation (a later slice) gives the new key the next one.
//! - `ZN_SECRET_MAX_BYTES` (8,192, 1 to 65,536): the largest value.
//! - `ZN_SECRET_ORIGINS` (16, 1 to 256): origins per secret.
//! - `ZN_SECRET_USES` (64, 1 to 1,024): uses per secret.
//! - `ZN_SECRET_NAME_BYTES` (128, 1 to 255): the longest name (the table holds 255).
//!
//! Out of range or not a number is `ZN-G856`. The number of secrets per tenant is not capped (data
//! is never capped; the list pages by name).

use std::path::PathBuf;

use crate::error::SecretError;

/// The largest name the table holds; `ZN_SECRET_NAME_BYTES` is at most this.
pub const NAME_BYTES_MAX: usize = 255;
/// The largest value `ZN_SECRET_MAX_BYTES` may allow; the table's check holds this plus the format.
pub const VALUE_BYTES_MAX: usize = 65_536;
/// The most origins `ZN_SECRET_ORIGINS` may allow.
pub const ORIGINS_MAX: usize = 256;
/// The most uses `ZN_SECRET_USES` may allow.
pub const USES_MAX: usize = 1024;
/// The longest origin or use the table holds (a host is at most 253 bytes).
pub const ITEM_BYTES_MAX: usize = 300;

/// What one secret may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `ZN_SECRET_MAX_BYTES`.
    pub value_bytes: usize,
    /// `ZN_SECRET_ORIGINS`.
    pub origins: usize,
    /// `ZN_SECRET_USES`.
    pub uses: usize,
    /// `ZN_SECRET_NAME_BYTES`.
    pub name_bytes: usize,
}

impl Limits {
    /// The documented defaults.
    pub const DEFAULT: Self = Self {
        value_bytes: 8192,
        origins: 16,
        uses: 64,
        name_bytes: 128,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A master key version: 1 to `i32::MAX`, so it fits every column and counter that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(u32);

impl Version {
    /// The first version.
    pub const FIRST: Self = Self(1);

    /// `n` when it is 1 to `i32::MAX`.
    #[must_use]
    pub fn new(n: u32) -> Option<Self> {
        (1..=i32::MAX.unsigned_abs())
            .contains(&n)
            .then_some(Self(n))
    }

    /// The number.
    #[must_use]
    pub fn get(self) -> u32 {
        self.0
    }
}

/// Every secrets setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// `ZN_KEY_FILE`.
    pub key_file: Option<PathBuf>,
    /// `ZN_KEY_VERSION`.
    pub key_version: Version,
    pub limits: Limits,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            key_file: None,
            key_version: Version::FIRST,
            limits: Limits::DEFAULT,
        }
    }
}

impl Settings {
    /// The settings `get` gives (an environment lookup); unset is the default.
    ///
    /// # Errors
    /// `ZN-G856` naming the setting out of range, not a number, or an empty or relative key file.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, SecretError> {
        let key_file = match get("ZN_KEY_FILE") {
            None => None,
            Some(p) if p.trim().is_empty() => {
                return Err(setting(
                    "ZN_KEY_FILE",
                    "is empty; unset it or name the key file",
                ));
            }
            Some(p) => {
                let path = PathBuf::from(p);
                if !path.is_absolute() {
                    return Err(setting("ZN_KEY_FILE", "must be an absolute path"));
                }
                Some(path)
            }
        };
        let version = number(
            &get,
            "ZN_KEY_VERSION",
            1,
            1,
            i32::MAX.unsigned_abs() as usize,
        )?;
        let key_version = u32::try_from(version)
            .ok()
            .and_then(Version::new)
            .ok_or_else(|| setting("ZN_KEY_VERSION", "is out of range"))?;
        let d = Limits::DEFAULT;
        Ok(Self {
            key_file,
            key_version,
            limits: Limits {
                value_bytes: number(
                    &get,
                    "ZN_SECRET_MAX_BYTES",
                    d.value_bytes,
                    1,
                    VALUE_BYTES_MAX,
                )?,
                origins: number(&get, "ZN_SECRET_ORIGINS", d.origins, 1, ORIGINS_MAX)?,
                uses: number(&get, "ZN_SECRET_USES", d.uses, 1, USES_MAX)?,
                name_bytes: number(
                    &get,
                    "ZN_SECRET_NAME_BYTES",
                    d.name_bytes,
                    1,
                    NAME_BYTES_MAX,
                )?,
            },
        })
    }
}

fn setting(var: &'static str, reason: &str) -> SecretError {
    SecretError::Setting {
        var,
        reason: reason.to_owned(),
    }
}

/// `var` as a whole number from `min` to `max`, `default` when unset.
fn number(
    get: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, SecretError> {
    let Some(text) = get(var) else {
        return Ok(default);
    };
    let range = || SecretError::Setting {
        var,
        reason: format!("must be a whole number from {min} to {max}; got {text:?}"),
    };
    let n: usize = text.trim().parse().map_err(|_| range())?;
    if (min..=max).contains(&n) {
        Ok(n)
    } else {
        Err(range())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn read(vars: &[(&str, &str)]) -> Result<Settings, SecretError> {
        let map: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Settings::from_vars(|k| map.get(k).cloned())
    }

    #[test]
    fn unset_is_the_documented_default() -> Result<(), SecretError> {
        let s = read(&[])?;
        assert_eq!(s, Settings::default());
        assert_eq!(s.key_file, None);
        assert_eq!(s.key_version.get(), 1);
        assert_eq!(
            s.limits,
            Limits {
                value_bytes: 8192,
                origins: 16,
                uses: 64,
                name_bytes: 128,
            }
        );
        assert_eq!(Limits::default(), Limits::DEFAULT);
        Ok(())
    }

    #[test]
    fn every_setting_is_read_at_its_bounds_and_refused_past_them() -> Result<(), SecretError> {
        let at = [
            ("ZN_KEY_VERSION", "1", "2147483647", "0", "2147483648"),
            ("ZN_SECRET_MAX_BYTES", "1", "65536", "0", "65537"),
            ("ZN_SECRET_ORIGINS", "1", "256", "0", "257"),
            ("ZN_SECRET_USES", "1", "1024", "0", "1025"),
            ("ZN_SECRET_NAME_BYTES", "1", "255", "0", "256"),
        ];
        for (var, low, high, under, over) in at {
            read(&[(var, low)])?;
            read(&[(var, high)])?;
            for bad in [under, over, "x", "-1", ""] {
                match read(&[(var, bad)]) {
                    Err(SecretError::Setting { var: v, .. }) => assert_eq!(v, var),
                    other => panic!("{var}={bad:?} gave {other:?}"),
                }
            }
        }
        let s = read(&[
            ("ZN_KEY_FILE", "/run/secrets/znova.key"),
            ("ZN_KEY_VERSION", "3"),
            ("ZN_SECRET_MAX_BYTES", "100"),
        ])?;
        assert_eq!(s.key_file, Some(PathBuf::from("/run/secrets/znova.key")));
        assert_eq!(s.key_version, Version::new(3).ok_or(SecretError::Crypto)?);
        assert_eq!(s.limits.value_bytes, 100);
        Ok(())
    }

    #[test]
    fn the_key_file_is_an_absolute_path() {
        for bad in ["", "  ", "znova.key", "./znova.key"] {
            match read(&[("ZN_KEY_FILE", bad)]) {
                Err(e) => assert_eq!(e.code(), "ZN-G856", "{bad:?}"),
                Ok(s) => panic!("{bad:?} gave {s:?}"),
            }
        }
    }

    #[test]
    fn versions_are_positive_and_fit_an_int4() {
        assert_eq!(Version::new(0), None);
        assert_eq!(Version::new(1), Some(Version::FIRST));
        assert!(Version::new(2_147_483_647).is_some());
        assert_eq!(Version::new(2_147_483_648), None);
    }
}
