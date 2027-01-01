//! Minimal SOCKS5 front end (username/password auth only) for the arti client.
//!
//! SECURITY (M2): the listener accepts ONLY username/password auth, never
//! no-auth, and the credentials are generated per Tor session. A wrong pair
//! closes the connection. This stops any other local process from silently
//! using the wallet's Tor proxy (browsers, malware, or anything else on the
//! machine) -- without the session credentials, the port is useless to them.
//!
//! GATING (M6): the client is only handed over when Tor has bootstrapped, so
//! a `.onion` CONNECT can never succeed while the circuit is down. Before
//! bootstrap, every request is refused outright with 0x01 instead of
//! appearing to proxy (M4 complements this with timeouts so such requests
//! cannot hang forever and consume handler slots).
//!
//! LIMITS (M4): a bounded number of concurrent CONNECT handshakes; a read
//! timeout on the client half of the handshake so a stalled peer cannot
//! wedge a slot indefinitely. Data flows unbounded after the handshake.

use rand::distributions::{Alphanumeric, DistString};
use rand::RngCore;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arti_client::TorClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tor_rtcompat::tokio::TokioRustlsRuntime;

type Client = Arc<TorClient<TokioRustlsRuntime>>;

const VER: u8 = 0x05;
#[allow(dead_code)] // documented for clarity; never offered by this listener
const AUTH_NONE: u8 = 0x00;
const AUTH_USERPASS: u8 = 0x02;
const AUTH_UNACCEPTABLE: u8 = 0xFF;
const AUTH_SUCCESS: u8 = 0x00;
const AUTH_FAILURE: u8 = 0x01;
const CMD_CONNECT: u8 = 0x01;
const ATYP_V4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_V6: u8 = 0x04;
const REP_OK: u8 = 0x00;
#[allow(dead_code)]
const REP_GENERAL: u8 = 0x01;
const REP_UNREACHABLE: u8 = 0x04;
const REP_CMD: u8 = 0x07;
const REP_ATYP: u8 = 0x08;

/// Greeting, auth, and CONNECT request parsing. Covers the handshake only.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// Time Tor gets to build a circuit to the destination. Onion rendezvous
/// often takes longer than HANDSHAKE_TIMEOUT.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(120);

/// Concurrent CONNECT handshakes this listener serves at once (M4). Includes
/// sockets sitting in the greeting before any bytes arrive.
const MAX_CONCURRENT_HANDSHAKES: usize = 128;

/// The auth credential for this session. Random per process boot, stored once,
/// and readable by the outer C API.
static CREDS: Mutex<Option<(String, String)>> = Mutex::new(None);

fn take_creds() -> Option<(String, String)> {
    CREDS.lock().ok().and_then(|g| g.clone())
}

/// Rotates and stores the credentials for this session. Called once per
/// init, so each Tor session has a fresh pair. The old pair dies with the
/// listener that authenticated against it.
pub fn rotate_creds() {
    let mut secret = [0u8; 24];
    getrandom_fill(&mut secret);
    let pair = (
        Alphanumeric.sample_string(&mut rand::thread_rng(), 8),
        base64ish(&secret),
    );
    if let Ok(mut g) = CREDS.lock() {
        *g = Some(pair);
    }
}

fn getrandom_fill(buf: &mut [u8]) {
    // rand 0.8's OS source; no custom RNG plumbing needed for 24 bytes.
    rand::rngs::OsRng.fill_bytes(buf);
}

fn base64ish(bytes: &[u8]) -> String {
    // URL-safe, unpadded, for use in a socks URL userinfo.
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHA[(n >> 18) as usize & 63] as char);
        out.push(ALPHA[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHA[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHA[n as usize & 63] as char);
        }
    }
    out
}

/// The session username. Empty when credentials were never generated.
pub fn user() -> String {
    take_creds().map(|c| c.0).unwrap_or_default()
}

/// The session password. Empty when credentials were never generated.
pub fn pass() -> String {
    take_creds().map(|c| c.1).unwrap_or_default()
}

