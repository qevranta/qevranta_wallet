//! Bridge to the standalone `tor-embedded` static library.
//!
//! Declares the locked C ABI and adds the Rust-side safety the C surface
//! cannot: nul-terminated string handling, staged data-dir ordering, and a
//! single place that knows the symbol names.
//!
//! NO phase state lives here. The phase machine belongs to tor-embedded; this
//! module only forwards. Every platform uses the embedded client; the
//! external arti.exe binary is gone.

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
    fn tor_embedded_socks_user() -> *const c_char;
    fn tor_embedded_socks_pass() -> *const c_char;
}

fn take_cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Stages the data dir. A second, different path is an error, not a silent
/// no-op: the C side stores it once, so a mismatch would silently point the
/// client at the wrong directory. Must run before the first init.
pub fn set_datadir(path: &str) -> Result<(), String> {
    match STAGED_DATADIR.get() {
        Some(existing) if existing.as_str() != path => Err(format!(
            "data dir already set to {existing}; restart the app to change it"
        )),
        Some(_) => Ok(()),
        None => {
            let _ = STAGED_DATADIR.set(path.to_string());
            Ok(())
        }
    }
}

fn push_datadir() -> Result<(), String> {
    if let Some(d) = STAGED_DATADIR.get() {
        let c = CString::new(d.as_str())
            .map_err(|_| "data dir path contains a nul byte".to_string())?;
        unsafe { tor_embedded_set_datadir(c.as_ptr()) };
    }
    Ok(())
}

/// 0 started, 1 already running, 2 failed -- same contract as the C ABI, but
/// failures come back as Err with the C-side message.
pub fn init() -> Result<String, String> {
    push_datadir()?;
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

/// The per-session SOCKS5 username/password. Empty until the first init
/// rotates them; the listener refuses every request without the pair.
pub fn socks_creds() -> (String, String) {
    let user = take_cstr(unsafe { tor_embedded_socks_user() });
    let pass = take_cstr(unsafe { tor_embedded_socks_pass() });
    (user, pass)
}

/// Fails with the real reason unless Tor is connected. The phase string must
/// match exactly what tor-embedded returns.
///
/// CROSS-CRATE CONTRACT: the strings checked here and on the Dart side
/// ("connected", "stopped", prefixes of "failed") are produced by
/// tor_embedded_phase() in tor-embedded/src/lib.rs -- a SEPARATE crate with its
/// own lockfile. There is no shared constant: renaming a phase string on
/// either side silently breaks the killswitch. Touch one, touch both.
pub fn require_connected() -> Result<(), String> {
    let p = phase();
    if p == "connected" {
        Ok(())
    } else {
        Err(format!("Tor is not connected yet (phase: {p})"))
    }
}