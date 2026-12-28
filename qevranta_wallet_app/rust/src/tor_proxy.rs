//! Where the wallet's node traffic enters Tor.
//!
//! All platforms use in-process tor-embedded with an ephemeral SOCKS port read
//! over the ABI, which means the resolved proxy URL changes on every Tor
//! start. Callers that cache an RpcConfig must re-apply after the phase
//! reaches connected (see reapplyWhenConnected on the Dart side).
//!
//! Auth (M2): the listener requires the per-session username/password, so
//! the URL carries them; ureq (socks-proxy feature) performs the RFC 1929
//! sub-negotiation when it dials through socks5://user:pass@host:port. The
//! credentials rotate at Tor start, and this function re-reads them every
//! call, so a fresh URL always matches the fresh pair.
//!
//! Fail-closed rule: while the embedded listener is not yet bound the port is
//! 0, and we return an address nothing listens on. The connection then errors
//! instead of silently leaving Tor. Never return None while use_tor is true.

pub fn tor_proxy() -> Option<String> {
    let port = crate::tor_embedded_abi::socks_port();
    if port == 0 {
        // Tor is starting. Fail closed; callers re-apply once the phase
        // reaches connected and the real port is available.
        return Some("socks5://127.0.0.1:1".to_string());
    }
    let (user, pass) = crate::tor_embedded_abi::socks_creds();
    Some(format!("socks5://{user}:{pass}@127.0.0.1:{port}"))
}

/// A SOCKS URL username/password component: URL-safe token characters only,
/// so a credential never needs escaping and never appears as host/port.
fn is_plain_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Removes the proxy credentials from an error string before it crosses the
/// FFI to Dart. Errors from ureq can embed the proxied URL, and every proxy
/// URL carries the per-session user:pass, which must never reach the UI.
pub fn redact(s: &str) -> String {
    let (user, pass) = crate::tor_embedded_abi::socks_creds();
    let mut out = s.to_string();
    for secret in [pass, user] {
        if is_plain_token(&secret) {
            out = out.replace(&secret, "[redacted]");
        }
    }
    // Also scrub any user:pass@ pattern wholesale, in case the string was
    // captured before the latest rotation.
    if let Some(at) = out.find('@') {
        if let Some(scheme_end) = out.find("socks5://") {
            let cred_start = scheme_end + "socks5://".len();
            if at > cred_start && !out[cred_start..at].is_empty() {
                out.replace_range(cred_start..at, "[redacted]@");
            }
        }
    }
    out
}
