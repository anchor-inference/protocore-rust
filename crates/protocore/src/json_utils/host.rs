// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the interpreter decides for the parsers.
//!
//! A few answers of `json.loads` and `ast.literal_eval` depend on the
//! running interpreter rather than on the text: its version (CPython 3.13
//! names a trailing comma in `json.loads`' message, 3.14 rewords the
//! invalid-escape `SyntaxWarning` and subtracts a complex number from a real
//! one without an imaginary part), the integer digit limit
//! (`sys.set_int_max_str_digits`), whether a `SyntaxWarning` is an error
//! under the warning filters, the Unicode name database behind `\N{...}`,
//! and NFKC normalisation of identifiers. Native code answers them with
//! CPython's defaults; the binding installs a [`PythonHost`] for the
//! duration of a call from Python ([`with_host`]), so a parse called from
//! Python answers what that interpreter would.

use std::cell::Cell;

/// The minor version of CPython 3 answered for when no host says and
/// [`set_default_python_minor`] was not called: 3.14, the interpreter the
/// gate runs the reference on. A Rust host without Python gets its answers.
pub const DEFAULT_PYTHON_MINOR: u32 = 14;

static DEFAULT_MINOR: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(DEFAULT_PYTHON_MINOR);

/// The version answered for on a thread with no host installed (a native
/// turn on a worker of the runtime): what [`set_default_python_minor`] set
/// last, else [`DEFAULT_PYTHON_MINOR`].
pub fn default_python_minor() -> u32 {
    DEFAULT_MINOR.load(std::sync::atomic::Ordering::Relaxed)
}

/// Answer as CPython `3.<minor>` where no host is installed. The Python
/// binding sets it once, from `sys.version_info`, when it is imported.
pub fn set_default_python_minor(minor: u32) {
    DEFAULT_MINOR.store(minor, std::sync::atomic::Ordering::Relaxed);
}

/// `sys.get_int_max_str_digits()` of an interpreter started without
/// `-X int_max_str_digits` or `PYTHONINTMAXSTRDIGITS`.
pub const DEFAULT_INT_MAX_STR_DIGITS: usize = 4300;

/// CPython applies the digit limit only to numbers longer than this
/// (`_PY_LONG_MAX_STR_DIGITS_THRESHOLD`), so shorter ones never ask.
pub const INT_MAX_STR_DIGITS_THRESHOLD: usize = 640;

/// The interpreter-dependent answers of the parsers.
pub trait PythonHost {
    /// `sys.version_info.minor` (the major version is 3).
    fn python_minor(&self) -> u32 {
        default_python_minor()
    }

    /// `sys.get_int_max_str_digits()`; 0 means no limit.
    fn int_max_str_digits(&self) -> usize {
        DEFAULT_INT_MAX_STR_DIGITS
    }

    /// The compiler emits `SyntaxWarning(message)` at `lineno`; `false`
    /// when the warning filters turn it into an error.
    fn syntax_warning(&self, message: &str, lineno: usize) -> bool {
        let _ = (message, lineno);
        true
    }

    /// The code point `\N{name}` names, `None` for an unknown name.
    fn unicode_name(&self, name: &str) -> Option<u32> {
        let _ = name;
        None
    }

    /// The NFKC form of a non-ASCII identifier, `None` when `name` is not
    /// an identifier (or cannot be decided).
    fn identifier(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }
}

/// CPython's defaults: no names, no non-ASCII identifiers.
struct DefaultHost;

impl PythonHost for DefaultHost {
    fn python_minor(&self) -> u32 {
        default_python_minor()
    }
}

static DEFAULT_HOST: DefaultHost = DefaultHost;

thread_local! {
    static CURRENT: Cell<Option<&'static dyn PythonHost>> = const { Cell::new(None) };
}

/// Restores the host that was current before [`with_host`].
struct Restore(Option<&'static dyn PythonHost>);

impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.with(|current| current.set(self.0));
    }
}

/// Run `f` with `host` answering for the parsers on this thread.
pub fn with_host<R>(host: &'static dyn PythonHost, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT.with(|current| current.replace(Some(host)));
    let _restore = Restore(previous);
    f()
}

/// The host answering on this thread.
pub(crate) fn current() -> &'static dyn PythonHost {
    CURRENT.with(Cell::get).unwrap_or(&DEFAULT_HOST)
}

/// The digit limit for a number of `digits` digits: `Some(limit)` when it
/// is exceeded.
pub(crate) fn digit_limit_exceeded(digits: usize) -> Option<usize> {
    if digits <= INT_MAX_STR_DIGITS_THRESHOLD {
        return None;
    }
    let limit = current().int_max_str_digits();
    (limit > 0 && digits > limit).then_some(limit)
}

/// Whether the interpreter answered for is CPython 3.`minor` or later.
pub(crate) fn python_at_least(minor: u32) -> bool {
    current().python_minor() >= minor
}
