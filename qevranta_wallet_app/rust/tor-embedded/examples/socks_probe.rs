#![allow(unused_unsafe)]
//! End-to-end SOCKS5 smoke test.
//!   1) boot tor-embedded, wait for "connected"
//!   2) read the real SOCKS port over the ABI
//!   3) SOCKS5 CONNECT to SOCKS_TARGET
//!   4) GET / (default) or POST a JSON-RPC body when SOCKS_RPC=1
//!
//! Clearnet: $env:SOCKS_TARGET='example.com:80'
//! Onion:    $env:SOCKS_TARGET='<56-base32-chars>.onion:9090'
//! RPC:      $env:SOCKS_RPC='getblockchaininfo'

use std::ffi::CStr;
use std::io::{Read, Write};
use std::net::TcpStream;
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

fn parse_target(raw: &str) -> Result<(String, u16), String> {
    let mut s = raw.trim();
    for scheme in ["http://", "https://", "socks5://", "socks5h://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest;
        }
    }
    let s = s.split('/').next().unwrap_or(s);

    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().map_err(|_| format!("bad port '{p}'"))?,
        ),
        None => (s.to_string(), 80u16),
    };

    if host.is_empty() {
        return Err("empty host".into());
    }
    if host.contains("://") {
        return Err(format!("scheme survived parsing in host '{host}'"));
    }
    if host.ends_with(".onion.onion") {
        return Err(format!("host '{host}' has a doubled .onion suffix"));
    }
    if let Some(label) = host.strip_suffix(".onion") {
        if label.len() != 56 {
            println!(
                "WARNING: onion label is {} chars, expected 56 for a v3 address",
                label.len()
            );
        }
    }
    Ok((host, port))
}

fn main() {
    std::panic::set_hook(Box::new(|info| eprintln!("PANIC: {info}")));
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let raw = std::env::var("SOCKS_TARGET").unwrap_or_else(|_| "example.com:80".into());
    let (thost, tport) = match parse_target(&raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("SOCKS_TARGET '{raw}' rejected: {e}");
            std::process::exit(2);
        }
    };
    let method = std::env::var("SOCKS_RPC").ok();
    println!("raw target : {raw}");
    println!("parsed host: {thost}");
    println!("parsed port: {tport}");
    match method.as_deref() {
        Some(m) => println!("rpc method : {m}"),
        None => println!("rpc method : (none, plain GET)"),
    }

    let r = unsafe { tor_embedded::tor_embedded_init() };
    println!("init returned {r}");
    if r != 0 {
        println!("last error: {}", last_error());
        std::process::exit(1);
    }

    let mut ready = false;
    for _ in 0..300 {
        std::thread::sleep(Duration::from_secs(1));
        let s = phase();
        if s == "connected" {
            ready = true;
            break;
        }
        if s == "failed" {
            println!("last error: {}", last_error());
            break;
        }
    }
    if !ready {
        println!("tor never reached connected");
        unsafe { tor_embedded::tor_embedded_stop() };
        std::process::exit(1);
    }

    let port = unsafe { tor_embedded::tor_embedded_socks_port() };
    println!("socks port = {port}");
    if port == 0 {
        println!("socks listener not bound");
        unsafe { tor_embedded::tor_embedded_stop() };
        std::process::exit(1);
    }

    if let Err(e) = run_socks(&thost, tport, port, method.as_deref()) {
        println!("socks test failed: {e}");
    }

    unsafe { tor_embedded::tor_embedded_stop() };
    std::thread::sleep(Duration::from_millis(500));
    println!("after stop: {}", phase());
}

/// RFC 1929 username/password sub-negotiation. The listener refuses no-auth,
/// so the probe must offer 0x02 and send the session pair.
fn socks_userpass(s: &mut TcpStream, user: &str, pass: &str) -> Result<(), String> {
    s.write_all(&[0x05, 0x01, 0x02]).map_err(|e| e.to_string())?;
    let mut sel = [0u8; 2];
    s.read_exact(&mut sel).map_err(|e| e.to_string())?;
    if sel != [0x05, 0x02] {
        return Err(format!("bad greeting reply {sel:?}"));
    }
    let mut auth = vec![0x01, user.len() as u8];
    auth.extend_from_slice(user.as_bytes());
    auth.push(pass.len() as u8);
    auth.extend_from_slice(pass.as_bytes());
    s.write_all(&auth).map_err(|e| e.to_string())?;
    let mut ack = [0u8; 2];
    s.read_exact(&mut ack).map_err(|e| e.to_string())?;
    if ack != [0x01, 0x00] {
        return Err(format!("socks auth rejected {ack:?}"));
    }
    Ok(())
}

/// The session credentials, read over the ABI after the listener is bound.
fn session_creds() -> (String, String) {
    fn take(p: *const std::ffi::c_char) -> String {
        unsafe { std::ffi::CStr::from_ptr(p) }
            .to_string_lossy()
            .into_owned()
    }
    unsafe {
        (
            take(tor_embedded::tor_embedded_socks_user()),
            take(tor_embedded::tor_embedded_socks_pass()),
        )
    }
}

fn run_socks(
    host: &str,
    port: u16,
    socks_port: u16,
    rpc: Option<&str>,
) -> Result<(), String> {
    let mut s = TcpStream::connect(("127.0.0.1", socks_port)).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(120))).ok();
    s.set_write_timeout(Some(Duration::from_secs(120))).ok();

    let (user, pass) = session_creds();
    socks_userpass(&mut s, &user, &pass)?;

    let hb = host.as_bytes();
    if hb.len() > 255 {
        return Err("hostname too long for socks5 domain field".into());
    }
    let mut req = vec![0x05, 0x01, 0x00, 0x03, hb.len() as u8];
    req.extend_from_slice(hb);
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).map_err(|e| e.to_string())?;

    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).map_err(|e| e.to_string())?;
    if rep[1] != 0x00 {
        return Err(format!("socks connect refused, rep=0x{:02x}", rep[1]));
    }
    println!("socks connect ok -> {host}:{port}");

    let request = match rpc {
        Some(m) => {
            let body = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"{m}\",\"params\":[]}}"
            );
            format!(
                "POST / HTTP/1.0\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nUser-Agent: qevranta-socks-probe\r\n\r\n{}",
                body.len(),
                body
            )
        }
        None => format!(
            "GET / HTTP/1.0\r\nHost: {host}\r\nUser-Agent: qevranta-socks-probe\r\n\r\n"
        ),
    };
    s.write_all(request.as_bytes()).map_err(|e| e.to_string())?;

    let mut buf = vec![0u8; 8192];
    let mut total = 0usize;
    loop {
        match s.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                if total >= buf.len() {
                    break;
                }
            }
            Err(e) => {
                if total == 0 {
                    return Err(format!("read failed: {e}"));
                }
                break;
            }
        }
    }
    println!("--- first {total} bytes ---");
    for l in String::from_utf8_lossy(&buf[..total]).lines().take(24) {
        println!("{l}");
    }
    Ok(())
}