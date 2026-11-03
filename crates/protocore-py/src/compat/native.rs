// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native classes of the extension that implement a port, and how a port
//! made of one routes each method.
//!
//! An area that builds a native class implementing a port registers it from
//! its own `register()`:
//!
//! ```ignore
//! static CLASS: NativeClass = NativeClass {
//!     protocol: "protocore.contracts.prompts.IPromptTemplateProvider",
//!     class: |py| py.get_type::<PyMyProvider>(),
//!     methods: PROMPT_METHODS,
//!     native: |obj| {
//!         let this = obj.cast::<PyMyProvider>().ok()?;
//!         let port: Arc<dyn PromptTemplateProvider> = this.get().inner.clone();
//!         Some(Box::new(port))
//!     },
//!     watch: |_obj| None,
//! };
//! compat::native::register_native(&CLASS);
//! ```
//!
//! `native` hands out the instance's implementation boxed as
//! `Box<Arc<dyn Port>>` - exactly that type, or the instance is taken for a
//! host object. `methods` is the port's method list of this module (the
//! partial adapter numbers them in that order). `watch` returns the
//! instance's [`OverrideWatch`] when the class lets instances take
//! attributes (`#[pyclass(dict)]`): its `__setattr__`/`__delattr__` call
//! [`OverrideWatch::touched`], and a monkeypatch of a method on the instance
//! made after it became a port is then seen at the next call. A frozen class
//! without a `__dict__` returns `None`; a Python subclass still gets its
//! overrides read when it becomes a port.
//!
//! A method counts as overridden when `type(obj).m is not Native.m`, or when
//! `m` is in `obj.__dict__`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use protocore::exec::lock::{Level, LevelLock};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyType};

/// Calls a native or partial port sent to its native implementation, and to
/// the host.
pub(crate) static PARTIAL_NATIVE_CALLS: AtomicU64 = AtomicU64::new(0);
pub(crate) static PARTIAL_HOST_CALLS: AtomicU64 = AtomicU64::new(0);
/// Ports made, by lane.
pub(crate) static MADE_NATIVE: AtomicU64 = AtomicU64::new(0);
pub(crate) static MADE_PARTIAL: AtomicU64 = AtomicU64::new(0);
pub(crate) static MADE_COMPAT: AtomicU64 = AtomicU64::new(0);

/// The lane a port took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lane {
    Native,
    Partial,
    Compat,
}

impl Lane {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Lane::Native => "native",
            Lane::Partial => "partial",
            Lane::Compat => "compat",
        }
    }
}

/// A counter of attribute changes on one native instance: bumped by its
/// `__setattr__`/`__delattr__`, read without the GIL by its ports.
#[derive(Debug, Default)]
pub(crate) struct OverrideWatch(AtomicU64);

