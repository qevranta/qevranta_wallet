//! service.rs - the Cake/Stack-style wallet service surface.

use std::path::{Path, PathBuf};

use crate::{
    Balance, HistoryEntry, Network, NodeStatus, RpcConfig, SeedPhrase, SendPreview,
    SentTransaction, SyncReport, Wallet, WalletError, WalletSyncState, Zatoshis,
};

pub struct WalletService {
    pub wallet: Wallet,
}

impl WalletService {
    pub fn create(
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
    ) -> Result<(Self, SeedPhrase), WalletError> {
        let (wallet, seed) = Wallet::create(path, passphrase, network, rpc)?;
        Ok((Self { wallet }, seed))
    }

    pub fn restore(
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: Option<u32>,
    ) -> Result<Self, WalletError> {
        let wallet = match birthday {
            None => Wallet::restore(path, passphrase, words, network, rpc)?,
            Some(h) => Wallet::restore_with_birthday(path, passphrase, words, network, rpc, h)?,
        };
        Ok(Self { wallet })
    }

    /// Restore WITHOUT scanning - instant. Use for reading node status/tip or
    /// before driving sync manually.
    pub fn restore_without_sync(
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: Option<u32>,
    ) -> Result<Self, WalletError> {
        let wallet = Wallet::restore_without_sync(path, passphrase, words, network, rpc, birthday)?;
        Ok(Self { wallet })
    }

    pub fn open(path: &Path, passphrase: &str) -> Result<Self, WalletError> {
        let wallet = Wallet::open(path, passphrase)?;
        Ok(Self { wallet })
    }

    /// Coin-aware create that also reports the birthday the wallet was stored
    /// with. `birthday = None` derives it from the current node tip (rounded
    /// back to the nearest 1000); the tip is required for a new wallet — an
    /// unreadable node returns NodeUnreachable rather than storing 1.
    pub fn create_for_with_birthday(
        coin: qevranta_wallet::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: Option<u32>,
    ) -> Result<(Self, SeedPhrase, u32), WalletError> {
        let (wallet, seed, b) = Wallet::create_for_with_birthday(
            coin, path, passphrase, network, rpc, birthday,
        )?;
        Ok((Self { wallet }, seed, b))
    }

    /// Coin-aware create: the wallet file records `coin` and all key, address,
    /// gate and node handling follows that coin.
    pub fn create_for(
        coin: qevranta_wallet::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        network: Network,
        rpc: RpcConfig,
    ) -> Result<(Self, SeedPhrase), WalletError> {
        let (wallet, seed) = Wallet::create_for(coin, path, passphrase, network, rpc)?;
        Ok((Self { wallet }, seed))
    }

    /// Coin-aware restore (with birthday, syncing after).
    pub fn restore_for(
        coin: qevranta_wallet::params::ZcashCoin,
        path: &Path,
        passphrase: &str,
        words: &str,
        network: Network,
        rpc: RpcConfig,
        birthday: Option<u32>,
    ) -> Result<Self, WalletError> {
        let wallet =
            Wallet::restore_for_with_birthday(coin, path, passphrase, words, network, rpc, birthday)?;
        Ok(Self { wallet })
    }

    pub fn network(&self) -> Network {
        self.wallet.network()
    }

    /// Node status WITHOUT syncing - fast way to read the current tip.
    pub fn node_status(&self) -> NodeStatus {
        self.wallet.node_status()
    }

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

    pub fn preview_send_shielded(
        &mut self,
        to: &str,
        amount: Zatoshis,
        memo: Option<&str>,
    ) -> Result<SendPreview, WalletError> {
        self.wallet.preview_send_shielded(to, amount, memo)
    }

    /// The largest amount that can be sent to `to` right now (a sweep): the
    /// spendable balance minus the fee. Returns a preview of that amount.
    pub fn preview_send_max_shielded(
        &mut self,
        to: &str,
        memo: Option<&str>,
    ) -> Result<SendPreview, WalletError> {
        self.wallet.preview_send_max_shielded(to, memo)
    }

    pub fn preview_shield(&mut self) -> Result<SendPreview, WalletError> {
        self.wallet.preview_shield()
    }

    pub fn confirm_send(&mut self, preview: &SendPreview) -> Result<SentTransaction, WalletError> {
        self.wallet.confirm_send(preview)
    }

    /// Sign and broadcast the preview with this id (the one `preview_*`
    /// returned), so the broadcast is exactly what the user approved.
    pub fn confirm_send_by_id(&mut self, preview_id: &str) -> Result<SentTransaction, WalletError> {
        self.wallet.confirm_send_by_id(preview_id)
    }

    pub fn shield(&mut self) -> Result<SentTransaction, WalletError> {
        let preview = self.wallet.preview_shield()?;
        self.wallet.confirm_send(&preview)
    }

    /// Moves the wallet's spendable balance outside the Ironwood pool (transparent,
    /// Sapling, Orchard) into the wallet's own Ironwood address (ZIP 258). Preview then
    /// confirm, like `shield`.
    pub fn shield_to_ironwood(&mut self) -> Result<SentTransaction, WalletError> {
        let preview = self.wallet.preview_shield_to_ironwood()?;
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

/// Coin-aware public node: the ZEC family has no public nodes in the Rust core
/// (the Qevranta ZEC node is reached through the FFI default-node path), and
/// only the original coin has a public testnet node.
pub fn public_node_config_for(
    coin: qevranta_wallet::params::ZcashCoin,
    network: Network,
) -> Result<RpcConfig, WalletError> {
    match (coin, network) {
        (qevranta_wallet::params::ZcashCoin::Zecnero, _) => RpcConfig::public(network),
        (qevranta_wallet::params::ZcashCoin::Zcash, _) => Err(WalletError::NoPublicNode(network)),
    }
}

pub fn default_path(network: Network) -> PathBuf {
    qevranta_wallet::default_wallet_path(network)
}

/// Coin-aware default path: the coin's own directory, so a ZEC wallet file can
/// never collide with a ZMR one of the same name.
pub fn default_path_for(
    coin: qevranta_wallet::params::ZcashCoin,
    network: Network,
) -> PathBuf {
    qevranta_wallet::default_wallet_path_for(coin, network)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qevranta_wallet::params::ZcashCoin;

    /// Only the original coin has a public node; ZEC has none in the core
    /// (the Qevranta ZEC node is reached through the FFI default-node path).
    #[test]
    fn public_node_is_coin_aware() {
        assert!(public_node_config_for(ZcashCoin::Zecnero, Network::Testnet).is_ok());
        assert!(public_node_config_for(ZcashCoin::Zcash, Network::Testnet).is_err());
        assert!(public_node_config_for(ZcashCoin::Zcash, Network::Mainnet).is_err());
    }

    /// ZEC and ZMR default paths are separate directories.
    #[test]
    fn default_path_is_coin_aware() {
        let z = default_path_for(ZcashCoin::Zcash, Network::Mainnet);
        let m = default_path_for(ZcashCoin::Zecnero, Network::Mainnet);
        assert_ne!(z, m);
        assert_eq!(default_path(Network::Mainnet), m);
    }
}
