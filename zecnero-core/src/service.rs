//! service.rs - the Cake/Stack-style wallet service surface.

use std::path::{Path, PathBuf};

use crate::{
    Balance, HistoryEntry, Network, NodeStatus, RpcConfig, SeedPhrase,
    SendPreview, SentTransaction, SyncReport, Wallet, WalletError, WalletSyncState,
    Zatoshis,
};

pub struct WalletService {
    pub wallet: Wallet,
}

impl WalletService {
    pub fn create(path: &Path, passphrase: &str, network: Network, rpc: RpcConfig)
        -> Result<(Self, SeedPhrase), WalletError> {
        let (wallet, seed) = Wallet::create(path, passphrase, network, rpc)?;
        Ok((Self { wallet }, seed))
    }

    pub fn restore(path: &Path, passphrase: &str, words: &str, network: Network, rpc: RpcConfig, birthday: Option<u32>)
        -> Result<Self, WalletError> {
        let wallet = match birthday {
            None => Wallet::restore(path, passphrase, words, network, rpc)?,
            Some(h) => Wallet::restore_with_birthday(path, passphrase, words, network, rpc, h)?,
        };
        Ok(Self { wallet })
    }

    /// Restore WITHOUT scanning - instant. Use for reading node status/tip or
    /// before driving sync manually.
    pub fn restore_without_sync(path: &Path, passphrase: &str, words: &str, network: Network, rpc: RpcConfig, birthday: Option<u32>)
        -> Result<Self, WalletError> {
        let wallet = Wallet::restore_without_sync(path, passphrase, words, network, rpc, birthday)?;
        Ok(Self { wallet })
    }

    pub fn open(path: &Path, passphrase: &str) -> Result<Self, WalletError> {
        let wallet = Wallet::open(path, passphrase)?;
        Ok(Self { wallet })
    }

    pub fn network(&self) -> Network { self.wallet.network() }

    /// Node status WITHOUT syncing - fast way to read the current tip.
    pub fn node_status(&self) -> NodeStatus { self.wallet.node_status() }

    pub fn unified_address(&self) -> Result<crate::AddressInfo, WalletError> {
        self.wallet.unified_address()
    }

    pub fn receive_address(&mut self) -> Result<crate::AddressInfo, WalletError> {
        self.wallet.receive_address()
    }

    pub fn balance(&mut self) -> Result<Balance, WalletError> {
        self.wallet.balance()
    }

    pub fn history(&mut self, limit: usize) -> Result<Vec<HistoryEntry>, WalletError> {
        self.wallet.history(limit)
    }

    pub fn preview_send(&mut self, to: &str, amount: Zatoshis) -> Result<SendPreview, WalletError> {
        self.wallet.preview_send(to, amount)
    }

    pub fn preview_send_shielded(&mut self, to: &str, amount: Zatoshis, memo: Option<&str>)
        -> Result<SendPreview, WalletError> {
        self.wallet.preview_send_shielded(to, amount, memo)
    }

    pub fn preview_shield(&mut self) -> Result<SendPreview, WalletError> {
        self.wallet.preview_shield()
    }

    pub fn confirm_send(&mut self, preview: &SendPreview) -> Result<SentTransaction, WalletError> {
        self.wallet.confirm_send(preview)
    }

    pub fn shield(&mut self) -> Result<SentTransaction, WalletError> {
        let preview = self.wallet.preview_shield()?;
        self.wallet.confirm_send(&preview)
    }

    pub fn sync(&mut self) -> Result<SyncReport, WalletError> {
        self.wallet.sync()
    }

    /// Read the scan position WITHOUT syncing (API v3): birthday, scanned
    /// height, node tip, and whether the wallet is caught up. For progress UIs.
    pub fn sync_state(&self) -> WalletSyncState {
        self.wallet.sync_state()
    }

    /// Forget shielded scan state and rescan from `birthday` (None = keep the
    /// current birthday), scanning synchronously. Blocking; call on a worker
    /// thread. Returns the sync report.
    pub fn rescan(&mut self, birthday: Option<u32>) -> Result<SyncReport, WalletError> {
        self.wallet.rescan(birthday)
    }

    /// Reset the shielded scan so the NEXT sync round re-scans from `birthday`
    /// (None = keep the current birthday), without scanning now. Returns the
    /// effective birthday. This is the GUI-friendly variant: reset, then drive
    /// a normal sync so progress is visible.
    pub fn reset_scan(&mut self, birthday: Option<u32>) -> Result<u32, WalletError> {
        self.wallet.reset_scan(birthday)
    }
}

pub fn public_node_config(network: Network) -> Result<RpcConfig, WalletError> {
    RpcConfig::public(network)
}

pub fn default_path(network: Network) -> PathBuf {
    zecnero_wallet::default_wallet_path(network)
}