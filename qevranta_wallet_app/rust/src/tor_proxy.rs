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

/// Removes the proxy credentials from an error string before it crosses the
/// FFI to Dart. Errors from ureq can embed the proxied URL, and every proxy
/// URL carries the per-session user:pass, which must never reach the UI.
pub fn redact(s: &str) -> String {
    const SCHEME: &str = "socks5://";
    let (user, pass) = crate::tor_embedded_abi::socks_creds();
    let mut out = s.to_string();
    // The live pair is replaced wherever it appears, whatever its characters.
    // An empty secret is skipped: replacing "" would insert the marker everywhere.
    for secret in [pass, user] {
        if !secret.is_empty() {
            out = out.replace(&secret, "[redacted]");
        }
    }
    // Scrub every socks5://userinfo@ in the string, not only the first, in case
    // the text was captured before the latest credential rotation. The userinfo
    // ends at the last '@' before the next '/', whitespace or quote.
    let mut result = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(pos) = rest.find(SCHEME) {
        let after = pos + SCHEME.len();
        result.push_str(&rest[..after]);
        let tail = &rest[after..];
        let end = tail
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                result.push_str("[redacted]@");
                rest = &tail[at + 1..];
            }
            None => rest = tail,
        }
    }
    result.push_str(rest);
    result
}