impl OverrideWatch {
    /// An attribute of the instance changed.
    pub(crate) fn touched(&self) {
        self.0.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// A native class of the extension that implements a port.
pub(crate) struct NativeClass {
    /// The Protocol of the pin the class implements (`ITodoStorage`, ...).
    pub(crate) protocol: &'static str,
    pub(crate) class: fn(Python<'_>) -> Bound<'_, PyType>,
    /// The port's methods, in the order the partial adapter numbers them.
    pub(crate) methods: &'static [&'static str],
    /// The instance's native implementation, boxed as `Arc<dyn Port>`.
    pub(crate) native: fn(&Bound<'_, PyAny>) -> Option<Box<dyn std::any::Any + Send + Sync>>,
    /// The instance's attribute watch, when it can take attributes.
    pub(crate) watch: fn(&Bound<'_, PyAny>) -> Option<Arc<OverrideWatch>>,
}

static NATIVE: LevelLock<Vec<&'static NativeClass>> = LevelLock::new(Level::Cell, Vec::new());

/// Register a native class as an implementation of its port.
pub(crate) fn register_native(class: &'static NativeClass) {
    NATIVE.with(|all| all.push(class));
}

fn native_class_of(obj: &Bound<'_, PyAny>, protocol: &str) -> Option<&'static NativeClass> {
    let candidates: Vec<&'static NativeClass> = NATIVE.with(|all| {
        all.iter()
            .copied()
            .filter(|c| c.protocol == protocol)
            .collect()
    });
    let py = obj.py();
    candidates
        .into_iter()
        .find(|c| obj.is_instance(&(c.class)(py)).unwrap_or(false))
}

/// Whether `entry` is `Native.name` bound to `obj`.
fn is_own_native_method(
    obj: &Bound<'_, PyAny>,
    native: &Bound<'_, PyType>,
    name: &str,
    entry: &Bound<'_, PyAny>,
) -> bool {
    let Ok(descriptor) = native.getattr(name) else {
        return false;
    };
    let Ok(bound) = descriptor.call_method1("__get__", (obj, obj.get_type())) else {
        return false;
    };
    bound.eq(entry).unwrap_or(false)
}

/// Which of `class.methods` `obj` overrides, as a bit mask.
pub(crate) fn overrides(obj: &Bound<'_, PyAny>, class: &NativeClass) -> u64 {
    let py = obj.py();
    let native = (class.class)(py);
    let own = obj.get_type();
    let dict = obj
        .getattr("__dict__")
        .ok()
        .and_then(|d| d.cast_into::<PyDict>().ok());
    let mut mask = 0u64;
    for (i, name) in class.methods.iter().enumerate() {
        // An entry that is the instance's own native method bound to it (what
        // `monkeypatch.undo()` puts back on an instance) overrides nothing.
        let in_dict = dict
            .as_ref()
            .and_then(|d| d.get_item(*name).ok().flatten())
            .is_some_and(|entry| !is_own_native_method(obj, &native, name, &entry));
        let replaced = match (own.getattr(*name), native.getattr(*name)) {
            (Ok(a), Ok(b)) => !a.is(&b),
            _ => true,
        };
        if in_dict || replaced {
            mask |= 1 << i;
        }
    }
    mask
}

/// The routing of a native or partial port: which methods go to the host.
pub(crate) struct Router {
    class: &'static NativeClass,
    obj: Arc<Py<PyAny>>,
    watch: Option<Arc<OverrideWatch>>,
    /// `(epoch the mask was read at, mask)`.
    state: LevelLock<(u64, u64)>,
}

impl Router {
    fn new(obj: &Bound<'_, PyAny>, class: &'static NativeClass) -> (Self, u64) {
        let watch = (class.watch)(obj);
        let epoch = watch.as_ref().map_or(0, |w| w.epoch());
        let mask = overrides(obj, class);
        (
            Self {
                class,
                obj: Arc::new(obj.clone().unbind()),
                watch,
                state: LevelLock::new(Level::Cell, (epoch, mask)),
            },
            mask,
        )
    }

    /// Whether method `index` of the class goes to the host now.
    pub(crate) fn overridden(&self, index: usize) -> bool {
        let (seen, mask) = self.state.with(|s| *s);
        let mask = match &self.watch {
            Some(watch) if watch.epoch() != seen => {
                let epoch = watch.epoch();
                let obj = self.obj.clone();
                let class = self.class;
                let fresh = crate::rt::gil::py_try_enter(|py| overrides(obj.bind(py), class))
                    .unwrap_or(mask);
                self.state.with(|s| *s = (epoch, fresh));
                fresh
            }
            _ => mask,
        };
        let host = mask & (1 << index) != 0;
        if host {
            PARTIAL_HOST_CALLS.fetch_add(1, Ordering::Relaxed);
        } else {
            PARTIAL_NATIVE_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        host
    }
}

/// A native or partial port: the native implementation, the host adapter
/// for the overridden methods, and the routing.
pub(crate) struct Routed<P: ?Sized, H> {
    pub(crate) native: Arc<P>,
    pub(crate) host: H,
    pub(crate) router: Router,
}

impl<P: ?Sized, H> Routed<P, H> {
    /// The implementation method `index` goes to.
    pub(crate) fn pick(&self, index: usize) -> Pick<'_, P, H> {
        if self.router.overridden(index) {
            Pick::Host(&self.host)
        } else {
            Pick::Native(&*self.native)
        }
    }
}

pub(crate) enum Pick<'a, P: ?Sized, H> {
    Native(&'a P),
    Host(&'a H),
}

/// Classify `obj` for a port that has native classes.
pub(crate) fn routed<P: ?Sized + 'static, H>(
    obj: &Bound<'_, PyAny>,
    protocol: &'static str,
    host: impl FnOnce(&Bound<'_, PyAny>) -> H,
) -> Option<(Routed<P, H>, Lane)> {
    let class = native_class_of(obj, protocol)?;
    let native = (class.native)(obj)?.downcast::<Arc<P>>().ok()?;
    let (router, mask) = Router::new(obj, class);
    let lane = if mask == 0 {
        Lane::Native
    } else {
        Lane::Partial
    };
    match lane {
        Lane::Native => MADE_NATIVE.fetch_add(1, Ordering::Relaxed),
        _ => MADE_PARTIAL.fetch_add(1, Ordering::Relaxed),
    };
    Some((
        Routed {
            native: *native,
            host: host(obj),
            router,
        },
        lane,
    ))
}

/// The methods of `IPromptTemplateProvider` a partial adapter routes: the
/// `methods` of the native prompt provider's [`NativeClass`].
#[allow(dead_code, reason = "the native prompt provider registers with it")]
pub(crate) const PROMPT_METHODS: &[&str] = &["render"];

/// `ILLMProvider` and the two capabilities a provider may add: `stream_with_tools`,
/// `complete_structured`, `complete_text`, `count_tokens` (the Protocol's own
/// methods), then `IRequestTokenCounter.count_request_tokens` and
/// `IVisionCapability.vision_support`.
pub(crate) const LLM_METHODS: &[&str] = &[
    "stream_with_tools",
    "complete_structured",
    "complete_text",
    "count_tokens",
    "count_request_tokens",
    "vision_support",
];

/// `McpTransport`: `open`, `send`, `receive`, `negotiated`, `close`.
pub(crate) const MCP_METHODS: &[&str] = &["open", "send", "receive", "negotiated", "close"];
