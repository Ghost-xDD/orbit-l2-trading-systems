//! Hot-wallet signer + HTTP provider. NEVER logs the private key.

use crate::config::Config;
use alloy::network::EthereumWallet;
use alloy::primitives::Address;
use alloy::providers::{Provider, ProviderBuilder};
use alloy::signers::local::PrivateKeySigner;
use alloy::transports::http::{reqwest::Client, Http};
use anyhow::{bail, Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};

static CHEAP_FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);

pub fn cheap_http(url: &str) -> Result<impl Provider<Http<Client>> + Clone> {
    let client = Client::builder()
        .user_agent("Mozilla/5.0")
        .build()
        .context("cheap http client")?;
    let http = Http::with_client(client, url.parse().context("invalid cheap RPC URL")?);
    let is_local = http.guess_local();
    let rpc = alloy::rpc::client::ClientBuilder::default().transport(http, is_local);
    Ok(ProviderBuilder::new().on_client(rpc))
}

pub fn cheap_rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.public_rpc.trim().is_empty() {
        Ok(cfg.public_rpc.trim())
    } else {
        if !CHEAP_FALLBACK_WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!("PUBLIC_RPC empty; cheap reads falling back to exec");
        }
        exec_rpc_url(cfg)
    }
}

pub fn exec_rpc_url(cfg: &Config) -> Result<&str> {
    if !cfg.alchemy_exec.trim().is_empty() {
        Ok(cfg.alchemy_exec.trim())
    } else if !cfg.alchemy_rpc.trim().is_empty() {
        Ok(cfg.alchemy_rpc.trim())
    } else {
        bail!("live mode requires ALCHEMY_EXEC or ALCHEMY_RPC")
    }
}

pub fn should_fallback_send(err: &str) -> bool {
    let err = err.to_ascii_lowercase();
    !(err.contains("already known") || err.contains("nonce too low"))
}

pub fn broadcast_rpc_urls<'a>(read: &'a str, sequencer: &'a str) -> Vec<&'a str> {
    let sequencer = sequencer.trim();
    let read = read.trim();
    if sequencer.is_empty() || sequencer == read {
        vec![read]
    } else {
        vec![read, sequencer]
    }
}

/// A ready-to-send hot wallet: signer address plus cheap/exec/send RPC URLs.
#[derive(Clone)]
pub struct HotWallet {
    pub address: Address,
    rpc_url: String,
    exec_rpc_url: String,
    send_rpc_url: String,
    signer: PrivateKeySigner,
}

impl HotWallet {
    pub fn from_key(rpc: &str, key: &str) -> Result<Self> {
        Self::from_key_with_urls(rpc, rpc, rpc, key)
    }

    pub fn from_key_with_urls(cheap: &str, exec: &str, send: &str, key: &str) -> Result<Self> {
        if key.trim().is_empty() {
            anyhow::bail!("hot wallet key is empty");
        }
        let signer: PrivateKeySigner = key
            .trim()
            .parse()
            .context("hot wallet key is not a valid private key")?;
        let rpc_url = cheap.trim().to_owned();
        let exec_rpc_url = exec.trim().to_owned();
        let send = send.trim();
        Ok(Self {
            address: signer.address(),
            send_rpc_url: if send.is_empty() {
                exec_rpc_url.clone()
            } else {
                send.to_owned()
            },
            rpc_url,
            exec_rpc_url,
            signer,
        })
    }

    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    pub fn exec_rpc_url(&self) -> &str {
        &self.exec_rpc_url
    }

    pub fn send_rpc_url(&self) -> &str {
        &self.send_rpc_url
    }

