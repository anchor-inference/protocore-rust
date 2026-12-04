// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Functions of the running interpreter outside the stable ABI, looked up by
//! name: the wheel is built against `abi3`, so it cannot link to them, and
//! an interpreter that lacks one leaves the feature that needs it off.
//!
//! On Windows the extension is linked to `python3.dll`, which forwards the
//! stable ABI alone, so the lookup asks the versioned DLL (`python313.dll`)
//! that the process has loaded. Before this lookup existed there, every
//! watcher was off on Windows: no record a logger wrote reached `logging`
//! (the mirror of its cache never learned that a level is on).

use std::ffi::{CStr, c_void};

/// The address of the interpreter's exported function `name`, or `None`
/// when this interpreter does not export it.
#[cfg(unix)]
pub(crate) fn interpreter_symbol(name: &CStr) -> Option<*mut c_void> {
    // SAFETY: `dlsym` is given the pseudo-handle of the global symbol scope
    // and a NUL-terminated name; it only looks the name up.
    let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!address.is_null()).then_some(address)
}

#[cfg(windows)]
pub(crate) fn interpreter_symbol(name: &CStr) -> Option<*mut c_void> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
    }
    // SAFETY: `Py_GetVersion` returns a static NUL-terminated string and may
    // be called at any time.
    let version = unsafe { CStr::from_ptr(pyo3::ffi::Py_GetVersion()) }
        .to_str()
        .ok()?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    let (major, minor) = (parts.next()?, parts.next()?);
    let module: Vec<u16> = format!("python{major}{minor}.dll")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: the name is NUL-terminated UTF-16; `GetModuleHandleW` only
    // finds a module the process has already loaded and takes no reference,
    // and the interpreter's DLL stays loaded as long as the process runs.
    let handle = unsafe { GetModuleHandleW(module.as_ptr()) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: a live module handle and a NUL-terminated name.
    let address = unsafe { GetProcAddress(handle, name.as_ptr()) };
    (!address.is_null()).then_some(address)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn interpreter_symbol(_name: &CStr) -> Option<*mut c_void> {
    None
}
