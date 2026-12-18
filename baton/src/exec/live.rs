use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use solana_sdk::bs58;
use solana_sdk::hash::Hash;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::signature::{Keypair, Signer};
use solana_sdk::transaction::Transaction;

use crate::exec::fill::{
    confirm_step, parse_sig_status, parse_token_delta, whole_tokens_from_raw, ConfirmStep,
    SigStatus, CONFIRM_POLL, CONFIRM_TIMEOUT,
};
use crate::exec::pumpswap::{
    build_buy_exact_quote_in_ix, build_sell_base_ix, close_wsol_ix, create_ata_idempotent_ix,
    mark_sol_per_whole_token_oriented, pool_orientation_from_mints, swap_fee_recipient,
    token_2022_program, token_program, wrap_wsol_ixs, PoolOrientation, PumpSwapCtx,
    DEFAULT_TOKEN_DECIMALS, UNSUPPORTED_POOL,
};
use crate::exec::send::{jito_tip_ix, JitoSender};
use crate::exec::SwapExec;
use crate::runtime::RuntimeState;

const TOKEN_ACCOUNT_AMOUNT_OFFSET: usize = 64;
const MINT_DECIMALS_OFFSET: usize = 44;
const PUMPSWAP_POOL_BASE_MINT: usize = 43;
const PUMPSWAP_POOL_QUOTE_MINT: usize = 75;
const PUMPSWAP_POOL_BASE_TOKEN_ACCOUNT: usize = 139;
const PUMPSWAP_POOL_QUOTE_TOKEN_ACCOUNT: usize = 171;
const PUMPSWAP_POOL_COIN_CREATOR: usize = 211;
const PUMPSWAP_POOL_MIN_LEN: usize = 211 + 32;
const GLOBAL_CONFIG_FEE_RECIPIENT_OFFSET: usize = 57;

/// mint → PumpSwap pool, filled from decoded `CreatePool` so resolve stays off the wire
/// on the happy path.
#[derive(Clone, Default)]
pub struct PoolCache {
    inner: Arc<Mutex<HashMap<Pubkey, Pubkey>>>,
}

impl PoolCache {
    pub fn remember(&self, mint: Pubkey, pool: Pubkey) {
        self.inner.lock().expect("pool cache").insert(mint, pool);
    }

    pub fn get(&self, mint: &Pubkey) -> Option<Pubkey> {
        self.inner.lock().expect("pool cache").get(mint).copied()
    }
}

/// Live PumpSwap exec. HTTP JSON-RPC + Jito; constructed only from `main`.
/// Methods open sockets when called — lib tests use `MockExec`.
pub struct LiveSwapExec {
    secret: Option<Vec<u8>>,
    sender: JitoSender,
    rpc_url: String,
    http: reqwest::Client,
    pools: PoolCache,
    runtime: RuntimeState,
    last_buy_tokens: Mutex<Option<f64>>,
}

impl LiveSwapExec {
    pub fn new(
        secret: Option<Vec<u8>>,
        sender: JitoSender,
        rpc_url: String,
        pools: PoolCache,
        runtime: RuntimeState,
    ) -> Self {
        Self {
            secret,
            sender,
            rpc_url,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("reqwest client"),
            pools,
            runtime,
            last_buy_tokens: Mutex::new(None),
        }
    }

    pub fn pools(&self) -> &PoolCache {
        &self.pools
    }

    pub fn wallet_pubkey(&self) -> Option<Pubkey> {
        keypair_from_secret(self.secret.as_deref())
            .ok()
            .map(|k| k.pubkey())
    }

    async fn rpc(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value> {
        if self.rpc_url.trim().is_empty() {
            anyhow::bail!("rpc unset");
        }
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let resp = self
            .http
            .post(&self.rpc_url)
            .json(&body)
            .send()
            .await
            .map_err(crate::url_free_error)
            .context("rpc http")?;
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(crate::url_free_error)
            .context("rpc json")?;
        if let Some(err) = v.get("error") {
            anyhow::bail!("rpc error: {err}");
        }
        Ok(v.get("result").cloned().unwrap_or(serde_json::Value::Null))
    }

    async fn latest_blockhash(&self) -> Result<Hash> {
        let result = self
            .rpc(
                "getLatestBlockhash",
                serde_json::json!([{ "commitment": "confirmed" }]),
            )
            .await?;
        let s = result
            .pointer("/value/blockhash")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing blockhash"))?;
        s.parse().context("parse blockhash")
    }

    async fn account_info(&self, pk: &Pubkey) -> Result<(Vec<u8>, Pubkey)> {
        let result = self
            .rpc(
                "getAccountInfo",
                serde_json::json!([
                    pk.to_string(),
                    { "encoding": "base64", "commitment": "confirmed" }
                ]),
            )
            .await?;
        let data = result
            .pointer("/value/data/0")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing account data"))?;
        let owner: Pubkey = result
            .pointer("/value/owner")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("missing account owner"))?
            .parse()
            .context("parse owner")?;
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .context("account data b64")?;
        Ok((bytes, owner))
    }

