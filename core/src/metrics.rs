use crate::chain::swaps::SwapEvent;
use crate::scoring::TokenMetrics;
use std::collections::{HashMap, HashSet};

/// NOT internally synchronized: it must be owned by a single task; `record_*`
/// and `snapshot` must all be called from the same owner (the pipeline keeps
/// one accumulator per launch in one async task).
pub struct MetricsAccumulator {
    launch_ts: u64,
    buyers: HashSet<String>,
    funding_sources: HashSet<String>,
    /// True once at least one funding source has been resolved. Funding needs
    /// off-hot-path tx-origin/tracing (M2, see `funding`); until a resolved
    /// edge arrives via `record_funding` this stays false and the scorer zeroes
    /// the sybil-resistance bonus rather than faking diversity — see `scoring`'s
    /// `funding_resolved`.
    funding_resolved: bool,
    // Buyer(originator) -> first-funder edges resolved so far (M2). Feeds the
    // distinct-funder diversity count (via `funding_sources`) and is retained
    // for later bundle-cluster analysis.
    buyer_funding: HashMap<String, String>,
    /// Cumulative meme-token bought per trader (buys only). Used as a live
    /// early-concentration proxy: what share of bought supply the top buyers
    /// hold. This is demand-side concentration, not true holder balances
    /// (transfers/CEX flows are invisible here) — documented on `top10_pct`.
    net_bought: HashMap<String, u128>,
    buy_count: u32,
    sell_count: u32,
    /// Pool in-range liquidity at the first and most recent observed swap; the
    /// trend between them is a best-effort "liquidity growing?" signal.
    first_liquidity: Option<u128>,
    last_liquidity: Option<u128>,
    pub smart_wallets_in_first_10: u32,
}

impl MetricsAccumulator {
    pub fn new(launch_ts: u64) -> Self {
        Self {
            launch_ts,
            buyers: HashSet::new(),
            funding_sources: HashSet::new(),
            funding_resolved: false,
            buyer_funding: HashMap::new(),
            net_bought: HashMap::new(),
            buy_count: 0,
            sell_count: 0,
            first_liquidity: None,
            last_liquidity: None,
            smart_wallets_in_first_10: 0,
        }
    }

    /// Records a buy. Addresses (`buyer` and `funding_src`) are normalized to
    /// lowercase internally to honor the codebase's lowercase-address invariant,
    /// so callers need not pre-normalize.
    pub fn record_buy(&mut self, buyer: &str, funding_src: Option<&str>, _ts: u64) {
        let buyer = buyer.to_ascii_lowercase();
        self.buyers.insert(buyer.clone());
        if let Some(src) = funding_src {
            let src = src.to_ascii_lowercase();
            self.funding_sources.insert(src.clone());
            self.buyer_funding.insert(buyer, src);
            self.funding_resolved = true;
        }
        self.buy_count += 1;
    }

    // NOTE: `seller` is unused for now; when seller dedup lands it must be
    // lowercased at this boundary like `record_buy` does.
    pub fn record_sell(&mut self, _seller: &str, _ts: u64) {
        self.sell_count += 1;
    }

    /// Record a *resolved* funding edge for a buyer (M2). The live swap feed
    /// can't resolve funding synchronously — the true originator + first-funder
    /// need off-hot-path RPC tracing (see `funding`) — so results arrive
    /// asynchronously and are folded in here: the funder joins the diversity
    /// set, and `funding_resolved` flips true so the scorer starts awarding the
    /// sybil-resistance bonus (and rescales for it — see `scoring`). `buyer` is
    /// the true tx originator, not the swap recipient counted in `buyers`; both
    /// are normalized to lowercase. Idempotent per (buyer, funder).
    pub fn record_funding(&mut self, buyer: &str, funder: &str) {
        let funder = funder.to_ascii_lowercase();
        self.funding_sources.insert(funder.clone());
        self.buyer_funding
            .insert(buyer.to_ascii_lowercase(), funder);
        self.funding_resolved = true;
    }

    /// Feed one decoded live swap. Buys add the trader (and their bought
    /// amount) to the crowd/concentration stats; every swap updates the
    /// liquidity trend. Funding sources are NOT resolved from swaps, so the
    /// diversity/sybil signal stays unresolved (see `funding_resolved`).
    pub fn record_swap(&mut self, ev: &SwapEvent, ts: u64) {
        if self.first_liquidity.is_none() {
            self.first_liquidity = Some(ev.active_liquidity);
        }
        self.last_liquidity = Some(ev.active_liquidity);
        if ev.is_buy {
            let trader = ev.trader.to_ascii_lowercase();
            let entry = self.net_bought.entry(trader.clone()).or_insert(0);
            *entry = entry.saturating_add(ev.token_amount);
            self.record_buy(&trader, None, ts);
        } else {
            self.record_sell(&ev.trader, ts);
        }
    }

    /// Share (%) of total bought tokens held by the top 10 buyers. 100.0 when
    /// there is no buy volume yet (maximally concentrated / unknown — the
    /// conservative default). Demand-side proxy; see `net_bought`.
    fn top10_pct(&self) -> f64 {
        let total: u128 = self.net_bought.values().copied().sum();
        if total == 0 {
            return 100.0;
        }
        let mut amounts: Vec<u128> = self.net_bought.values().copied().collect();
        amounts.sort_unstable_by(|a, b| b.cmp(a));
        let top10: u128 = amounts.iter().take(10).copied().sum();
        (top10 as f64 / total as f64) * 100.0
    }

    /// `pool_supply_pct_at_gate` is a static, gate-time input (the safety
    /// gate's verdict), not something this swap-fed accumulator measures
    /// itself — callers thread it through from the `Verdict` for the token
    /// this accumulator is tracking. See `TokenMetrics::pool_supply_pct_at_gate`.
    pub fn snapshot(&self, now_ts: u64, pool_supply_pct_at_gate: Option<u8>) -> TokenMetrics {
        TokenMetrics {
            age_secs: now_ts.saturating_sub(self.launch_ts),
            unique_buyers: self.buyers.len() as u32,
            distinct_funding_sources: self.funding_sources.len() as u32,
            funding_resolved: self.funding_resolved,
            buy_count: self.buy_count,
            sell_count: self.sell_count,
            top10_pct: self.top10_pct(),
            smart_wallets_in_first_10: self.smart_wallets_in_first_10,
            liquidity_growing: matches!(
                (self.first_liquidity, self.last_liquidity),
                (Some(first), Some(last)) if last > first
            ),
            pool_supply_pct_at_gate,
        }
    }
}
