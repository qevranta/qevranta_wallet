//! Minimal SOCKS5 front end (CONNECT, no auth) for the arti client.
//!
//! The caller supplies an already-bound loopback listener so the real port can
//! be reported over the ABI instead of being hardcoded. Hostnames are handed to
//! arti unresolved, which is what makes .onion targets work and what keeps
//! clearnet names off the local resolver.

use std::sync::Arc;
use std::time::Duration;

use arti_client::TorClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tor_rtcompat::tokio::TokioRustlsRuntime;

type Client = Arc<TorClient<TokioRustlsRuntime>>;

const VER: u8 = 0x05;
const AUTH_NONE: u8 = 0x00;
const AUTH_UNACCEPTABLE: u8 = 0xFF;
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

/// Accept loop. Returns when `shutdown` flips to true.
pub async fn serve(
    listener: TcpListener,
    client: Client,
    mut shutdown: watch::Receiver<bool>,
) {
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
                        let c = client.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle(stream, c).await {
                                eprintln!("tor-embedded: socks {peer}: {e}");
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

async fn handle(mut stream: TcpStream, client: Client) -> Result<(), String> {
    // --- greeting: VER, NMETHODS, METHODS ---
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await.map_err(io)?;
    if head[0] != VER {
        return Err(format!("bad socks version 0x{:02x}", head[0]));
    }
    let n = head[1] as usize;
    let mut methods = vec![0u8; n];
    stream.read_exact(&mut methods).await.map_err(io)?;
    if !methods.contains(&AUTH_NONE) {
        let _ = stream.write_all(&[VER, AUTH_UNACCEPTABLE]).await;
        return Err("no acceptable auth method".into());
    }
    stream.write_all(&[VER, AUTH_NONE]).await.map_err(io)?;

    // --- request: VER, CMD, RSV, ATYP, ADDR, PORT ---
    let mut req = [0u8; 4];
    stream.read_exact(&mut req).await.map_err(io)?;
    if req[0] != VER {
        return Err("bad socks request version".into());
    }
    if req[1] != CMD_CONNECT {
        let _ = send_reply(&mut stream, REP_CMD).await;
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
        ATYP_DOMAIN => {
            let mut l = [0u8; 1];
            stream.read_exact(&mut l).await.map_err(io)?;
            let mut b = vec![0u8; l[0] as usize];
            stream.read_exact(&mut b).await.map_err(io)?;
            String::from_utf8(b).map_err(|e| e.to_string())?
        }
        other => {
            let _ = send_reply(&mut stream, REP_ATYP).await;
            return Err(format!("unsupported address type 0x{other:02x}"));
        }
    };

    let mut pb = [0u8; 2];
    stream.read_exact(&mut pb).await.map_err(io)?;
    let port = u16::from_be_bytes(pb);

    // --- route through Tor. Hostname stays unresolved; .onion is handled here.
    match client.connect((host.as_str(), port)).await {
        Ok(mut up) => {
            send_reply(&mut stream, REP_OK).await?;
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut up).await;
            Ok(())
        }
        Err(e) => {
            let _ = send_reply(&mut stream, REP_UNREACHABLE).await;
            Err(format!("tor connect {host}:{port} failed: {e}"))
        }
    }
}

async fn send_reply(stream: &mut TcpStream, code: u8) -> Result<(), String> {
    // BND.ADDR / BND.PORT are informational; 0.0.0.0:0 is accepted by all
    // common clients including curl.
    let resp = [VER, code, 0x00, ATYP_V4, 0, 0, 0, 0, 0, 0];
    stream.write_all(&resp).await.map_err(io)
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}