    async fn account_data(&self, pk: &Pubkey) -> Result<Vec<u8>> {
        Ok(self.account_info(pk).await?.0)
    }

    async fn load_swap_ctx(&self, pool: Pubkey) -> Result<PumpSwapCtx> {
        let data = self.account_data(&pool).await?;
        if data.len() < PUMPSWAP_POOL_MIN_LEN {
            anyhow::bail!("pool account too short");
        }
        let base_mint = pubkey_at(&data, PUMPSWAP_POOL_BASE_MINT)?;
        let quote_mint = pubkey_at(&data, PUMPSWAP_POOL_QUOTE_MINT)?;
        let (_, base_owner) = self.account_info(&base_mint).await?;
        let (_, quote_owner) = self.account_info(&quote_mint).await?;
        let fee_recipient = self.protocol_fee_recipient().await?;
        Ok(PumpSwapCtx {
            base_mint,
            quote_mint,
            pool_base_ata: pubkey_at(&data, PUMPSWAP_POOL_BASE_TOKEN_ACCOUNT)?,
            pool_quote_ata: pubkey_at(&data, PUMPSWAP_POOL_QUOTE_TOKEN_ACCOUNT)?,
            coin_creator: pubkey_at(&data, PUMPSWAP_POOL_COIN_CREATOR)?,
            protocol_fee_recipient: fee_recipient,
            base_token_program: token_program_for_owner(base_owner)?,
            quote_token_program: token_program_for_owner(quote_owner)?,
        })
    }

    async fn protocol_fee_recipient(&self) -> Result<Pubkey> {
        let data = self
            .account_data(&crate::exec::pumpswap::global_config())
            .await?;
        pubkey_at(&data, GLOBAL_CONFIG_FEE_RECIPIENT_OFFSET)
    }

    async fn mint_decimals_of(&self, mint: Pubkey) -> Result<u8> {
        let data = self.account_data(&mint).await?;
        data.get(MINT_DECIMALS_OFFSET)
            .copied()
            .ok_or_else(|| anyhow!("mint decimals"))
    }

    fn tip_lamports_now(&self) -> u64 {
        JitoSender::tip_lamports_from_runtime(&self.runtime)
    }

    fn with_tip(
        &self,
        user: Pubkey,
        ixs: Vec<solana_sdk::instruction::Instruction>,
    ) -> Vec<solana_sdk::instruction::Instruction> {
        self.with_tip_lamports(user, ixs, self.tip_lamports_now())
    }

    fn with_tip_lamports(
        &self,
        user: Pubkey,
        mut ixs: Vec<solana_sdk::instruction::Instruction>,
        tip: u64,
    ) -> Vec<solana_sdk::instruction::Instruction> {
        if tip > 0 {
            ixs.push(jito_tip_ix(user, tip));
        }
        ixs
    }

    async fn send_ixs(&self, ixs: Vec<solana_sdk::instruction::Instruction>) -> Result<String> {
        let secret = self
            .secret
            .as_deref()
            .ok_or_else(|| anyhow!("hot wallet unset"))?;
        let payer = keypair_from_secret(Some(secret))?;
        let blockhash = self.latest_blockhash().await?;
        let tx =
            Transaction::new_signed_with_payer(&ixs, Some(&payer.pubkey()), &[&payer], blockhash);
        let bytes = bincode::serialize(&tx).context("serialize tx")?;
        self.sender
            .send_bundle(bytes.clone())
            .await
            .map_err(|e| anyhow!("send {e:?}"))?;
        let sig = tx.signatures[0].to_string();
        self.confirm_landed(&sig, &bytes).await?;
        Ok(sig)
    }

    async fn confirm_landed(&self, sig: &str, bytes: &[u8]) -> Result<()> {
        let start = Instant::now();
        let mut rpc_sent = false;
        loop {
            let status = match self.signature_status(sig).await {
                Ok(s) => s,
                Err(_) => None,
            };
            let timed_out = start.elapsed() >= CONFIRM_TIMEOUT;
            match confirm_step(status, rpc_sent, timed_out) {
                ConfirmStep::DoneOk => return Ok(()),
                ConfirmStep::DoneErr => anyhow::bail!("tx failed on chain"),
                ConfirmStep::GiveUp => anyhow::bail!("not landed"),
                ConfirmStep::SendRpc => {
                    let _ = self.sender.broadcast_rpc(bytes.to_vec()).await;
                    rpc_sent = true;
                    tokio::time::sleep(CONFIRM_POLL).await;
                }
                ConfirmStep::Wait => tokio::time::sleep(CONFIRM_POLL).await,
            }
        }
    }

