use std::collections::{HashMap, HashSet};

use crate::clip::{self, Seen};
use crate::decode::{
    quote_is_currency0, quote_per_token, read_initialize, read_swap, Log, PONS_HOOK, PoolKey,
};
use crate::fire::{decide_click, on_buy_landed, on_buy_missed, on_fire, on_sell_landed, on_sell_missed};
use crate::live::{in_scoring_window, pool_ids_in_payload, wait_blocks};
use crate::page::{render, Bag, Page};
use crate::preset::Preset;
use crate::score::score_pool;
use crate::swap::{Side, Swap};

pub struct Engine {
    pub preset: Preset,
    pub bag: Bag,
    head: u64,
    quotes: Vec<[u8; 20]>,
    usd_per_raw: f64,
    pools: HashMap<[u8; 32], PoolState>,
    swaps: HashMap<[u8; 32], Vec<Swap>>,
    touched: HashMap<[u8; 32], u64>,
    legs: HashMap<[u8; 32], Seen>,
    /// USDG → quote hops we have already decoded or read off a pool key.
    links: HashMap<([u8; 20], [u8; 20]), mirror::types::Hop>,
    weth_sqrt: Option<alloy::primitives::U256>,
    /// `(block, sqrtPriceX96)` for the USDG/WETH pool, in block order.
    weth_prices: Vec<(u64, alloy::primitives::U256)>,
    /// Swaps on that pool have been read through this block. A buy past it stays unscored.
    weth_priced_through: u64,
    eth_buys: Vec<([u8; 32], usize, u128, u64)>,
    ranges: HashMap<[u8; 32], HashMap<(i32, i32), i128>>,
    sqrts: HashMap<[u8; 32], alloy::primitives::U256>,
    /// (pool, tx) already on the tape. A zero hash is a test row and is not recorded.
    prints: HashSet<([u8; 32], [u8; 32])>,
    feed_up: bool,
    load: TapeLoad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapeLoad {
    Running,
    Finished,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeskStatus {
    pub head: u64,
    pub feed_up: bool,
    pub load: TapeLoad,
    pub eth_usd: Option<String>,
    pub eth_block: Option<u64>,
    pub waiting_on_eth: bool,
}

impl DeskStatus {
    pub fn settled() -> Self {
        Self {
            head: 0,
            feed_up: false,
            load: TapeLoad::Finished,
            eth_usd: None,
            eth_block: None,
            waiting_on_eth: false,
        }
    }

    pub fn running() -> Self {
        Self {
            load: TapeLoad::Running,
            ..Self::settled()
        }
    }

    pub fn failed() -> Self {
        Self {
            load: TapeLoad::Failed,
            ..Self::settled()
        }
    }
}

#[derive(Clone)]
struct PoolState {
    key: PoolKey,
    symbol: String,
    liquidity_usd: f64,
    quote_is_0: bool,
}

impl Engine {
    pub fn desk() -> Self {
        let mut engine = Self::new(crate::live::spend_quotes(), 0.0);
        engine.load = TapeLoad::Running;
        engine
    }

    pub fn has_pool(&self, id: &[u8; 32]) -> bool {
        self.pools.contains_key(id)
    }

    pub fn new(quotes: Vec<[u8; 20]>, usd_per_raw: f64) -> Self {
        Self {
            preset: Preset::Usd600,
            bag: Bag::Flat,
            head: 0,
            quotes,
            usd_per_raw,
            pools: HashMap::new(),
            swaps: HashMap::new(),
            touched: HashMap::new(),
            legs: HashMap::new(),
            links: HashMap::new(),
            weth_sqrt: None,
            weth_prices: Vec::new(),
            weth_priced_through: 0,
            eth_buys: Vec::new(),
            ranges: HashMap::new(),
            sqrts: HashMap::new(),
            prints: HashSet::new(),
            feed_up: false,
            load: TapeLoad::Finished,
        }
    }

    pub fn note_feed(&mut self, up: bool) {
        self.feed_up = up;
    }

    pub fn note_load(&mut self, load: TapeLoad) {
        self.load = load;
    }

    pub fn desk_status(&self) -> DeskStatus {
        let (eth_usd, eth_block) = match self.weth_prices.last() {
            Some((block, sqrt)) => (eth_dollars(*sqrt), Some(*block)),
            None => (None, None),
        };
        DeskStatus {
            head: self.head,
            feed_up: self.feed_up,
            load: self.load,
            eth_usd,
            eth_block,
            waiting_on_eth: !self.eth_buys.is_empty(),
        }
    }

    pub fn apply_weth_swaps(&mut self, body: &str, through: u64) {
        let topic = crate::money::v3_swap_topic();
        let pool: [u8; 20] = crate::money::WETH_USDG_V3.into();
        for row in crate::live::warm_rows(body) {
            if row.log.address != pool || row.log.topics.first() != Some(&topic) {
                continue;
            }
            if let Some(sqrt) = crate::money::sqrt_price_x96(&row.log.data) {
                self.weth_prices.push((row.block, sqrt));
            }
        }
        self.weth_prices.sort_by_key(|(block, _)| *block);
        self.weth_priced_through = self.weth_priced_through.max(through);
        self.weth_sqrt = self.weth_prices.last().map(|(_, sqrt)| *sqrt);
        self.reprice_eth();
        self.refresh_depth();
    }

    fn sqrt_at(&self, block: u64) -> Option<alloy::primitives::U256> {
        if self.weth_priced_through < block {
            return None;
        }
        self.weth_prices.iter().rev().find(|(at, _)| *at <= block).map(|(_, sqrt)| *sqrt)
    }

    fn dollars_at(&self, spend: [u8; 20], raw: u128, block: u64) -> (f64, bool) {
        let sqrt = if spend == <[u8; 20]>::from(mirror::types::WETH) || spend == [0u8; 20] {
            self.sqrt_at(block)
        } else {
            self.weth_sqrt
        };
        crate::money::print_dollars(spend, raw, sqrt, self.usd_per_raw)
    }

    fn reprice_eth(&mut self) {
        let pending = std::mem::take(&mut self.eth_buys);
        let mut still = Vec::new();
        for (pool, index, wei, block) in pending {
            let Some(sqrt) = self.sqrt_at(block) else {
                still.push((pool, index, wei, block));
                continue;
            };
            let (dollars, sized) = crate::money::print_dollars(<[u8; 20]>::from(mirror::types::WETH), wei, Some(sqrt), 0.0);
            if sized {
                if let Some(row) = self.swaps.get_mut(&pool).and_then(|rows| rows.get_mut(index)) {
                    row.quote_usd = dollars;
                    row.sized = true;
                }
            } else {
                still.push((pool, index, wei, block));
            }
        }
        self.eth_buys = still;
    }

    pub fn note_sqrt(&mut self, pool: [u8; 32], sqrt_price_x96: alloy::primitives::U256) {
        self.sqrts.insert(pool, sqrt_price_x96);
    }

    pub fn apply_modify_logs(&mut self, body: &str) {
        for row in crate::live::warm_rows(body) {
            let Some(change) = crate::money::read_modify_liquidity(&row.log) else {
                continue;
            };
            let slot = self.ranges.entry(change.pool).or_default().entry((change.tick_lower, change.tick_upper)).or_insert(0);
            *slot = slot.saturating_add(change.delta);
        }
        self.refresh_depth();
    }

    fn refresh_depth(&mut self) {
        let pools: Vec<[u8; 32]> = self.ranges.keys().copied().collect();
        for id in pools {
            let Some(sqrt) = self.sqrts.get(&id).copied() else {
                continue;
            };
            let Some(state) = self.pools.get(&id).cloned() else {
                continue;
            };
            let Some(ranges) = self.ranges.get(&id) else {
                continue;
            };
            let mut quote_raw: u128 = 0;
            for ((lower, upper), liquidity) in ranges {
                if *liquidity <= 0 {
                    continue;
                }
                let Some((amount0, amount1)) = crate::money::amounts_for_liquidity(*liquidity as u128, *lower, *upper, sqrt) else {
                    continue;
                };
                quote_raw = quote_raw.saturating_add(if state.quote_is_0 { amount0 } else { amount1 });
            }
            let quote = if state.quote_is_0 { state.key.currency0 } else { state.key.currency1 };
            let (dollars, sized) = crate::money::print_dollars(quote, quote_raw, self.weth_sqrt, 0.0);
            if sized {
                self.set_liquidity(id, dollars);
            }
        }
    }

    pub fn catch_up(&mut self, head: u64) {
        self.head = self.head.max(head);
    }

    pub fn ingest_feed_tx(&mut self, block: u64, tx: &mirror::types::FeedTx) {
        self.head = self.head.max(block);
        let hash: [u8; 32] = tx.tx_hash.into();
        for seen in clip::seen_from_tx(tx) {
            self.note_seen(block, seen, hash);
        }
    }

    fn note_seen(&mut self, block: u64, seen: Seen, tx: [u8; 32]) {
        for hop in &seen.hops {
            self.remember(hop);
        }
        let id = seen.pool;
        if tx != [0u8; 32] && !self.prints.insert((id, tx)) {
            self.touched.insert(id, block);
            return;
        }
        let symbol = short_token(&seen.token);
        self.pools.entry(id).or_insert_with(|| PoolState {
            key: PoolKey {
                id,
                currency0: [0u8; 20],
                currency1: [0u8; 20],
                hooks: PONS_HOOK,
                fee: seen.fee,
                tick_spacing: seen.tick_spacing,
            },
            symbol: symbol.clone(),
            liquidity_usd: 0.0,
            quote_is_0: false,
        });
        let liquidity = self.pools.get(&id).map(|p| p.liquidity_usd).unwrap_or(0.0);
        let symbol = self.pools.get(&id).map(|p| p.symbol.clone()).unwrap_or(symbol);
        let (quote_usd, sized) = self.dollars_at(seen.spend, seen.spend_raw, block);
        self.swaps.entry(id).or_default().push(Swap {
            pool: hex_id(&id),
            symbol,
            block,
            trader: seen.trader.to_string(),
            side: seen.side,
            quote_usd,
            price: 1.0,
            liquidity_usd: liquidity,
            hook_is_pons: true,
            sized,
        });
        if seen.spend == <[u8; 20]>::from(mirror::types::WETH) || seen.spend == [0u8; 20] {
            let index = self.swaps.get(&id).map(|rows| rows.len() - 1).unwrap_or(0);
            self.eth_buys.push((id, index, seen.spend_raw, block));
        }
        self.touched.insert(id, block);
        self.legs.insert(id, seen);
    }

    pub fn roundtrip(
        &self,
        symbol: &str,
        usd: u64,
        ctx: &mirror::types::EncodeCtx,
    ) -> Result<mirror::types::Call, ()> {
        let seen = self.funded(self.leg_for(symbol)?)?;
        clip::roundtrip_call(&seen, usd, 1, ctx)
    }

    pub fn sell_call(
        &self,
        symbol: &str,
        token_raw: alloy::primitives::U256,
        ctx: &mirror::types::EncodeCtx,
    ) -> Result<mirror::types::Call, ()> {
        let seen = self.funded(self.leg_for(symbol)?)?;
        clip::sell_call(&seen, token_raw, 1, ctx)
    }

    pub fn ingest_frames(&mut self, text: &str) -> usize {
        let mut n = 0;
        for frame in mirror::feed::parse_feed_frame(text) {
            let block = frame.block_number.unwrap_or(frame.sequence);
            for payload in frame.payloads {
                let Some(recovered) = mirror::recover::recover_one(&payload) else {
                    continue;
                };
                let Some(to) = recovered.to else {
                    continue;
                };
                let tx = mirror::types::FeedTx {
                    tx_hash: recovered.tx_hash,
                    from: recovered.from,
                    to,
                    value: recovered.value,
                    input: recovered.input,
                };
                let before = self.swaps.values().map(|rows| rows.len()).sum::<usize>();
                self.ingest_feed_tx(block, &tx);
                n += self.swaps.values().map(|rows| rows.len()).sum::<usize>() - before;
            }
        }
        n
    }

    pub fn warm(
        &mut self,
        body: &str,
        senders: &std::collections::HashMap<[u8; 32], String>,
    ) -> usize {
        let mut n = 0;
        for row in crate::live::warm_rows(body) {
            if crate::decode::read_initialize(&row.log).is_some() {
                self.ingest_tx(row.block, "", &row.log, [0u8; 32]);
                n += 1;
                continue;
            }
            let Some(trader) = senders.get(&row.tx) else {
                continue;
            };
            self.ingest_tx(row.block, trader, &row.log, row.tx);
            n += 1;
        }
        n
    }

    pub fn signed_buy(
        &self,
        symbol: &str,
        usd: u64,
        ctx: &mirror::types::EncodeCtx,
        call_body: &str,
        quiet_broken: bool,
        signer: &alloy::signers::local::PrivateKeySigner,
        nonce: u64,
    ) -> Result<Vec<u8>, ()> {
        if quiet_broken || !crate::live::call_passes(call_body, 0) {
            return Err(());
        }
        let seen = self.funded(self.leg_for(symbol)?)?;
        let call = clip::buy_call(&seen, usd, 1, ctx)?;
        Ok(clip::sign(signer, nonce, &call))
    }

    pub fn signed_sell(
        &self,
        symbol: &str,
        token_raw: alloy::primitives::U256,
        ctx: &mirror::types::EncodeCtx,
        signer: &alloy::signers::local::PrivateKeySigner,
        nonce: u64,
    ) -> Result<Vec<u8>, ()> {
        if crate::live::sell_step(&self.bag, self.head) != crate::live::SellStep::Submit {
            return Err(());
        }
        let call = self.sell_call(symbol, token_raw, ctx)?;
        Ok(clip::sign(signer, nonce, &call))
    }

    fn leg_for(&self, symbol: &str) -> Result<&Seen, ()> {
        self.legs
            .values()
            .find(|seen| short_token(&seen.token) == symbol)
            .ok_or(())
    }

    fn funded(&self, seen: &Seen) -> Result<Seen, ()> {
        let known: Vec<_> = self.links.values().cloned().collect();
        let mut seen = seen.clone();
        seen.hops = clip::usdg_buy_hops(&seen, &known).ok_or(())?;
        seen.spend = <[u8; 20]>::from(mirror::types::USDG);
        Ok(seen)
    }

    fn remember(&mut self, hop: &mirror::types::Hop) {
        if hop.token_in != mirror::types::USDG {
            return;
        }
        let tin: [u8; 20] = hop.token_in.into();
        let tout: [u8; 20] = hop.token_out.into();
        self.links.insert((tin, tout), hop.clone());
    }

    fn remember_pool(&mut self, key: &PoolKey) {
        let usdg: [u8; 20] = mirror::types::USDG.into();
        let other = if key.currency0 == usdg {
            key.currency1
        } else if key.currency1 == usdg {
            key.currency0
        } else {
            return;
        };
        self.remember(&mirror::types::Hop {
            command_type: 2,
            token_in: mirror::types::USDG,
            token_out: alloy::primitives::Address::from(other),
            fee: key.fee,
            tick_spacing: key.tick_spacing,
            hooks: alloy::primitives::Address::from(key.hooks),
            payer: alloy::primitives::Address::ZERO,
            pool_manager: mirror::types::POOL_MANAGER,
            execute_in_phase2: true,
        });
    }

    /// A Direct payload is not a Swap log. A known pool id in it still breaks the quiet arm.
    pub fn touch_payload(&mut self, block: u64, payload: &[u8]) {
        self.head = self.head.max(block);
        let ids: Vec<[u8; 32]> = self.pools.keys().copied().collect();
        for id in pool_ids_in_payload(payload, &ids) {
            let slot = self.touched.entry(id).or_insert(0);
            *slot = (*slot).max(block);
        }
    }

    pub fn set_liquidity(&mut self, pool: [u8; 32], usd: f64) {
        if let Some(state) = self.pools.get_mut(&pool) {
            state.liquidity_usd = usd;
            if let Some(rows) = self.swaps.get_mut(&pool) {
                for row in rows {
                    row.liquidity_usd = usd;
                }
            }
        }
    }

    pub fn ingest(&mut self, block: u64, trader: &str, log: &Log) {
        self.ingest_tx(block, trader, log, [0u8; 32]);
    }

    fn ingest_tx(&mut self, block: u64, trader: &str, log: &Log, tx: [u8; 32]) {
        self.head = self.head.max(block);
        if let Some(key) = read_initialize(log) {
            if key.hooks != PONS_HOOK {
                return;
            }
            let Some(quote_is_0) = quote_is_currency0(&key, &self.quotes) else {
                return;
            };
            let token = if quote_is_0 { key.currency1 } else { key.currency0 };
            self.pools.insert(
                key.id,
                PoolState {
                    symbol: short_token(&token),
                    key: key.clone(),
                    liquidity_usd: 0.0,
                    quote_is_0,
                },
            );
            self.remember_pool(&key);
            return;
        }
        let Some(id) = log.topics.get(1).copied() else {
            return;
        };
        let Some(pool) = self.pools.get(&id).cloned() else {
            return;
        };
        if tx != [0u8; 32] && !self.prints.insert((id, tx)) {
            self.touched.insert(id, block);
            return;
        }
        let Some(leg) = read_swap(log, &pool.key, pool.quote_is_0) else {
            return;
        };
        let (side, raw) = match leg {
            crate::decode::Leg::Buy { quote_raw } => (Side::Buy, quote_raw),
            crate::decode::Leg::Sell { quote_raw } => (Side::Sell, quote_raw),
        };
        let spend = if pool.quote_is_0 { pool.key.currency0 } else { pool.key.currency1 };
        let token = if pool.quote_is_0 { pool.key.currency1 } else { pool.key.currency0 };
        let (quote_usd, sized) = self.dollars_at(spend, raw, block);
        self.swaps.entry(id).or_default().push(Swap {
            pool: hex_id(&id),
            symbol: pool.symbol.clone(),
            block,
            trader: trader.into(),
            side,
            quote_usd,
            price: quote_per_token(&log.data, pool.quote_is_0).unwrap_or(1.0),
            liquidity_usd: pool.liquidity_usd,
            hook_is_pons: true,
            sized,
        });
        if spend == <[u8; 20]>::from(mirror::types::WETH) || spend == [0u8; 20] {
            let index = self.swaps.get(&id).map(|rows| rows.len() - 1).unwrap_or(0);
            self.eth_buys.push((id, index, raw, block));
        }
        if !self.legs.contains_key(&id) && crate::live::spend_asset(&spend) {
            self.legs.insert(
                id,
                Seen {
                    pool: id,
                    token,
                    spend,
                    side,
                    spend_raw: raw,
                    trader: trader.parse().unwrap_or(alloy::primitives::Address::ZERO),
                    fee: pool.key.fee,
                    tick_spacing: pool.key.tick_spacing,
                    hops: Vec::new(),
                },
            );
        }
    }

    pub fn head(&self) -> u64 {
        self.head
    }

    pub fn token_of(&self, symbol: &str) -> Option<[u8; 20]> {
        self.leg_for(symbol).ok().map(|seen| seen.token)
    }

    pub fn swaps_traded_by(&self, trader: &str) -> Option<u64> {
        self.swaps
            .values()
            .flatten()
            .filter(|row| row.trader == trader && row.side == crate::swap::Side::Buy)
            .map(|row| row.block)
            .max()
    }

    pub fn last_block(&self, symbol: &str) -> u64 {
        self.swaps
            .values()
            .flatten()
            .filter(|row| row.symbol == symbol)
            .map(|row| row.block)
            .max()
            .unwrap_or(0)
    }

    pub fn page(&self) -> Page {
        let mut cards = Vec::new();
        for (id, rows) in &self.swaps {
            let rows: Vec<Swap> = rows
                .iter()
                .filter(|row| in_scoring_window(row.block, self.head))
                .cloned()
                .collect();
            if let Some(mut card) = score_pool(&rows, self.preset, self.head) {
                let last = rows.last().map(|row| row.block).unwrap_or(0);
                let activity = last.max(self.touched.get(id).copied().unwrap_or(0));
                card.wait_blocks = wait_blocks(activity, self.head);
                cards.push(card);
            }
        }
        render(self.preset, &cards, self.bag.clone())
    }

    pub fn tape_mark(&self) -> crate::live::TapeMark {
        crate::live::TapeMark {
            head: self.head,
            pools: self.pools.keys().copied().collect(),
        }
    }

    /// Cursor, pool keys, legs, and rows. The next boot fills only the gap after `head`.
    pub fn tape_json(&self) -> String {
        let pools: Vec<_> = self
            .pools
            .iter()
            .map(|(id, pool)| {
                serde_json::json!({
                    "id": hex32(id),
                    "c0": hex20(&pool.key.currency0),
                    "c1": hex20(&pool.key.currency1),
                    "hooks": hex20(&pool.key.hooks),
                    "fee": pool.key.fee,
                    "tick": pool.key.tick_spacing,
                    "liq": pool.liquidity_usd,
                    "q0": pool.quote_is_0,
                    "symbol": pool.symbol,
                })
            })
            .collect();
        let legs: Vec<_> = self
            .legs
            .values()
            .map(|seen| {
                serde_json::json!({
                    "pool": hex32(&seen.pool),
                    "token": hex20(&seen.token),
                    "spend": hex20(&seen.spend),
                    "side": if seen.side == Side::Buy { "buy" } else { "sell" },
                    "raw": seen.spend_raw.to_string(),
                    "trader": seen.trader.to_string(),
                    "fee": seen.fee,
                    "tick": seen.tick_spacing,
                    "hops": seen.hops.iter().map(hop_json).collect::<Vec<_>>(),
                })
            })
            .collect();
        let mut swaps = Vec::new();
        for (id, rows) in &self.swaps {
            for row in rows {
                swaps.push(serde_json::json!({
                    "id": hex32(id),
                    "block": row.block,
                    "trader": row.trader,
                    "side": if row.side == Side::Buy { "buy" } else { "sell" },
                    "usd": row.quote_usd,
                    "price": row.price,
                    "liq": row.liquidity_usd,
                }));
            }
        }
        let seen: Vec<_> = self.prints.iter().map(|(id, tx)| format!("{}{}", hex32(id), hex32(tx))).collect();
        let links: Vec<_> = self.links.values().map(hop_json).collect();
        let touch: Vec<_> = self
            .touched
            .iter()
            .map(|(id, block)| serde_json::json!({"id": hex32(id), "block": block}))
            .collect();
        serde_json::json!({
            "v": 1,
            "head": self.head,
            "pools": pools,
            "legs": legs,
            "swaps": swaps,
            "seen": seen,
            "touch": touch,
            "links": links,
        })
        .to_string()
    }

    /// Replaces the tape. A bad file leaves this engine unchanged.
    pub fn load_tape_json(&mut self, text: &str) -> Option<crate::live::TapeMark> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        if v.get("v")?.as_u64()? != 1 {
            return None;
        }
        let head = v.get("head")?.as_u64()?;
        let mut pools = HashMap::new();
        for row in v.get("pools")?.as_array()? {
            let id = hex_fixed32(row.get("id")?.as_str()?)?;
            pools.insert(
                id,
                PoolState {
                    key: PoolKey {
                        id,
                        currency0: hex_fixed20(row.get("c0")?.as_str()?)?,
                        currency1: hex_fixed20(row.get("c1")?.as_str()?)?,
                        hooks: hex_fixed20(row.get("hooks")?.as_str()?)?,
                        fee: row.get("fee")?.as_u64()? as u32,
                        tick_spacing: row.get("tick")?.as_i64()? as i32,
                    },
                    symbol: row.get("symbol")?.as_str()?.to_string(),
                    liquidity_usd: row.get("liq")?.as_f64()?,
                    quote_is_0: row.get("q0")?.as_bool()?,
                },
            );
        }
        let mut legs = HashMap::new();
        for row in v.get("legs")?.as_array()? {
            let pool = hex_fixed32(row.get("pool")?.as_str()?)?;
            let side = match row.get("side")?.as_str()? {
                "buy" => Side::Buy,
                "sell" => Side::Sell,
                _ => return None,
            };
            legs.insert(
                pool,
                Seen {
                    pool,
                    token: hex_fixed20(row.get("token")?.as_str()?)?,
                    spend: hex_fixed20(row.get("spend")?.as_str()?)?,
                    side,
                    spend_raw: row.get("raw")?.as_str()?.parse().ok()?,
                    trader: row.get("trader")?.as_str()?.parse().ok()?,
                    fee: row.get("fee")?.as_u64()? as u32,
                    tick_spacing: row.get("tick")?.as_i64()? as i32,
                    hops: hops_from(row.get("hops"))?,
                },
            );
        }
        let mut swaps: HashMap<[u8; 32], Vec<Swap>> = HashMap::new();
        for row in v.get("swaps")?.as_array()? {
            let id = hex_fixed32(row.get("id")?.as_str()?)?;
            let symbol = pools.get(&id)?.symbol.clone();
            let side = match row.get("side")?.as_str()? {
                "buy" => Side::Buy,
                "sell" => Side::Sell,
                _ => return None,
            };
            swaps.entry(id).or_default().push(Swap {
                pool: hex_id(&id),
                symbol,
                block: row.get("block")?.as_u64()?,
                trader: row.get("trader")?.as_str()?.to_string(),
                side,
                quote_usd: row.get("usd")?.as_f64()?,
                price: row.get("price")?.as_f64()?,
                liquidity_usd: row.get("liq")?.as_f64()?,
                hook_is_pons: true,
                sized: row.get("sized").and_then(|v| v.as_bool()).unwrap_or(true),
            });
        }
        let mut prints = HashSet::new();
        for item in v.get("seen")?.as_array()? {
            let text = item.as_str()?;
            if text.len() != 128 {
                return None;
            }
            prints.insert((hex_fixed32(&text[..64])?, hex_fixed32(&text[64..])?));
        }
        let mut touched = HashMap::new();
        for row in v.get("touch")?.as_array()? {
            touched.insert(hex_fixed32(row.get("id")?.as_str()?)?, row.get("block")?.as_u64()?);
        }
        let mut links = HashMap::new();
        if let Some(rows) = v.get("links").and_then(|row| row.as_array()) {
            for row in rows {
                let hop = hop_from(row)?;
                let tin: [u8; 20] = hop.token_in.into();
                let tout: [u8; 20] = hop.token_out.into();
                links.insert((tin, tout), hop);
            }
        }
        self.head = head;
        self.pools = pools;
        self.legs = legs;
        self.swaps = swaps;
        self.prints = prints;
        self.touched = touched;
        self.links = links;
        Some(self.tape_mark())
    }

    /// The buy-then-sell call and the quote-currency submit path are not armed.
    /// A click cannot open a bag or broadcast.
    pub fn fire_request(&mut self, symbol: &str) -> Result<(), ()> {
        let _ = symbol;
        Err(())
    }

    pub fn click(&mut self, symbol: &str, call_ok: bool, quiet_broken: bool) -> Result<(), ()> {
        let call = decide_click(quiet_broken, call_ok);
        self.bag = on_fire(self.bag.clone(), symbol, call)?;
        Ok(())
    }

    pub fn buy_landed(&mut self, block: u64) {
        self.bag = on_buy_landed(self.bag.clone(), block);
    }

    pub fn buy_missed(&mut self) {
        self.bag = on_buy_missed(self.bag.clone());
    }

    pub fn sell_missed(&mut self) {
        self.bag = on_sell_missed(self.bag.clone());
    }

    pub fn sell_landed(&mut self) {
        self.bag = on_sell_landed(self.bag.clone());
    }

    pub fn direct_feed_url(token: &str) -> Result<String, ()> {
        mirror::url::direct_feed_url(token).map_err(|_| ())
    }
}

fn eth_dollars(sqrt: alloy::primitives::U256) -> Option<String> {
    let micros = crate::money::usdg_micros_for_weth(1_000_000_000_000_000_000, sqrt)?;
    let whole = micros / 1_000_000;
    if whole == 0 {
        return None;
    }
    let digits = whole.to_string();
    let mut out = String::from("$");
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    Some(out)
}

fn short_token(token: &[u8; 20]) -> String {
    let hex = crate::decode::hex_addr(token);
    format!("t{}", &hex[hex.len() - 4..])
}

fn hop_json(hop: &mirror::types::Hop) -> serde_json::Value {
    serde_json::json!({
        "ct": hop.command_type,
        "tin": hex20(&hop.token_in.into()),
        "tout": hex20(&hop.token_out.into()),
        "fee": hop.fee,
        "tick": hop.tick_spacing,
        "hooks": hex20(&hop.hooks.into()),
        "payer": hex20(&hop.payer.into()),
        "pm": hex20(&hop.pool_manager.into()),
        "p2": hop.execute_in_phase2,
    })
}

fn hops_from(value: Option<&serde_json::Value>) -> Option<Vec<mirror::types::Hop>> {
    let Some(rows) = value.and_then(|v| v.as_array()) else {
        return Some(Vec::new());
    };
    rows.iter().map(hop_from).collect()
}

fn hop_from(row: &serde_json::Value) -> Option<mirror::types::Hop> {
    Some(mirror::types::Hop {
        command_type: row.get("ct")?.as_u64()? as u8,
        token_in: alloy::primitives::Address::from(hex_fixed20(row.get("tin")?.as_str()?)?),
        token_out: alloy::primitives::Address::from(hex_fixed20(row.get("tout")?.as_str()?)?),
        fee: row.get("fee")?.as_u64()? as u32,
        tick_spacing: row.get("tick")?.as_i64()? as i32,
        hooks: alloy::primitives::Address::from(hex_fixed20(row.get("hooks")?.as_str()?)?),
        payer: alloy::primitives::Address::from(hex_fixed20(row.get("payer")?.as_str()?)?),
        pool_manager: alloy::primitives::Address::from(hex_fixed20(row.get("pm")?.as_str()?)?),
        execute_in_phase2: row.get("p2")?.as_bool()?,
    })
}

fn hex20(bytes: &[u8; 20]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex32(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_fixed20(s: &str) -> Option<[u8; 20]> {
    hex_fixed(s)
}

fn hex_fixed32(s: &str) -> Option<[u8; 32]> {
    hex_fixed(s)
}

fn hex_fixed<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for i in 0..N {
        out[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn hex_id(id: &[u8; 32]) -> String {
    id.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{initialize_topic, swap_topic, POOL_MANAGER, PONS_HOOK};

    fn word_addr(a: [u8; 20]) -> [u8; 32] {
        let mut w = [0u8; 32];
        w[12..].copy_from_slice(&a);
        w
    }

    fn word_i128(n: i128) -> [u8; 32] {
        let mut w = if n < 0 { [0xff; 32] } else { [0u8; 32] };
        w[16..].copy_from_slice(&n.to_be_bytes());
        w
    }

    #[test]
    fn direct_url_is_the_direct_tier() {
        let url = Engine::direct_feed_url("abcdefghijklmnop").unwrap();
        assert!(url.contains("/ws/direct/"));
        assert!(!url.contains("/ultra/"));
    }

    #[test]
    fn a_failed_call_does_not_open_a_bag() {
        let mut engine = Engine::new(vec![], 1.0);
        assert!(engine.click("ZPK", false, false).is_err());
        assert!(matches!(engine.bag, Bag::Flat));
    }

    #[test]
    fn a_passing_click_checks_then_sells_five_blocks_later() {
        let mut engine = Engine::new(vec![], 1.0);
        engine.click("ZPK", true, false).unwrap();
        assert!(matches!(engine.bag, Bag::Checking { .. }));
        engine.buy_landed(100);
        match &engine.bag {
            Bag::Open { sell_at, .. } => assert_eq!(*sell_at, 105),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pons_buys_can_rank_after_liquidity_is_known() {
        let quote = [9u8; 20];
        let token = [3u8; 20];
        let id = [4u8; 32];
        let mut engine = Engine::new(vec![quote], 1.0);
        let mut data = vec![0u8; 160];
        data[64..96].copy_from_slice(&word_addr(PONS_HOOK));
        engine.ingest(
            1,
            "0x0",
            &Log {
                address: POOL_MANAGER,
                topics: vec![initialize_topic(), id, word_addr(quote), word_addr(token)],
                data,
            },
        );
        engine.set_liquidity(id, 18_000.0);
        for i in 0..5 {
            let block = 100 + i * 40;
            let mut data = vec![0u8; 64];
            data[..32].copy_from_slice(&word_i128(600));
            data[32..].copy_from_slice(&word_i128(-1));
            engine.ingest(
                block,
                "buyer",
                &Log {
                    address: POOL_MANAGER,
                    topics: vec![swap_topic(), id],
                    data: data.clone(),
                },
            );
            engine.ingest(
                block + 2,
                "echo",
                &Log {
                    address: POOL_MANAGER,
                    topics: vec![swap_topic(), id],
                    data,
                },
            );
            let mut sell = vec![0u8; 64];
            sell[..32].copy_from_slice(&word_i128(-10));
            sell[32..].copy_from_slice(&word_i128(1));
            engine.ingest(
                block + 6,
                "seller",
                &Log {
                    address: POOL_MANAGER,
                    topics: vec![swap_topic(), id],
                    data: sell,
                },
            );
        }
        engine.head = 100 + 4 * 40 + 30;
        let page = engine.page();
        assert_eq!(page.cards.len(), 1);
        assert!(page.cards[0].fire);
    }

    #[test]
    fn a_feed_payload_breaks_quiet_and_a_stale_tape_drops_off() {
        let quote = [9u8; 20];
        let token = [3u8; 20];
        let id = [4u8; 32];
        let mut engine = Engine::new(vec![quote], 1.0);
        let mut data = vec![0u8; 160];
        data[64..96].copy_from_slice(&word_addr(PONS_HOOK));
        engine.ingest(
            1,
            "0x0",
            &Log {
                address: POOL_MANAGER,
                topics: vec![initialize_topic(), id, word_addr(quote), word_addr(token)],
                data,
            },
        );
        engine.set_liquidity(id, 18_000.0);
        for i in 0..5 {
            let block = 100 + i * 40;
            let mut data = vec![0u8; 64];
            data[..32].copy_from_slice(&word_i128(600));
            data[32..].copy_from_slice(&word_i128(-1));
            engine.ingest(
                block,
                "buyer",
                &Log {
                    address: POOL_MANAGER,
                    topics: vec![swap_topic(), id],
                    data: data.clone(),
                },
            );
            engine.ingest(
                block + 2,
                "echo",
                &Log {
                    address: POOL_MANAGER,
                    topics: vec![swap_topic(), id],
                    data,
                },
            );
            let mut sell = vec![0u8; 64];
            sell[..32].copy_from_slice(&word_i128(-10));
            sell[32..].copy_from_slice(&word_i128(1));
            engine.ingest(
                block + 6,
                "seller",
                &Log {
                    address: POOL_MANAGER,
                    topics: vec![swap_topic(), id],
                    data: sell,
                },
            );
        }
        let head = 100 + 4 * 40 + 30;
        engine.head = head;
        engine.touch_payload(head, &id);
        let page = engine.page();
        assert_eq!(page.cards.len(), 1);
        assert!(!page.cards[0].fire);
        assert!(page.cards[0].state_line.starts_with("Wait "));
        engine.head = head + crate::live::WINDOW_BLOCKS + 1;
        assert!(engine.page().cards.is_empty());
        assert!(engine.fire_request("t0003").is_err());
        assert!(matches!(engine.bag, Bag::Flat));
    }

    #[test]
    fn a_frame_keeps_the_signer_and_a_failed_call_is_not_signed() {
        use alloy::signers::local::PrivateKeySigner;
        use mirror::types::EncodeCtx;
        let signer: PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
                .parse()
                .unwrap();
        let tx = crate::clip::sample_buy(signer.address());
        let call = mirror::types::Call {
            to: tx.to,
            value: tx.value,
            calldata: tx.input.to_vec(),
        };
        let frame = crate::live::direct_frame(50, &crate::clip::sign(&signer, 1, &call));
        let mut engine = Engine::new(vec![], 0.0);
        assert_eq!(engine.ingest_frames(&frame), 1);
        assert_eq!(
            engine.swaps.values().next().unwrap()[0].trader,
            signer.address().to_string()
        );
        let ctx = EncodeCtx {
            swapper: alloy::primitives::address!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
            recipient: alloy::primitives::address!("cccccccccccccccccccccccccccccccccccccccc"),
        };
        assert!(engine
            .signed_buy("t1111", 600, &ctx, r#"{"error":{"code":3}}"#, false, &signer, 2)
            .is_err());
        assert!(engine
            .signed_buy(
                "t1111",
                600,
                &ctx,
                r#"{"jsonrpc":"2.0","result":"0x2"}"#,
                true,
                &signer,
                2
            )
            .is_err());
        assert!(!engine
            .signed_buy(
                "t1111",
                600,
                &ctx,
                r#"{"jsonrpc":"2.0","result":"0x2"}"#,
                false,
                &signer,
                2
            )
            .unwrap()
            .is_empty());
        assert!(engine
            .signed_sell(
                "t1111",
                alloy::primitives::U256::from(1),
                &ctx,
                &signer,
                4
            )
            .is_err());
        engine.bag = Bag::Open {
            symbol: "t1111".into(),
            sell_at: 105,
        };
        engine.head = 104;
        assert!(!engine
            .signed_sell(
                "t1111",
                alloy::primitives::U256::from(1),
                &ctx,
                &signer,
                4
            )
            .unwrap()
            .is_empty());
        let tx_hash = [9u8; 32];
        let hash = format!("0x{}", tx_hash.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let body = format!(
            r#"{{"result":[{{"address":"0x8366a39cc670b4001a1121b8f6a443a643e40951","topics":["0x{router}"],"data":"0x","blockNumber":"0x10","transactionHash":"{hash}"}}]}}"#,
            router = "aa".repeat(32)
        );
        assert_eq!(engine.warm(&body, &HashMap::new()), 0);
        let mut senders = HashMap::new();
        senders.insert(tx_hash, "0xbuyer".into());
        assert_eq!(engine.warm(&body, &senders), 1);
    }

    #[test]
    fn a_usdg_log_is_dollars_and_a_saved_tape_is_only_a_gap() {
        let usdg = <[u8; 20]>::from(mirror::types::USDG);
        let token = [3u8; 20];
        let id = [4u8; 32];
        let mut engine = Engine::desk();
        let mut data = vec![0u8; 160];
        data[63] = 200;
        data[64..96].copy_from_slice(&word_addr(PONS_HOOK));
        engine.ingest(
            10,
            "0x0",
            &Log {
                address: POOL_MANAGER,
                topics: vec![initialize_topic(), id, word_addr(usdg), word_addr(token)],
                data,
            },
        );
        let mut swap = vec![0u8; 64];
        swap[..32].copy_from_slice(&word_i128(600 * 1_000_000));
        swap[32..].copy_from_slice(&word_i128(-1));
        engine.ingest_tx(
            20,
            "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &Log {
                address: POOL_MANAGER,
                topics: vec![swap_topic(), id],
                data: swap,
            },
            [9u8; 32],
        );
        let row = &engine.swaps[&id][0];
        assert_eq!(row.quote_usd, 600.0);
        assert!(engine.legs.contains_key(&id));
        let json = engine.tape_json();
        let mut next = Engine::desk();
        assert!(next.load_tape_json("nope").is_none());
        assert_eq!(next.head(), 0);
        let mark = next.load_tape_json(&json).unwrap();
        assert_eq!(mark.head, 20);
        assert_eq!(next.swaps[&id][0].quote_usd, 600.0);
        let job = crate::live::warm_job(Some(&mark), 30);
        assert!(!job.cold);
        assert_eq!(job.from, 21);
        engine.ingest_tx(
            21,
            "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            &Log {
                address: POOL_MANAGER,
                topics: vec![swap_topic(), id],
                data: {
                    let mut again = vec![0u8; 64];
                    again[..32].copy_from_slice(&word_i128(1));
                    again[32..].copy_from_slice(&word_i128(-1));
                    again
                },
            },
            [9u8; 32],
        );
        assert_eq!(engine.swaps[&id].len(), 1);
    }

    #[test]
    fn an_eth_buy_uses_the_price_at_or_before_its_block() {
        let weth = <[u8; 20]>::from(mirror::types::WETH);
        let token = [3u8; 20];
        let id = [4u8; 32];
        let mut engine = Engine::desk();
        let mut init = vec![0u8; 160];
        init[64..96].copy_from_slice(&word_addr(PONS_HOOK));
        engine.ingest(
            1,
            "0x0",
            &Log {
                address: POOL_MANAGER,
                topics: vec![initialize_topic(), id, word_addr(weth), word_addr(token)],
                data: init,
            },
        );
        let mut swap = vec![0u8; 64];
        swap[..32].copy_from_slice(&word_i128(1_000_000_000_000_000_000));
        swap[32..].copy_from_slice(&word_i128(-1));
        engine.ingest(
            30,
            "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &Log {
                address: POOL_MANAGER,
                topics: vec![swap_topic(), id],
                data: swap,
            },
        );
        assert!(!engine.swaps[&id][0].sized);
        engine.apply_weth_swaps(&v3_price_log(10, 1), 30);
        assert!(engine.swaps[&id][0].sized);
        assert_eq!(engine.swaps[&id][0].quote_usd, 1_000_000_000_000.0);
        engine.apply_weth_swaps(&v3_price_log(40, 2), 50);
        assert_eq!(engine.swaps[&id][0].quote_usd, 1_000_000_000_000.0);
    }

    #[test]
    fn the_desk_names_head_feed_load_and_the_eth_block() {
        let mut engine = Engine::desk();
        assert_eq!(engine.desk_status().load, TapeLoad::Running);
        assert!(!engine.desk_status().feed_up);
        engine.note_feed(true);
        engine.catch_up(40);
        engine.note_load(TapeLoad::Finished);
        let priced = engine.desk_status();
        assert!(priced.feed_up);
        assert_eq!(priced.head, 40);
        assert_eq!(priced.load, TapeLoad::Finished);
        assert!(priced.eth_usd.is_none());
        engine.apply_weth_swaps(&v3_price_log(10, 1), 40);
        let priced = engine.desk_status();
        assert_eq!(priced.eth_block, Some(10));
        let price = priced.eth_usd.expect("eth price");
        assert!(price.starts_with('$'));
        assert!(!price.contains("$0"));
        assert!(!priced.waiting_on_eth);
    }

    fn v3_price_log(block: u64, scale: u8) -> String {
        let mut data = vec![0u8; 128];
        data[64 + 19] = scale;
        let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
        let topic = crate::money::v3_swap_topic().iter().map(|b| format!("{b:02x}")).collect::<String>();
        format!(
            r#"{{"result":[{{"address":"0x52e65b17fb6e5ba00ed806f37afcd2daa50271ca","topics":["0x{topic}"],"data":"0x{hex}","blockNumber":"0x{block:x}","transactionHash":"0x{}"}}]}}"#,
            "11".repeat(32)
        )
    }
}
