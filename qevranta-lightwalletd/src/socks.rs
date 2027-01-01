// qevranta-lightwalletd/src/socks.rs
//! SOCKS5 connector for reaching a lightwalletd indexer over Tor.
//!
//! The indexer is `.onion`-only, so a plain connection is refused by the
//! server. hyper-util's `SocksV5` sends the destination host as a SOCKS5
//! *domain name* (not a locally resolved address), so the `.onion` is resolved
//! by Tor and never leaks to a local resolver.

use std::str::FromStr;

use hyper_util::client::legacy::connect::proxy::SocksV5;
use hyper_util::client::legacy::connect::HttpConnector;
use tonic::transport::Uri;

use crate::error::{Error, Result};

/// How to reach the Tor SOCKS5 listener, e.g.
/// `socks5://user:pass@127.0.0.1:9052` (the embedded Tor listener).
#[derive(Debug, Clone)]
pub struct SocksConfig {
    /// A `socks5://[user:pass@]host:port` URL.
    pub url: String,
}

impl SocksConfig {
    /// Wrap a `socks5://…` URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self { url: url.into() }
    }
}

/// Build the SOCKS5 connector used by [`crate::Client::connect`].
pub(crate) fn connector(cfg: &SocksConfig) -> Result<SocksV5<HttpConnector>> {
    let (host, port, auth) = parse(&cfg.url)?;

    // The inner connector dials the proxy itself, so the proxy URI must carry
    // no credentials; those go through `with_auth` (RFC 1929).
    let proxy = Uri::from_str(&format!("http://{host}:{port}"))
        .map_err(|e| Error::InvalidUrl(format!("bad SOCKS proxy {}: {e}", cfg.url)))?;

    let mut http = HttpConnector::new();
    http.enforce_http(false);

    let mut socks = SocksV5::new(proxy, http);
    if let Some((user, pass)) = auth {
        socks = socks.with_auth(user, pass);
    }
    Ok(socks)
}

/// Split `socks5://[user:pass@]host:port` into its parts.
fn parse(url: &str) -> Result<(String, u16, Option<(String, String)>)> {
    let rest = url
        .strip_prefix("socks5://")
        .or_else(|| url.strip_prefix("socks5h://"))
        .ok_or_else(|| Error::InvalidUrl(format!("SOCKS proxy must be socks5://, got {url}")))?;

    let (userinfo, hostport) = match rest.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, rest),
    };

    let (host, port) = hostport
        .rsplit_once(':')
        .ok_or_else(|| Error::InvalidUrl(format!("SOCKS proxy needs host:port, got {url}")))?;
    let port: u16 = port
        .parse()
        .map_err(|_| Error::InvalidUrl(format!("bad SOCKS port in {url}")))?;

    let auth = userinfo.map(|ui| match ui.split_once(':') {
        Some((u, p)) => (u.to_string(), p.to_string()),
        None => (ui.to_string(), String::new()),
    });

    Ok((host.to_string(), port, auth))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_port() {
        let (h, p, a) = parse("socks5://127.0.0.1:9052").unwrap();
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 9052);
        assert!(a.is_none());
    }

    #[test]
    fn parses_credentials() {
        let (h, p, a) = parse("socks5://user:pass@127.0.0.1:9052").unwrap();
        assert_eq!(h, "127.0.0.1");
        assert_eq!(p, 9052);
        assert_eq!(a, Some(("user".to_string(), "pass".to_string())));
    }

    #[test]
    fn rejects_a_non_socks_scheme() {
        assert!(parse("http://127.0.0.1:9052").is_err());
    }
}
