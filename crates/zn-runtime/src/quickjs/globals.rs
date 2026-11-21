//! The global environment of a QuickJS-ng instance: standard ES2023 objects minus everything that is
//! nondeterministic, asynchronous or engine-specific, plus our host set. The result must equal
//! [`crate::GLOBALS`] (checked by the conformance suite).

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::object::Property;
use rquickjs::{Ctx, Exception, Function, Object};

/// Globals QuickJS-ng installs that logic does not get: code from strings, async and job queues, shared
/// memory, GC-observable and newer-than-ES2023 objects, and engine-specific classes. Date and Performance
/// (wall clocks) are never added at all.
const REMOVED: &[&str] = &[
    "eval",
    "Promise",
    "queueMicrotask",
    "SharedArrayBuffer",
    "Atomics",
    "InternalError",
    "SuppressedError",
    "DisposableStack",
    "AsyncDisposableStack",
    "Iterator",
    "Float16Array",
    "escape",
    "unescape",
];

/// Per-call state the host functions read.
#[derive(Debug, Default)]
pub(super) struct HostState {
    /// The running call is an action (the only kind that may read through the host later).
    pub(super) action: Cell<bool>,
}

/// The CPU deadline the interrupt handler checks.
#[derive(Debug, Default)]
pub(super) struct Guard {
    deadline: Cell<Option<Instant>>,
    fired: Cell<bool>,
}

impl Guard {
    /// Starts a deadline `cpu` from now. Callers clamp `cpu` to `Limits::max_cpu`; a deadline past what
    /// `Instant` can hold fails closed (expires at once) instead of never.
    pub(super) fn arm(&self, cpu: Duration) {
        self.fired.set(false);
        let now = Instant::now();
        self.deadline.set(Some(now.checked_add(cpu).unwrap_or(now)));
    }

    /// Clears the deadline; true when it fired since [`Guard::arm`].
    pub(super) fn disarm(&self) -> bool {
        self.deadline.set(None);
        self.fired.replace(false)
    }

    /// Called by the engine every few thousand instructions: true interrupts the running code with an
    /// uncatchable error. Once expired, every later instruction until [`Guard::disarm`] is interrupted
    /// too, so no getter or trap the host touches afterwards can run on.
    pub(super) fn expired(&self) -> bool {
        let expired = self.deadline.get().is_some_and(|d| Instant::now() >= d);
        if expired {
            self.fired.set(true);
        }
        expired
    }
}

/// The intrinsics the host itself calls, taken before any module code runs, so a module that replaces
/// `Object.freeze` cannot hook the host.
pub(super) struct Hardening<'js> {
    freeze: Function<'js>,
    is_frozen: Function<'js>,
}

impl<'js> Hardening<'js> {
    /// Freezes the global object once the module is evaluated, so calls cannot leave globals behind for
    /// later calls (module-scope state and changes to prototypes remain the author's responsibility).
    ///
    /// # Errors
    /// The engine error, or a type error when the global object did not end up frozen.
    pub(super) fn freeze_global(&self, ctx: &Ctx<'js>) -> rquickjs::Result<()> {
        let global = ctx.globals();
        self.freeze.call::<_, Object>((global.clone(),))?;
        if self.is_frozen.call::<_, bool>((global,))? {
            Ok(())
        } else {
            Err(Exception::throw_type(
                ctx,
                "the global object could not be frozen",
            ))
        }
    }
}

/// Removes the globals logic must not see, installs the frozen `host` object, and captures the
/// intrinsics the host relies on later.
pub(super) fn install<'js>(
    ctx: &Ctx<'js>,
    state: &Rc<HostState>,
) -> rquickjs::Result<Hardening<'js>> {
    let globals = ctx.globals();
    let object_ctor: Object = globals.get("Object")?;
    let hardening = Hardening {
        freeze: object_ctor.get("freeze")?,
        is_frozen: object_ctor.get("isFrozen")?,
    };
    for name in REMOVED {
        globals.remove(*name)?;
    }
    let math: Object = globals.get("Math")?;
    math.remove("random")?;

    let host = Object::new(ctx.clone())?;
    host.set_prototype(None)?;
    let state = Rc::clone(state);
    let read = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> rquickjs::Result<()> {
        let message = if state.action.get() {
            "host.read is not available yet"
        } else {
            "host.read is available to actions only"
        };
        Err(Exception::throw_message(&ctx, message))
    })?;
    host.prop("read", Property::from(read).enumerable())?;
    hardening.freeze.call::<_, Object>((host.clone(),))?;
    globals.prop("host", Property::from(host))?;
    Ok(hardening)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_fires_only_after_the_deadline() {
        let guard = Guard::default();
        assert!(!guard.expired(), "no deadline, no interrupt");
        guard.arm(Duration::from_secs(3600));
        assert!(!guard.expired() && !guard.fired.get());
        guard.arm(Duration::ZERO);
        assert!(
            guard.expired() && guard.expired(),
            "stays expired until disarmed"
        );
        assert!(guard.disarm(), "disarm reports that it fired");
        assert!(!guard.disarm() && !guard.expired());
        guard.arm(Duration::MAX);
        assert!(guard.expired(), "an unrepresentable deadline fails closed");
    }
}
