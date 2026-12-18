use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;
use solana_sdk::instruction::Instruction;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::system_instruction;

use crate::constants::JITO_TIPS;
use crate::runtime::RuntimeState;

/// Jito / RPC HTTP timeout so a hung block-engine request can fall back to one RPC.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// Jito first; on `Rejected` one RPC send; then fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendErr {
    Rejected,
    RpcFail,
}

#[async_trait]
pub trait SendTransport: Send + Sync {
    async fn send_jito(&self, tx: &[u8]) -> Result<(), SendErr>;
    async fn send_rpc(&self, tx: &[u8]) -> Result<(), SendErr>;
}

pub struct JitoSender {
    block_engine: String,
    tip_lamports: u64,
    rpc_url: String,
    transport: Arc<dyn SendTransport>,
}

impl JitoSender {
    pub fn new(block_engine: String, tip_lamports: u64, rpc_url: String) -> Self {
        let transport = Arc::new(HttpTransport::new(block_engine.clone(), rpc_url.clone()));
        Self {
            block_engine,
            tip_lamports,
            rpc_url,
            transport,
        }
    }

    pub fn with_transport(
        block_engine: String,
        tip_lamports: u64,
        rpc_url: String,
        transport: Arc<dyn SendTransport>,
    ) -> Self {
        Self {
            block_engine,
            tip_lamports,
            rpc_url,
            transport,
        }
    }

    pub fn tip_lamports(&self) -> u64 {
        self.tip_lamports
    }

    /// Dashboard `/control/tip` writes `RuntimeState`; read it at send time.
    pub fn tip_lamports_from_runtime(rt: &RuntimeState) -> u64 {
        crate::config::lamports(rt.snapshot().jito_tip_sol)
    }

    pub async fn send_bundle(&self, tx: Vec<u8>) -> Result<(), SendErr> {
        match self.transport.send_jito(&tx).await {
            Ok(()) => Ok(()),
            Err(SendErr::Rejected) => self.transport.send_rpc(&tx).await,
            Err(err) => Err(err),
        }
    }

    /// Rebroadcast the **same** signed bytes over RPC. Used when Jito accepted
    /// but the signature has not landed. Does not rebuild or resign.
    pub async fn broadcast_rpc(&self, tx: Vec<u8>) -> Result<(), SendErr> {
        self.transport.send_rpc(&tx).await
    }
}

impl std::fmt::Debug for JitoSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitoSender")
            .field(
                "block_engine",
                &if self.block_engine.is_empty() {
                    "[unset]"
                } else {
                    "[redacted]"
                },
            )
            .field("tip_lamports", &self.tip_lamports)
            .field(
                "rpc_url",
                &if self.rpc_url.is_empty() {
                    "[unset]"
                } else {
                    "[redacted]"
                },
            )
            .finish()
    }
}

pub fn encode_tx_b58(tx: &[u8]) -> String {
    bs58::encode(tx).into_string()
}

pub fn jito_send_bundle_body(tx: &[u8]) -> serde_json::Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "sendBundle",
        "params": [[encode_tx_b58(tx)]],
    })
}

pub fn rpc_send_tx_body(tx: &[u8]) -> serde_json::Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "sendTransaction",
        "params": [
            encode_tx_b58(tx),
            { "encoding": "base58", "skipPreflight": true }
        ],
    })
}

pub fn parse_jito_response(v: &serde_json::Value) -> Result<(), SendErr> {
    if v.get("error").is_some() {
        return Err(SendErr::Rejected);
    }
    if v.get("result").is_some() {
        return Ok(());
    }
    Err(SendErr::Rejected)
}

pub fn parse_rpc_response(v: &serde_json::Value) -> Result<(), SendErr> {
    if v.get("error").is_some() {
        return Err(SendErr::RpcFail);
    }
    if v.get("result").is_some() {
        return Ok(());
    }
    Err(SendErr::RpcFail)
}

fn bundles_endpoint(block_engine: &str) -> String {
    let base = block_engine.trim_end_matches('/');
    if base.ends_with("/bundles") {
        base.to_string()
    } else {
        format!("{base}/api/v1/bundles")
    }
}

struct HttpTransport {
    client: reqwest::Client,
    block_engine: String,
    rpc_url: String,
}

impl HttpTransport {
    fn new(block_engine: String, rpc_url: String) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .expect("reqwest client"),
            block_engine,
            rpc_url,
        }
    }
}

/// SOL transfer to official Jito tip account 0 (same bundle tx or a second `sendBundle` tx).
pub fn jito_tip_ix(from: Pubkey, lamports: u64) -> Instruction {
    let to: Pubkey = JITO_TIPS[0].parse().expect("JITO_TIPS[0]");
    system_instruction::transfer(&from, &to, lamports)
}

pub fn jito_send_bundle_body_many(txs: &[&[u8]]) -> serde_json::Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "sendBundle",
        "params": [txs.iter().map(|tx| encode_tx_b58(tx)).collect::<Vec<_>>()],
    })
}

#[async_trait]
impl SendTransport for HttpTransport {
    async fn send_jito(&self, tx: &[u8]) -> Result<(), SendErr> {
        let url = bundles_endpoint(&self.block_engine);
        let resp = self
            .client
            .post(&url)
            .json(&jito_send_bundle_body(tx))
            .send()
            .await
            .map_err(|_| SendErr::Rejected)?;
        let body: serde_json::Value = resp.json().await.map_err(|_| SendErr::Rejected)?;
        parse_jito_response(&body)
    }

