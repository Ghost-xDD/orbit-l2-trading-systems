pub mod fill;
pub mod live;
pub mod pumpswap;
pub mod send;

use async_trait::async_trait;
use solana_sdk::pubkey::Pubkey;

pub use live::{LiveSwapExec, PoolCache};
pub use pumpswap::{
    build_buy_ix, build_sell_ix, min_out_lamports, whole_tokens_to_raw, wsol_ata, PumpSwapCtx,
    DEFAULT_TOKEN_DECIMALS,
};
pub use send::{jito_tip_ix, JitoSender, SendErr, SendTransport};

#[async_trait]
pub trait SwapExec: Send + Sync {
    async fn resolve_pool(&self, mint: Pubkey) -> anyhow::Result<Option<Pubkey>>;
    async fn buy(&self, pool: Pubkey, mint: Pubkey, lamports: u64) -> anyhow::Result<String>;
    async fn sell(
        &self,
        pool: Pubkey,
        mint: Pubkey,
        tokens: u64,
        min_out_lamports: u64,
    ) -> anyhow::Result<String>;
    async fn mark_price(&self, pool: Pubkey) -> anyhow::Result<f64>;
    async fn token_decimals(&self, _mint: Pubkey) -> anyhow::Result<u8> {
        Ok(DEFAULT_TOKEN_DECIMALS)
    }

    /// Whole tokens credited by the last **landed** buy, if the exec parsed them.
    /// `None` → caller may estimate from mark (tests / mock).
    fn last_buy_tokens(&self) -> Option<f64> {
        None
    }

    /// Optional per-send Jito tip. Default ignores tip and calls `sell`.
    async fn sell_with_tip(
        &self,
        pool: Pubkey,
        mint: Pubkey,
        tokens: u64,
        min_out_lamports: u64,
        _tip_lamports: u64,
    ) -> anyhow::Result<String> {
        self.sell(pool, mint, tokens, min_out_lamports).await
    }
}

/// In-memory `SwapExec` for crate tests. Never opens sockets.
pub struct MockExec {
    pub pool: Option<Pubkey>,
    pub buy_sig: String,
    pub sell_sig: String,
    pub mark: f64,
    pub mark_err: bool,
    pub buy_calls: std::sync::Mutex<Vec<(Pubkey, Pubkey, u64)>>,
    pub sell_calls: std::sync::Mutex<Vec<(Pubkey, Pubkey, u64, u64)>>,
}

impl Default for MockExec {
    fn default() -> Self {
        Self {
            pool: None,
            buy_sig: "buy-sig".into(),
            sell_sig: "sell-sig".into(),
            mark: 0.0,
            mark_err: false,
            buy_calls: std::sync::Mutex::new(Vec::new()),
            sell_calls: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl SwapExec for MockExec {
    async fn resolve_pool(&self, _mint: Pubkey) -> anyhow::Result<Option<Pubkey>> {
        Ok(self.pool)
    }

    async fn buy(&self, pool: Pubkey, mint: Pubkey, lamports: u64) -> anyhow::Result<String> {
        self.buy_calls.lock().unwrap().push((pool, mint, lamports));
        Ok(self.buy_sig.clone())
    }

    async fn sell(
        &self,
        pool: Pubkey,
        mint: Pubkey,
        tokens: u64,
        min_out_lamports: u64,
    ) -> anyhow::Result<String> {
        self.sell_calls
            .lock()
            .unwrap()
            .push((pool, mint, tokens, min_out_lamports));
        Ok(self.sell_sig.clone())
    }

    async fn mark_price(&self, _pool: Pubkey) -> anyhow::Result<f64> {
        if self.mark_err {
            anyhow::bail!("mark_price mock error");
        }
        Ok(self.mark)
    }

    async fn token_decimals(&self, _mint: Pubkey) -> anyhow::Result<u8> {
        Ok(DEFAULT_TOKEN_DECIMALS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    #[tokio::test]
    async fn mock_resolve_pool_none_is_skip_signal() {
        let exec = MockExec::default();
        assert!(exec.resolve_pool(pk(1)).await.unwrap().is_none());
        assert!(exec.buy_calls.lock().unwrap().is_empty());
    }
}
