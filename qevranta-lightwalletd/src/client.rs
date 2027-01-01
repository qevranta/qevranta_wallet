// qevranta-lightwalletd/src/client.rs
//! The blocking client. The async runtime is internal and never leaks.

use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use tokio::runtime::Runtime;
use tonic::transport::{Channel, Endpoint};

use crate::error::{Error, Result};
use crate::pb::{self, compact_tx_streamer_client::CompactTxStreamerClient};
use crate::socks::SocksConfig;

/// How long a single RPC may take (a 1000-block range over Tor is slow).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// How long to wait for the TCP/SOCKS connection to be established.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest gRPC message the server may send. Decoding stops at this size, before the
/// message is allocated, so an indexer cannot make the wallet buffer an unbounded item.
/// Tonic's own default is the same 4 MiB, but it is set here so the bound is explicit.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// A blocking handle to a lightwalletd indexer.
///
/// Cheap to clone the channel, but the runtime is owned here; keep one `Client`
/// per wallet and reuse it (a fresh SOCKS dial is a fresh Tor circuit).
pub struct Client {
    rt: Runner,
    channel: Channel,
}

/// Drives futures on the client's own runtime, one caller at a time.
///
/// Tokio refuses a nested `block_on`: a call made from a thread that already runs a runtime
/// (an async worker, or a blocking-pool thread) panics. In that case the future runs on a
/// scoped thread that has no runtime context. The gate keeps two threads from driving the
/// current-thread runtime at once.
struct Runner {
    rt: Option<Runtime>,
    gate: Mutex<()>,
}

impl Runner {
    fn runtime(&self) -> &Runtime {
        self.rt.as_ref().expect("runtime is alive until the client is dropped")
    }

    fn block_on<F>(&self, f: F) -> F::Output
    where
        F: Future + Send,
        F::Output: Send,
    {
        let _gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if tokio::runtime::Handle::try_current().is_err() {
            return self.runtime().block_on(f);
        }
        let rt = self.runtime();
        std::thread::scope(|s| {
            s.spawn(|| rt.block_on(f))
                .join()
                .unwrap_or_else(|p| std::panic::resume_unwind(p))
        })
    }
}