    async fn signature_status(&self, sig: &str) -> Result<Option<SigStatus>> {
        let result = self
            .rpc(
                "getSignatureStatuses",
                serde_json::json!([[sig], { "searchTransactionHistory": true }]),
            )
            .await?;
        Ok(parse_sig_status(&result))
    }

    async fn record_buy_fill(&self, sig: &str, mint: Pubkey, user: Pubkey) {
        let Ok(tx) = self
            .rpc(
                "getTransaction",
                serde_json::json!([
                    sig,
                    {
                        "encoding": "jsonParsed",
                        "commitment": "confirmed",
                        "maxSupportedTransactionVersion": 0
                    }
                ]),
            )
            .await
        else {
            return;
        };
        let Some(raw) = parse_token_delta(&tx, &user.to_string(), &mint.to_string()) else {
            return;
        };
        if raw == 0 {
            return;
        }
        let decimals = self
            .mint_decimals_of(mint)
            .await
            .unwrap_or(DEFAULT_TOKEN_DECIMALS);
        if let Ok(mut slot) = self.last_buy_tokens.lock() {
            *slot = Some(whole_tokens_from_raw(raw, decimals));
        }
    }

    fn pool_orientation_for_meme(ctx: &PumpSwapCtx, mint: Pubkey) -> Result<PoolOrientation> {
        match pool_orientation_from_mints(ctx.base_mint, ctx.quote_mint) {
            PoolOrientation::Canonical if ctx.base_mint == mint => Ok(PoolOrientation::Canonical),
            PoolOrientation::Inverted if ctx.quote_mint == mint => Ok(PoolOrientation::Inverted),
            _ => anyhow::bail!("{UNSUPPORTED_POOL}"),
        }
    }

    async fn sell_with_tip_inner(
        &self,
        pool: Pubkey,
        mint: Pubkey,
        tokens: u64,
        min_out_lamports: u64,
        tip_lamports: u64,
    ) -> Result<String> {
        let user = self
            .wallet_pubkey()
            .ok_or_else(|| anyhow!("hot wallet unset"))?;
        let ctx = self.load_swap_ctx(pool).await?;
        let orientation = Self::pool_orientation_for_meme(&ctx, mint)?;
        let mut ixs = vec![create_ata_idempotent_ix(
            user,
            user,
            crate::exec::pumpswap::wsol_mint(),
            token_program(),
        )];
        ixs.push(create_ata_idempotent_ix(
            user,
            swap_fee_recipient(),
            ctx.quote_mint,
            ctx.quote_token_program,
        ));
        match orientation {
            PoolOrientation::Canonical => {
                ixs.push(build_sell_base_ix(
                    user,
                    pool,
                    tokens,
                    min_out_lamports,
                    &ctx,
                ));
            }
            PoolOrientation::Inverted => {
                // Meme is quote. Spend exact meme quote to buy WSOL base.
                ixs.push(build_buy_exact_quote_in_ix(
                    user,
                    pool,
                    tokens,
                    min_out_lamports,
                    &ctx,
                ));
            }
            PoolOrientation::Unknown => unreachable!("validated orientation"),
        }
        ixs.push(close_wsol_ix(user));
        self.send_ixs(self.with_tip_lamports(user, ixs, tip_lamports))
            .await
    }
}

#[async_trait]
impl SwapExec for LiveSwapExec {
    async fn resolve_pool(&self, mint: Pubkey) -> Result<Option<Pubkey>> {
        Ok(self.pools.get(&mint))
    }