/// Accept loop. Returns when `shutdown` flips to true.
pub async fn serve(
    listener: TcpListener,
    client: Client,
    mut shutdown: watch::Receiver<bool>,
) {
    let slots = Arc::new(Semaphore::new(MAX_CONCURRENT_HANDSHAKES));
    let client = Arc::new(Mutex::new(client));
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    eprintln!("tor-embedded: socks listener stopping");
                    return;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        let permit = match slots.clone().try_acquire_owned() {
                            Ok(p) => p,
                            Err(_) => {
                                eprintln!("tor-embedded: socks handshake slots full; refusing {peer}");
                                // Refuse at TCP level: drop the socket.
                                continue;
                            }
                        };
                        let c = client.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle(stream, c, permit).await {
                                // Expected probe refusals are not log-worthy;
                                // anything else failed for a real reason.
                                if e != ERR_PROBE_REFUSED {
                                    eprintln!("tor-embedded: socks {peer}: {e}");
                                }
                            }
                        });
                    }
                    Err(e) => {
                        eprintln!("tor-embedded: socks accept error: {e}");
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            }
        }
    }
}

async fn read_lp(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut l = [0u8; 1];
    stream.read_exact(&mut l).await.map_err(io)?;
    let mut buf = vec![0u8; l[0] as usize];
    stream.read_exact(&mut buf).await.map_err(io)?;
    Ok(buf)
}

/// Greeting, RFC 1929 auth, and the CONNECT request. Bounded by
/// HANDSHAKE_TIMEOUT as a whole. The tunnel itself is not bounded.
async fn read_handshake(stream: &mut TcpStream) -> Result<(String, u16), String> {
    // --- greeting: VER, NMETHODS, METHODS ---
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await.map_err(io)?;
    if head[0] != VER {
        return Err(format!("bad socks version 0x{:02x}", head[0]));
    }
    let mut methods = vec![0u8; head[1] as usize];
    stream.read_exact(&mut methods).await.map_err(io)?;
    if !methods.contains(&AUTH_USERPASS) {
        // Anonymous clients (offering only 0x00) are exactly what M2 refuses.
        let _ = stream.write_all(&[VER, AUTH_UNACCEPTABLE]).await;
        return Err("no acceptable auth method".into());
    }
    stream.write_all(&[VER, AUTH_USERPASS]).await.map_err(io)?;

    // RFC 1929 username/password sub-negotiation ---
    // The sub-negotiation BEGINS with a version byte (0x01) before ULEN. The
    // first parser here read that VER byte as ULEN, which misaligned every
    // field: a compliant client then deadlocked (server waiting for bytes the
    // client will never send, client waiting for the auth ack) until the
    // handshake timeout. That is why every wallet connection sat silent for
    // 20s and the probe (no-auth) never caught it.
    let mut sub_ver = [0u8; 1];
    stream.read_exact(&mut sub_ver).await.map_err(io)?;
    if sub_ver[0] != VER_AUTH {
        return Err(format!(
            "bad auth sub-negotiation version 0x{:02x}",
            sub_ver[0]
        ));
    }
    let creds = take_creds().ok_or("auth enabled but no credentials")?;
    let user = read_lp(stream).await?;
    let pass = read_lp(stream).await?;
    let ok = user == creds.0.as_bytes() && pass == creds.1.as_bytes();
    stream
        .write_all(&[VER_AUTH, if ok { AUTH_SUCCESS } else { AUTH_FAILURE }])
        .await
        .map_err(io)?;
    if !ok {
        // The liveness probe (lib.rs, M7) authenticates with a deliberately
        // wrong pair on this exact username. It is refused like anyone else,
        // but the refusal is EXPECTED, so it is tagged and not logged as an
        // error. Any other failed auth still is.
        if user == PROBE_USER {
            return Err(ERR_PROBE_REFUSED.into());
        }
        return Err("socks auth failed".into());
    }

    // --- request: VER, CMD, RSV, ATYP, ADDR, PORT ---
    let mut req = [0u8; 4];
    stream.read_exact(&mut req).await.map_err(io)?;
    if req[0] != VER {
        return Err(format!("bad socks request version 0x{:02x}", req[0]));
    }
    if req[1] != CMD_CONNECT {
        let _ = send_reply(stream, REP_CMD).await;
        return Err(format!("unsupported command 0x{:02x}", req[1]));
    }
    let host = match req[3] {
        ATYP_V4 => {
            let mut b = [0u8; 4];
            stream.read_exact(&mut b).await.map_err(io)?;
            std::net::Ipv4Addr::from(b).to_string()
        }
        ATYP_V6 => {
            let mut b = [0u8; 16];
            stream.read_exact(&mut b).await.map_err(io)?;
            std::net::Ipv6Addr::from(b).to_string()
        }
        ATYP_DOMAIN => String::from_utf8(read_lp(stream).await?).map_err(|e| e.to_string())?,
        other => {
            let _ = send_reply(stream, REP_ATYP).await;
            return Err(format!("unsupported address type 0x{other:02x}"));
        }
    };
    let mut pb = [0u8; 2];
    stream.read_exact(&mut pb).await.map_err(io)?;
    Ok((host, u16::from_be_bytes(pb)))
}