/// Dropping a runtime blocks, and tokio panics if that happens on an async worker (the client
/// is dropped wherever the last handle is). `shutdown_background` never blocks.
impl Drop for Runner {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl Client {
    /// Connect to a lightwalletd indexer.
    ///
    /// `url` is the plaintext gRPC endpoint, e.g. `http://<onion>:9067`. When
    /// `socks` is given the connection is tunnelled through that SOCKS5 proxy
    /// (the embedded Tor listener); a `.onion` host is resolved by Tor, never
    /// locally.
    ///
    /// The connection is established lazily: this returns without a round trip,
    /// and the first call reports a transport error if the indexer is down.
    pub fn connect(url: &str, socks: Option<SocksConfig>) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Runtime(e.to_string()))?;
        let endpoint = Endpoint::from_shared(url.to_string())
            .map_err(|e| Error::InvalidUrl(e.to_string()))?
            .tcp_nodelay(true)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT);

        // The lazy channel spawns its connection task when it is built, so the
        // runtime must be entered first. Without this, a caller on a plain thread
        // (the app's FFI calls) panics with "there is no reactor running".
        let channel = {
            let _guard = rt.enter();
            match socks {
                Some(cfg) => {
                    let connector = crate::socks::connector(&cfg)?;
                    endpoint.connect_with_connector_lazy(connector)
                }
                None => endpoint.connect_lazy(),
            }
        };

        Ok(Self {
            rt: Runner {
                rt: Some(rt),
                gate: Mutex::new(()),
            },
            channel,
        })
    }

    /// A fresh generated client over the shared channel.
    fn stub(&self) -> CompactTxStreamerClient<Channel> {
        CompactTxStreamerClient::new(self.channel.clone()).max_decoding_message_size(MAX_MESSAGE_BYTES)
    }

    /// The height of the tip of the best chain.
    pub fn tip(&self) -> Result<u32> {
        let mut c = self.stub();
        let r = self
            .rt
            .block_on(async move { c.get_latest_block(pb::ChainSpec {}).await })?;
        Ok(r.into_inner().height as u32)
    }

    /// Server identity and tip. Note the roadmap's rule: `chain_name` and
    /// `sapling_activation_height` are not trustworthy for chain identity — go
    /// by the branch id at the served height.
    pub fn lightd_info(&self) -> Result<pb::LightdInfo> {
        let mut c = self.stub();
        let r = self
            .rt
            .block_on(async move { c.get_lightd_info(pb::Empty {}).await })?;
        Ok(r.into_inner())
    }

    /// The compact block at `height` (`GetBlock`).
    pub fn block(&self, height: u32) -> Result<pb::CompactBlock> {
        let mut c = self.stub();
        let r = self.rt.block_on(async move {
            c.get_block(pb::BlockId {
                height: height as u64,
                hash: Vec::new(),
            })
            .await
        })?;
        Ok(r.into_inner())
    }

    /// Stream `[from, to]` inclusive, handing each block to `sink`.
    ///
    /// Uses the server's default shielded pool selection.
    ///
    /// `sink` returns `Err` to abort the stream (the wallet uses this to stop
    /// on a malformed block instead of advancing its checkpoint).
    pub fn block_range<F>(&self, from: u32, to: u32, sink: F) -> Result<()>
    where
        F: FnMut(pb::CompactBlock) -> Result<()> + Send,
    {
        self.block_range_with_pq(from, to, false, sink)
    }

    /// With `pq` enabled, request PQ transparent data alongside all shielded pools.
    /// The caller must first verify `LightdInfo.pqCompactSupport`.
    pub fn block_range_with_pq<F>(&self, from: u32, to: u32, pq: bool, mut sink: F) -> Result<()>
    where
        F: FnMut(pb::CompactBlock) -> Result<()> + Send,
    {
        if to < from {
            return Err(Error::InvalidUrl(format!("block range {from}..{to} is empty")));
        }

        let mut c = self.stub();
        self.rt.block_on(async move {
            let req = pb::BlockRange {
                start: Some(pb::BlockId {
                    height: from as u64,
                    hash: Vec::new(),
                }),
                end: Some(pb::BlockId {
                    height: to as u64,
                    hash: Vec::new(),
                }),
                pool_types: block_range_pools(pq),
            };

            let mut stream = c.get_block_range(req).await?.into_inner();
            while let Some(block) = stream.message().await? {
                sink(block)?;
            }
            Ok(())
        })
    }

    /// The unmined transactions the indexer holds, as they arrive (`GetMempoolStream`).
    ///
    /// The server keeps the stream open until a new block is mined, so the call only
    /// returns when `sink` stops it or the request deadline passes. The deadline ends
    /// the call with a transport or RPC error; the caller treats that as the end of the
    /// window and keeps what `sink` already took.
    pub fn mempool_stream<F>(&self, mut sink: F) -> Result<()>
    where
        F: FnMut(pb::RawTransaction) -> Result<()> + Send,
    {
        let mut c = self.stub();
        self.rt.block_on(async move {
            let mut stream = c.get_mempool_stream(pb::Empty {}).await?.into_inner();
            while let Some(tx) = stream.message().await? {
                sink(tx)?;
            }
            Ok(())
        })
    }

    /// A snapshot of the unmined transactions, taken over `window` (`GetMempoolStream`).
    ///
    /// The server holds a mempool stream open until the next block, which is far longer than
    /// a UI read can wait, so the stream is cut off after `window`. Running out of the window
    /// is how the call normally ends and is not an error; the transactions taken so far are
    /// returned. Every transaction is bounded by `max_bytes` and the whole snapshot by
    /// `max_total_bytes`, so a server that floods the stream cannot exhaust memory.
    pub fn mempool_snapshot(
        &self,
        window: std::time::Duration,
        max_bytes: usize,
        max_total_bytes: usize,
    ) -> Result<Vec<Vec<u8>>> {
        let mut c = self.stub();
        let mut out: Vec<Vec<u8>> = Vec::new();
        let mut total = 0usize;
        self.rt.block_on(async {
            let deadline = tokio::time::Instant::now() + window;
            let mut stream = match tokio::time::timeout_at(deadline, c.get_mempool_stream(pb::Empty {}))
                .await
            {
                Ok(r) => r?.into_inner(),
                // No answer within the window: nothing was taken, which is a valid snapshot.
                Err(_) => return Ok::<(), Error>(()),
            };
            loop {
                match tokio::time::timeout_at(deadline, stream.message()).await {
                    Ok(Ok(Some(tx))) => {
                        if tx.data.len() > max_bytes || total + tx.data.len() > max_total_bytes {
                            continue;
                        }
                        total += tx.data.len();
                        out.push(tx.data);
                    }
                    // The window ended (the server holds the stream open until a block) or
                    // the stream ended: either way the snapshot is what was taken.
                    Ok(Ok(None)) | Err(_) => return Ok(()),
                    // A server that fails mid-stream has given a partial answer: it is not a
                    // snapshot of the mempool, so it is not reported as one.
                    Ok(Err(e)) => return Err(Error::from(e)),
                }
            }
        })?;
        Ok(out)
    }

    /// The full transaction with id `txid` (`GetTransaction`). `txid` is the id in protocol
    /// byte order (not reversed). The caller checks the returned bytes against the id: the
    /// server is untrusted.
    pub fn transaction(&self, txid: [u8; 32]) -> Result<pb::RawTransaction> {
        let mut c = self.stub();
        let r = self.rt.block_on(async move {
            c.get_transaction(pb::TxFilter {
                block: None,
                index: 0,
                hash: txid.to_vec(),
            })
            .await
        })?;
        Ok(r.into_inner())
    }

    /// The note commitment tree state as of `height` (`GetTreeState`).
    pub fn tree_state(&self, height: u32) -> Result<pb::TreeState> {
        let mut c = self.stub();
        let r = self.rt.block_on(async move {
            c.get_tree_state(pb::BlockId {
                height: height as u64,
                hash: Vec::new(),
            })
            .await
        })?;
        Ok(r.into_inner())
    }

    /// The tree state at the tip (`GetLatestTreeState`).
    pub fn latest_tree_state(&self) -> Result<pb::TreeState> {
        let mut c = self.stub();
        let r = self
            .rt
            .block_on(async move { c.get_latest_tree_state(pb::Empty {}).await })?;
        Ok(r.into_inner())
    }
}

fn block_range_pools(pq: bool) -> Vec<i32> {
    use pb::PoolType::*;
    if pq {
        [Sapling, Orchard, Ironwood, PqTransparent].map(|p| p as i32).to_vec()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_pool_is_opt_in_and_keeps_shielded_pools() {
        assert_eq!(block_range_pools(true), [2, 3, 4, 5]);
        assert!(block_range_pools(false).is_empty());
    }
}
