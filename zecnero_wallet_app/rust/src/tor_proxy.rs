//! Where the wallet's node traffic enters Tor.
//!
//! Desktop: external arti binary, fixed TOR_SOCKS_PORT (9052).
//! Android: in-process tor-embedded, ephemeral port read over the ABI, which
//! means the resolved proxy URL changes on every Tor start. Callers that cache
//! an RpcConfig must re-apply after the phase reaches connected.
//!
//! Fail-closed rule: while the embedded listener is not yet bound the port is
//! 0, and we return an address nothing listens on. The connection then errors
//! instead of silently leaving Tor. Never return None while use_tor is true.

pub fn tor_proxy() -> Option<String> {
    #[cfg(target_os = "android")]
    {
        let port = crate::tor_embedded_abi::socks_port();
        if port == 0 {
            // Tor is starting. Fail closed; callers re-apply once the phase
            // reaches connected and the real port is available.
            return Some("socks5://127.0.0.1:1".to_string());
        }
        return Some(format!("socks5://127.0.0.1:{port}"));
    }
    #[cfg(not(target_os = "android"))]
    {
        Some(format!(
            "socks5://127.0.0.1:{}",
            crate::tor::TOR_SOCKS_PORT
        ))
    }
}