    async fn buy(&self, pool: Pubkey, mint: Pubkey, lamports: u64) -> Result<String> {
        let user = self
            .wallet_pubkey()
            .ok_or_else(|| anyhow!("hot wallet unset"))?;
        let ctx = self.load_swap_ctx(pool).await?;
        let orientation = Self::pool_orientation_for_meme(&ctx, mint)?;
        if let Ok(mut slot) = self.last_buy_tokens.lock() {
            *slot = None;
        }
        let mut ixs = wrap_wsol_ixs(user, lamports);
        let meme_program = match orientation {
            PoolOrientation::Canonical => ctx.base_token_program,
            PoolOrientation::Inverted => ctx.quote_token_program,
            PoolOrientation::Unknown => unreachable!("validated orientation"),
        };
        ixs.push(create_ata_idempotent_ix(user, user, mint, meme_program));
        ixs.push(create_ata_idempotent_ix(
            user,
            swap_fee_recipient(),
            ctx.quote_mint,
            ctx.quote_token_program,
        ));
        match orientation {
            PoolOrientation::Canonical => {
                // Spend WSOL quote and receive meme base.
                ixs.push(build_buy_exact_quote_in_ix(user, pool, lamports, 1, &ctx));
            }
            PoolOrientation::Inverted => {
                // Tx 35uU… proves this path: spend WSOL base via `sell`
                // and receive meme quote.
                ixs.push(build_sell_base_ix(user, pool, lamports, 1, &ctx));
            }
            PoolOrientation::Unknown => unreachable!("validated orientation"),
        }
        ixs.push(close_wsol_ix(user));
        let sig = self.send_ixs(self.with_tip(user, ixs)).await?;
        self.record_buy_fill(&sig, mint, user).await;
        Ok(sig)
    }

    async fn sell(
        &self,
        pool: Pubkey,
        mint: Pubkey,
        tokens: u64,
        min_out_lamports: u64,
    ) -> Result<String> {
        self.sell_with_tip_inner(
            pool,
            mint,
            tokens,
            min_out_lamports,
            self.tip_lamports_now(),
        )
        .await
    }

    async fn sell_with_tip(
        &self,
        pool: Pubkey,
        mint: Pubkey,
        tokens: u64,
        min_out_lamports: u64,
        tip_lamports: u64,
    ) -> Result<String> {
        self.sell_with_tip_inner(pool, mint, tokens, min_out_lamports, tip_lamports)
            .await
    }

    async fn mark_price(&self, pool: Pubkey) -> Result<f64> {
        let data = self.account_data(&pool).await?;
        if data.len() < PUMPSWAP_POOL_MIN_LEN {
            anyhow::bail!("pool account too short");
        }
        let base_mint = pubkey_at(&data, PUMPSWAP_POOL_BASE_MINT)?;
        let quote_mint = pubkey_at(&data, PUMPSWAP_POOL_QUOTE_MINT)?;
        let orientation = pool_orientation_from_mints(base_mint, quote_mint);
        let token_mint = match orientation {
            PoolOrientation::Inverted => quote_mint,
            _ => base_mint,
        };
        let decimals = self
            .mint_decimals_of(token_mint)
            .await
            .unwrap_or(DEFAULT_TOKEN_DECIMALS);
        let base_ata = pubkey_at(&data, PUMPSWAP_POOL_BASE_TOKEN_ACCOUNT)?;
        let quote_ata = pubkey_at(&data, PUMPSWAP_POOL_QUOTE_TOKEN_ACCOUNT)?;
        let base = token_amount(&self.account_data(&base_ata).await?)?;
        let quote = token_amount(&self.account_data(&quote_ata).await?)?;
        mark_sol_per_whole_token_oriented(quote, base, decimals, orientation)
            .ok_or_else(|| anyhow!("zero token reserve"))
    }

    async fn token_decimals(&self, mint: Pubkey) -> Result<u8> {
        Ok(self
            .mint_decimals_of(mint)
            .await
            .unwrap_or(DEFAULT_TOKEN_DECIMALS))
    }

    fn last_buy_tokens(&self) -> Option<f64> {
        self.last_buy_tokens.lock().ok().and_then(|g| *g)
    }
}

pub fn parse_hot_wallet_key(raw: &str) -> Result<Vec<u8>> {
    let raw = raw.trim();
    if raw.is_empty() {
        anyhow::bail!("empty hot wallet key");
    }
    if raw.starts_with('[') {
        let bytes: Vec<u8> = serde_json::from_str(raw).context("hot wallet json")?;
        if bytes.len() < 32 {
            anyhow::bail!("hot wallet json too short");
        }
        return Ok(bytes);
    }
    let bytes = bs58::decode(raw)
        .into_vec()
        .map_err(|e| anyhow!("hot wallet b58: {e}"))?;
    if bytes.len() < 32 {
        anyhow::bail!("hot wallet b58 too short");
    }
    Ok(bytes)
}

/// Official public mainnet JSON-RPC. `getBalance` only — not the paid `RPC_URL`.
pub const PUBLIC_SOL_RPC: &str = "https://api.mainnet-beta.solana.com";
const WALLET_SOL_POLL: Duration = Duration::from_secs(15);

pub fn parse_get_balance_lamports(v: &serde_json::Value) -> Option<u64> {
    v.pointer("/result/value").and_then(|x| x.as_u64())
}

