//! The logic bundle checks that run before anything is applied (`docs/decisions.md` section 2.2): the
//! bytes of `dist/logic.js` must hash to the manifest's `logic.sha256`, the bundle must compile and load
//! in `zn-runtime` (the build evaluated it in V8; the server runs QuickJS-ng), and the loaded module must
//! export every function the manifest lists. The compiled bytecode is kept for recomputing stored
//! computes, so the bundle is compiled once per run.

use std::fmt::Write as _;

use sha2::{Digest, Sha256};
use zn_engine::manifest::LOGIC_FILE;
use zn_runtime::{Bytecode, Limits, LogicEngine, LogicInstance, QuickJs, Source};

use crate::error::InstallError;
use crate::source::Module;

/// A bundle that passed every check.
#[derive(Debug, Clone)]
pub struct Checked {
    pub module: String,
    pub sha256: String,
    pub code: Bytecode,
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Checks `module`'s bundle; `None` when the manifest declares no logic. Blocking: loading runs the
/// bundle's top-level code under the runtime's default limits.
///
/// # Errors
/// `ZN-M072` (declared but not read), `ZN-M073` (hash), `ZN-M074` (compile or load), `ZN-M075` (exports).
pub fn check(module: &Module) -> Result<Option<Checked>, InstallError> {
    let Some(logic) = &module.manifest.logic else {
        return Ok(None);
    };
    let name = module.name().to_owned();
    let Some(text) = &module.bundle else {
        return Err(InstallError::BundleMissing {
            module: name,
            message: format!("{LOGIC_FILE} was not read"),
        });
    };
    let found = sha256_hex(text.as_bytes());
    if found != logic.sha256 {
        return Err(InstallError::BundleHash {
            module: name,
            expected: logic.sha256.clone(),
            found,
        });
    }
    let engine = QuickJs;
    let load = |e| InstallError::BundleLoad {
        module: name.clone(),
        error: e,
    };
    let code = engine
        .compile(&Source::new(LOGIC_FILE, text.as_str()))
        .map_err(load)?;
    let instance = engine
        .instantiate(&code, &Limits::default())
        .map_err(load)?;
    let exported = instance.exports();
    let missing: Vec<String> = logic
        .exports
        .iter()
        .filter(|f| !exported.contains(f))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(InstallError::BundleExports {
            module: name,
            missing,
        });
    }
    Ok(Some(Checked {
        module: name,
        sha256: found,
        code,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_digest() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
