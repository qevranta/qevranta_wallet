//! Android-only bridge to the standalone `tor-embedded` static library.
//!
//! Declares the locked C ABI and adds the Rust-side safety the C surface
//! cannot: nul-terminated string handling, staged data-dir ordering, and a
//! single place that knows the symbol names.
//!
//! NO phase state lives here. The phase machine belongs to tor-embedded; this
//! module only forwards. Desktop keeps using crate::tor (external binary).

use std::ffi::{c_char, CStr, CString};
use std::sync::OnceLock;

static STAGED_DATADIR: OnceLock<String> = OnceLock::new();

extern "C" {
    fn tor_embedded_init() -> u8;
    fn tor_embedded_phase() -> *const c_char;
    fn tor_embedded_last_error() -> *const c_char;
    fn tor_embedded_stop();
    fn tor_embedded_set_datadir(path: *const c_char);
    fn tor_embedded_socks_port() -> u16;
}

fn take_cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Stage the data dir. Must be called before init(); the C side stores it in
/// a OnceLock and cannot repoint it later. path_provider's
/// getApplicationSupportDirectory() is the intended source.
pub fn set_datadir(path: &str) {
    let _ = STAGED_DATADIR.set(path.to_string());
}

fn push_datadir() {
    if let Some(d) = STAGED_DATADIR.get() {
        if let Ok(c) = CString::new(d.as_str()) {
            unsafe { tor_embedded_set_datadir(c.as_ptr()) };
        }
    }
}

/// 0 started, 1 already running, 2 failed — same contract as the C ABI, but
/// failures come back as Err with the C-side message.
pub fn init() -> Result<String, String> {
    push_datadir();
    match unsafe { tor_embedded_init() } {
        0 | 1 => Ok(phase()),
        _ => {
            let e = last_error();
            if e.is_empty() {
                Err("tor-embedded init failed".into())
            } else {
                Err(e)
            }
        }
    }
}

pub fn phase() -> String {
    take_cstr(unsafe { tor_embedded_phase() })
}

pub fn stop() -> String {
    unsafe { tor_embedded_stop() };
    phase()
}

pub fn last_error() -> String {
    take_cstr(unsafe { tor_embedded_last_error() })
}

/// 0 until the listener is bound. Non-zero only while phase == connected.
pub fn socks_port() -> u16 {
    unsafe { tor_embedded_socks_port() }
}