pub fn format_sol(lamports: u64) -> String {
    format!("{:.4}", lamports as f64 / 1_000_000_000.0)
}

pub async fn fetch_wallet_sol(rpc_url: &str, pk: &Pubkey) -> Result<String> {
    if rpc_url.trim().is_empty() {
        anyhow::bail!("rpc unset");
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "getBalance",
        "params": [pk.to_string()],
    });
    let resp = client
        .post(rpc_url)
        .json(&body)
        .send()
        .await
        .map_err(crate::url_free_error)?;
    let v: serde_json::Value = resp.json().await.map_err(crate::url_free_error)?;
    let lamports = parse_get_balance_lamports(&v).ok_or_else(|| anyhow!("missing balance"))?;
    Ok(format_sol(lamports))
}

/// Poll public `getBalance` (~4 req/min). Failures keep the last value.
pub fn spawn_wallet_sol_poller(pk: Pubkey, slot: Arc<Mutex<String>>) {
    tokio::spawn(async move {
        loop {
            match fetch_wallet_sol(PUBLIC_SOL_RPC, &pk).await {
                Ok(sol) => {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = sol;
                    }
                }
                Err(_) => {}
            }
            tokio::time::sleep(WALLET_SOL_POLL).await;
        }
    });
}

fn keypair_from_secret(secret: Option<&[u8]>) -> Result<Keypair> {
    let bytes = secret.ok_or_else(|| anyhow!("hot wallet unset"))?;
    let mut arr = [0u8; 64];
    if bytes.len() == 64 {
        arr.copy_from_slice(bytes);
    } else if bytes.len() == 32 {
        arr[..32].copy_from_slice(bytes);
    } else {
        anyhow::bail!("hot wallet must be 32 or 64 bytes");
    }
    Keypair::try_from(&arr[..]).map_err(|e| anyhow!("keypair: {e}"))
}

fn pubkey_at(data: &[u8], off: usize) -> Result<Pubkey> {
    let slice = data
        .get(off..off + 32)
        .ok_or_else(|| anyhow!("pubkey slice"))?;
    Pubkey::try_from(slice).map_err(|_| anyhow!("pubkey bytes"))
}

fn token_program_for_owner(owner: Pubkey) -> Result<Pubkey> {
    if owner == token_program() {
        Ok(token_program())
    } else if owner == token_2022_program() {
        Ok(token_2022_program())
    } else {
        anyhow::bail!("unsupported token program")
    }
}

fn token_amount(data: &[u8]) -> Result<u64> {
    let slice = data
        .get(TOKEN_ACCOUNT_AMOUNT_OFFSET..TOKEN_ACCOUNT_AMOUNT_OFFSET + 8)
        .ok_or_else(|| anyhow!("token amount"))?;
    Ok(u64::from_le_bytes(slice.try_into().expect("8 bytes")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hot_wallet_json_and_b58_round_trip() {
        let kp = Keypair::new();
        let bytes = kp.to_bytes();
        let json = serde_json::to_string(&bytes.to_vec()).unwrap();
        let parsed = parse_hot_wallet_key(&json).unwrap();
        assert_eq!(parsed, bytes);
        let b58 = bs58::encode(&bytes).into_string();
        let parsed_b58 = parse_hot_wallet_key(&b58).unwrap();
        assert_eq!(parsed_b58, bytes);
        assert!(parse_hot_wallet_key("").is_err());
    }

    #[test]
    fn public_sol_rpc_is_official_mainnet_not_a_paid_provider() {
        assert_eq!(PUBLIC_SOL_RPC, "https://api.mainnet-beta.solana.com");
        let lower = PUBLIC_SOL_RPC.to_ascii_lowercase();
        assert!(!lower.contains("alchemy"));
        assert!(!lower.contains("helius"));
        assert!(!lower.contains("quicknode"));
    }

    #[test]
    fn parse_get_balance_json_reads_lamports() {
        let v = serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"context":{"slot":1},"value":1_500_000_000u64}});
        assert_eq!(parse_get_balance_lamports(&v), Some(1_500_000_000));
        assert_eq!(format_sol(1_500_000_000), "1.5000");
        assert_eq!(
            parse_get_balance_lamports(&serde_json::json!({"error": "nope"})),
            None
        );
    }

    #[test]
    fn pool_cache_remember_is_in_memory_only() {
        let cache = PoolCache::default();
        let mint = Pubkey::new_unique();
        let pool = Pubkey::new_unique();
        cache.remember(mint, pool);
        assert_eq!(cache.get(&mint), Some(pool));
        assert!(cache.get(&Pubkey::new_unique()).is_none());
    }
}
