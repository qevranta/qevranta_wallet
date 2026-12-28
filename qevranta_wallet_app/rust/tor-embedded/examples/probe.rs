#![allow(unused_unsafe)]
//! Host smoke test: init, poll the phase string, stop.
//! v6: reports phase transitions, installs a panic hook so a panic anywhere
//! in the process reaches the log, and honours TOR_PROBE_SECS.

use std::ffi::CStr;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

fn phase() -> String {
    let p = unsafe { tor_embedded::tor_embedded_phase() };
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn last_error() -> String {
    let p = unsafe { tor_embedded::tor_embedded_last_error() };
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        eprintln!("PANIC: {info}");
    }));

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(
            "tor_dirmgr=debug,tor_dirclient=debug,tor_chanmgr=debug,tor_circmgr=debug,tor_proto=debug,arti_client=debug,info",
        )
    });
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let secs: u64 = std::env::var("TOR_PROBE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(360);
    let max_iters = secs / 2;

    println!("initial phase: {}", phase());
    let r = unsafe { tor_embedded::tor_embedded_init() };
    println!("init returned {r}");
    if r != 0 {
        println!("last error: {}", last_error());
        std::process::exit(1);
    }

    let mut last = String::new();
    for i in 0..max_iters {
        std::thread::sleep(Duration::from_secs(2));
        let s = phase();
        if s != last {
            println!("[{:>4}s] phase -> {}", (i + 1) * 2, s);
            last = s.clone();
        }
        if s == "connected" {
            break;
        }
        if s == "failed" {
            println!("last error: {}", last_error());
            break;
        }
    }

    unsafe { tor_embedded::tor_embedded_stop() };
    std::thread::sleep(Duration::from_millis(500));
    println!("after stop: {}", phase());
}