    pub fn provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        cheap_http(&self.rpc_url)
    }

    pub fn exec_provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        self.provider_on(&self.exec_rpc_url)
    }

    pub fn send_provider(&self) -> Result<impl Provider<Http<Client>> + Clone> {
        self.provider_on(&self.send_rpc_url)
    }

    fn provider_on(&self, url: &str) -> Result<impl Provider<Http<Client>> + Clone> {
        let wallet = EthereumWallet::from(self.signer.clone());
        Ok(ProviderBuilder::new()
            .with_recommended_fillers()
            .wallet(wallet)
            .on_http(url.parse().context("invalid RPC URL")?))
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

    #[test]
    fn from_key_with_urls_splits_cheap_and_exec() {
        let key = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        let w = HotWallet::from_key_with_urls(
            "http://cheap.example",
            "http://exec.example",
            "http://exec.example",
            key,
        )
        .unwrap();
        assert_eq!(w.rpc_url(), "http://cheap.example");
        assert_eq!(w.exec_rpc_url(), "http://exec.example");
    }

    fn rpc_cfg(public: &str, exec: &str, alchemy: &str) -> crate::config::Config {
        crate::config::Config {
            database_url: "sqlite://test.db".to_owned(),
            sequencer_feed_ws: String::new(),
            alchemy_ws: String::new(),
            alchemy_rpc: alchemy.to_owned(),
            alchemy_exec: exec.to_owned(),
            public_rpc: public.to_owned(),
            sequencer_rpc: String::new(),
            hot_wallet_keys: vec!["0x01".repeat(32)],
            swapper_v4: Address::ZERO,
            pool_manager: Address::from([1; 20]),
            liquidity_launcher: Address::from([2; 20]),
            instant_strategy: Address::from([3; 20]),
            multicall3: Address::from([4; 20]),
            universal_router: Address::from([5; 20]),
            permit2: Address::from([6; 20]),
            lifi_diamond: Address::from([7; 20]),
            lifi_permit2_proxy: Address::from([8; 20]),
            relay_depository: Address::from([9; 20]),
            f70d: Address::from([10; 20]),
            pons_v1_factory: Address::from([11; 20]),
            pons_v2_factory: Address::from([12; 20]),
            pons_v2_launch_deployer: Address::from([13; 20]),
            router: Address::from([14; 20]),
            weth: Address::from([15; 20]),
            v3_factory: Address::from([16; 20]),
            desk_treasury: Address::from([17; 20]),
            desk_operator: Address::from([18; 20]),
            desk_helper: Some(Address::from([19; 20])),
            server_bind: "127.0.0.1:8083".to_owned(),
            admin_token: String::new(),
            relay_api_url: "https://api.relay.link".to_owned(),
            relay_api_key: String::new(),
            relay_poll_secs: 2,
        }
    }

    #[test]
    fn cheap_rpc_url_prefers_public() {
        let cfg = rpc_cfg(
            "http://public.example",
            "http://exec.example",
            "http://alchemy.example",
        );
        assert_eq!(cheap_rpc_url(&cfg).unwrap(), "http://public.example");
    }

    #[test]
    fn cheap_rpc_url_falls_back_to_exec() {
        let cfg = rpc_cfg("", "http://exec.example", "http://alchemy.example");
        assert_eq!(cheap_rpc_url(&cfg).unwrap(), "http://exec.example");
    }

    #[test]
    fn exec_rpc_url_prefers_exec_then_legacy_alchemy() {
        let cfg = rpc_cfg(
            "http://public.example",
            "http://exec.example",
            "http://alchemy.example",
        );
        assert_eq!(exec_rpc_url(&cfg).unwrap(), "http://exec.example");
        let cfg = rpc_cfg("http://public.example", "", "http://alchemy.example");
        assert_eq!(exec_rpc_url(&cfg).unwrap(), "http://alchemy.example");
    }

    #[test]
    fn should_fallback_send_exec_first_policy() {
        assert!(!should_fallback_send("already known"));
        assert!(!should_fallback_send("nonce too low"));
        assert!(should_fallback_send("connection refused"));
    }

    #[test]
    fn cheap_http_is_exported_with_mozilla_ua() {
        let prod = include_str!("wallet.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("wallet.rs production source");
        assert!(prod.contains("pub fn cheap_http"));
        assert!(prod.contains("Mozilla/5.0"));
    }
}