    async fn send_rpc(&self, tx: &[u8]) -> Result<(), SendErr> {
        let resp = self
            .client
            .post(&self.rpc_url)
            .json(&rpc_send_tx_body(tx))
            .send()
            .await
            .map_err(|_| SendErr::RpcFail)?;
        let body: serde_json::Value = resp.json().await.map_err(|_| SendErr::RpcFail)?;
        parse_rpc_response(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ScriptedTransport {
        jito: Result<(), SendErr>,
        rpc: Result<(), SendErr>,
        jito_calls: AtomicUsize,
        rpc_calls: AtomicUsize,
    }

    #[async_trait]
    impl SendTransport for ScriptedTransport {
        async fn send_jito(&self, _tx: &[u8]) -> Result<(), SendErr> {
            self.jito_calls.fetch_add(1, Ordering::SeqCst);
            self.jito
        }

        async fn send_rpc(&self, _tx: &[u8]) -> Result<(), SendErr> {
            self.rpc_calls.fetch_add(1, Ordering::SeqCst);
            self.rpc
        }
    }

    fn sender(
        jito: Result<(), SendErr>,
        rpc: Result<(), SendErr>,
    ) -> (JitoSender, Arc<ScriptedTransport>) {
        let transport = Arc::new(ScriptedTransport {
            jito,
            rpc,
            jito_calls: AtomicUsize::new(0),
            rpc_calls: AtomicUsize::new(0),
        });
        let sender = JitoSender::with_transport(
            "mock://jito".into(),
            1_000_000,
            "mock://rpc".into(),
            transport.clone(),
        );
        (sender, transport)
    }

    #[tokio::test]
    async fn rejected_then_rpc_ok_is_ok() {
        let (sender, t) = sender(Err(SendErr::Rejected), Ok(()));
        assert!(sender.send_bundle(vec![1, 2, 3]).await.is_ok());
        assert_eq!(t.jito_calls.load(Ordering::SeqCst), 1);
        assert_eq!(t.rpc_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn jito_ok_does_not_rpc() {
        let (sender, t) = sender(Ok(()), Err(SendErr::RpcFail));
        assert!(sender.send_bundle(vec![7]).await.is_ok());
        assert_eq!(t.jito_calls.load(Ordering::SeqCst), 1);
        assert_eq!(t.rpc_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn rejected_then_rpc_fail_is_err() {
        let (sender, t) = sender(Err(SendErr::Rejected), Err(SendErr::RpcFail));
        assert!(matches!(
            sender.send_bundle(vec![9]).await,
            Err(SendErr::RpcFail)
        ));
        assert_eq!(t.jito_calls.load(Ordering::SeqCst), 1);
        assert_eq!(t.rpc_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn jito_error_json_is_rejected() {
        let v = serde_json::json!({"error": {"message": "expired"}});
        assert!(matches!(parse_jito_response(&v), Err(SendErr::Rejected)));
    }

    #[test]
    fn jito_json_body_is_send_bundle() {
        let body = jito_send_bundle_body(&[0xde, 0xad]);
        assert_eq!(body["method"], "sendBundle");
        assert_eq!(body["params"][0][0], encode_tx_b58(&[0xde, 0xad]));
        let s = body.to_string();
        assert!(!s.contains("http"), "{s}");
    }

    #[test]
    fn debug_redacts_urls() {
        let (sender, _) = sender(Ok(()), Ok(()));
        let dbg = format!("{sender:?}");
        assert!(!dbg.contains("mock://jito"), "{dbg}");
        assert!(!dbg.contains("mock://rpc"), "{dbg}");
    }

    #[test]
    fn http_timeout_is_in_fallback_window() {
        assert!(HTTP_TIMEOUT.as_secs() >= 3 && HTTP_TIMEOUT.as_secs() <= 8);
        let src = include_str!("send.rs");
        assert!(src.contains("timeout(HTTP_TIMEOUT)"), "{src}");
    }

    #[test]
    fn tip_ix_pays_official_jito_account_zero() {
        let from = Pubkey::new_from_array([1; 32]);
        let ix = jito_tip_ix(from, 1_000_000);
        let tip: Pubkey = JITO_TIPS[0].parse().unwrap();
        assert_eq!(ix.program_id, solana_sdk::system_program::ID);
        assert_eq!(ix.accounts[1].pubkey, tip);
    }

    #[test]
    fn tip_lamports_read_from_current_runtime() {
        let rt = crate::runtime::RuntimeState::boot(0.5, 0.001);
        assert_eq!(JitoSender::tip_lamports_from_runtime(&rt), 1_000_000);
        rt.set_tip(0.002);
        assert_eq!(JitoSender::tip_lamports_from_runtime(&rt), 2_000_000);
    }

    #[test]
    fn send_bundle_body_accepts_tip_as_second_tx() {
        let body = jito_send_bundle_body_many(&[&[1], &[2]]);
        assert_eq!(body["method"], "sendBundle");
        assert_eq!(body["params"][0].as_array().unwrap().len(), 2);
    }
}
