//! The logic runtime of a serving process: each installed module's bundle compiled once, and a pool
//! of engine threads that loads it per (tenant, module) on first use (docs/decisions.md 2.1, 2.2).
//!
//! A bundle is compiled at start under the name `<module>/dist/logic.js`; a tenant's runtime is
//! installed from that bytecode the first time the tenant calls into the module (a trial load on the
//! blocking pool, never on the async reactor). Every error's frames are mapped back to the module's
//! sources through `logic.files` before anyone sees them.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::oneshot;
use zn_engine::manifest::LOGIC_FILE;
use zn_engine::registry::Registry;
use zn_runtime::{
    Bytecode, Call, LogicCode, LogicEngine, LogicError, ModuleKey, Output, Pool, PoolConfig,
    QuickJs, Source, SourceMap,
};

use crate::error::LogicFault;

struct Bundle {
    /// The bundle's SHA-256 from the manifest: a new one reloads the runtimes.
    version: String,
    code: Bytecode,
    map: SourceMap,
}

/// Compiled bundles and the engine threads that run them. Share it behind an [`Arc`].
pub struct Runtime {
    /// `None` only for [`Runtime::empty`], which has no bundles either.
    pool: Option<Pool<QuickJs>>,
    bundles: HashMap<String, Bundle>,
}

fn fault(module: &str, function: &str, error: LogicError) -> LogicFault {
    LogicFault::Logic {
        module: module.to_owned(),
        function: function.to_owned(),
        error,
    }
}

impl Runtime {
    /// Compiles the bundle of every module of `registry` that has logic, from `bundles` (module name
    /// to the bundle text the install step checked against `logic.sha256`). Blocking: compiling runs
    /// the parser, so call it at start, off the async reactor.
    ///
    /// # Errors
    /// `logic.input` for an invalid pool config; `logic.not_found` when a module with logic has no
    /// bundle text; `logic.load` when one does not compile.
    pub fn new(
        config: PoolConfig,
        registry: &Registry,
        bundles: &HashMap<String, String>,
    ) -> Result<Self, LogicFault> {
        let pool = Pool::new(QuickJs, config).map_err(|e| fault("", "", e))?;
        let mut compiled = HashMap::new();
        for module in registry.modules() {
            let Some(logic) = &module.logic else {
                continue;
            };
            let Some(text) = bundles.get(&module.name) else {
                return Err(fault(
                    &module.name,
                    "",
                    LogicError::new(LogicCode::NotFound, "the module's bundle is not loaded"),
                ));
            };
            let file = format!("{}/{LOGIC_FILE}", module.name);
            let map = SourceMap::new(
                file.clone(),
                text,
                logic.files.iter().map(|f| (f.path.as_str(), f.line)),
            );
            let code = QuickJs
                .compile(&Source::new(file, text.clone()))
                .map_err(|e| fault(&module.name, "", map.error(e)))?;
            compiled.insert(
                module.name.clone(),
                Bundle {
                    version: logic.sha256.clone(),
                    code,
                    map,
                },
            );
        }
        Ok(Self {
            pool: Some(pool),
            bundles: compiled,
        })
    }

    /// A runtime with no logic at all: every call answers `logic.not_found`. For an installation
    /// without bundles, and for tests of paths that run no logic.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            pool: None,
            bundles: HashMap::new(),
        }
    }

    /// Whether `module` has logic in this process.
    #[must_use]
    pub fn has(&self, module: &str) -> bool {
        self.bundles.contains_key(module)
    }

    /// Runs `call` in `module`'s bundle for `tenant`, loading the tenant's runtime first if needed.
    ///
    /// # Errors
    /// The call's [`LogicError`] (frames mapped to the sources), `logic.not_found` for a module
    /// without logic, `logic.unavailable` when the engine threads are busy or gone.
    pub async fn call(
        self: &Arc<Self>,
        tenant: i64,
        module: &str,
        call: Call,
    ) -> Result<Output, LogicFault> {
        let function = call.function.clone();
        let (Some(bundle), Some(pool)) = (self.bundles.get(module), &self.pool) else {
            return Err(fault(
                module,
                &function,
                LogicError::new(LogicCode::NotFound, "the module has no logic"),
            ));
        };
        let key = ModuleKey::new(tenant, module);
        let installed = pool
            .version(&key)
            .map_err(|e| fault(module, &function, e))?;
        if installed.as_deref() != Some(bundle.version.as_str()) {
            let this = Arc::clone(self);
            let (key, name) = (key.clone(), module.to_owned());
            let loaded = tokio::task::spawn_blocking(move || {
                let (Some(b), Some(pool)) = (this.bundles.get(&name), &this.pool) else {
                    return Err(LogicError::new(
                        LogicCode::NotFound,
                        "the module has no logic",
                    ));
                };
                pool.install_bytecode(key, &b.version, b.code.clone())
            })
            .await
            .map_err(|e| {
                LogicError::new(LogicCode::Unavailable, format!("loading the module: {e}"))
            })
            .and_then(|r| r);
            loaded.map_err(|e| fault(module, &function, bundle.map.error(e)))?;
        }
        let (tx, rx) = oneshot::channel();
        pool.submit(key, call, move |result| {
            // The receiver below waits; a failed send means the request was dropped meanwhile.
            let _ = tx.send(result);
        });
        let result = rx.await.unwrap_or_else(|_| {
            Err(LogicError::new(
                LogicCode::Unavailable,
                "the engine thread dropped the call",
            ))
        });
        result.map_err(|e| fault(module, &function, bundle.map.error(e)))
    }
}