async fn handle(
    mut stream: TcpStream,
    clients: Arc<Mutex<Client>>,
    permit: OwnedSemaphorePermit,
) -> Result<(), String> {
    let (host, port) = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_handshake(&mut stream))
        .await
        .map_err(|_| "socks handshake timed out".to_string())??;

    let client = clients.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let attempt =
        tokio::time::timeout(CONNECT_TIMEOUT, client.connect((host.as_str(), port))).await;
    if !matches!(&attempt, Ok(Ok(_))) && host.to_ascii_lowercase().ends_with(".onion") {
        // A new SOCKS socket alone can reuse a failed onion circuit. Give the next
        // CONNECT fresh circuit isolation without restarting Tor or closing live streams.
        let mut current = clients.lock().unwrap_or_else(|e| e.into_inner());
        if Arc::ptr_eq(&current, &client) {
            *current = client.isolated_client();
        }
    }
    let mut up = match attempt {
        Ok(Ok(up)) => up,
        Ok(Err(e)) => {
            let _ = send_reply(&mut stream, REP_UNREACHABLE).await;
            return Err(format!("tor connect {host}:{port} failed: {e}"));
        }
        Err(_) => {
            let _ = send_reply(&mut stream, REP_UNREACHABLE).await;
            return Err(format!("tor connect {host}:{port} timed out"));
        }
    };
    send_reply(&mut stream, REP_OK).await?;

    // The concurrency slot covers the handshake only, not the tunnel's life.
    drop(permit);
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut up).await;
    Ok(())
}

/// RFC 1929 reply carries its own version byte (0x01), not 0x05.
const VER_AUTH: u8 = 0x01;

/// Username the liveness probe (lib.rs, M7) deliberately offers with a wrong
/// pair. See read_handshake(): its refusals are tagged, not logged.
pub(crate) const PROBE_USER: &[u8] = b"probe";

/// Sentinel error for the probe's expected refusal: filtered in serve().
const ERR_PROBE_REFUSED: &str = "__probe__";

async fn send_reply(stream: &mut TcpStream, code: u8) -> Result<(), String> {
    // BND.ADDR / BND.PORT are informational; 0.0.0.0:0 is accepted by all
    // common clients including curl.
    let resp = [VER, code, 0x00, ATYP_V4, 0, 0, 0, 0, 0, 0];
    stream.write_all(&resp).await.map_err(io)
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creds_rotate_overwrites() {
        rotate_creds();
        let first = take_creds().expect("creds after rotate");
        rotate_creds();
        let second = take_creds().expect("creds still there");
        assert_ne!(first, second, "rotate_creds must replace the pair");
    }

    #[test]
    fn base64ish_round_shape() {
        let s = base64ish(&[0xff; 24]);
        assert!(!s.is_empty());
        assert!(s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    }
}
