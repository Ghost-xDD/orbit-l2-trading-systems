//! Hot-wallet signer + HTTP provider. NEVER logs the private key.

use alloy::network::EthereumWallet;
use alloy::primitives::Address;
use alloy::providers::{Provider, ProviderBuilder};
use alloy::signers::local::PrivateKeySigner;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::{Context, Result};

/// A ready-to-send hot wallet: signer address plus RPC URL.
#[derive(Clone)]
pub struct HotWallet {
    pub address: Address,
    rpc_url: String,
    signer: PrivateKeySigner,
}

impl HotWallet {
    /// Load from an RPC URL and hex private key. Errors if the key is invalid.
    pub fn from_key(rpc: &str, key: &str) -> Result<Self> {
        if key.trim().is_empty() {
            anyhow::bail!("hot wallet key is empty");
        }
        let signer: PrivateKeySigner = key
            .trim()
            .parse()
            .context("hot wallet key is not a valid private key")?;
        Ok(Self {
            address: signer.address(),
            rpc_url: rpc.trim().to_owned(),
            signer,
        })
    }

    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    /// Wallet-filled provider (auto nonce/gas/chain-id fillers on read path).
    pub fn provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        let wallet = EthereumWallet::from(self.signer.clone());
        Ok(ProviderBuilder::new()
            .with_recommended_fillers()
            .wallet(wallet)
            .on_http(self.rpc_url.parse().context("invalid RPC URL")?))
    }

    pub fn ethereum_wallet(&self) -> EthereumWallet {
        EthereumWallet::from(self.signer.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_key_rejects_empty_key() {
        assert!(HotWallet::from_key("http://localhost:8545", "").is_err());
    }

    #[test]
    fn from_key_parses_valid_key() {
        let key = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        let wallet = HotWallet::from_key("http://localhost:8545", key).unwrap();
        assert_ne!(wallet.address, Address::ZERO);
    }
}
