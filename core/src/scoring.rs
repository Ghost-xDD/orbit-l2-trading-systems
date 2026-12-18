use crate::types::Score;

/// Base attainable maximum of `raw` from the always-wired signals, used to
/// rescale to an honest 0..100. Breakdown of the full weights:
///   - buyer velocity 20  — LIVE (swap feed): unique buyers/min
///   - funding diversity 10 — LIVE *when resolved* (M2, off-hot-path tracing);
///     added to the attainable max only for snapshots that actually resolved
///     funding (see `attainable_max`), so an unresolved early snapshot isn't
///     penalized by dividing through a weight it couldn't earn.
///   - smart wallets 25   — NOT wired (empty list until backfill; contributes 0)
///   - structural 25      — LIVE: pressure 8 + concentration 7 + liq trend 5 + distribution 5
///
/// So the base achievable max is buyer velocity (20) + structural (25) = 45,
/// rising to 55 once funding is resolved. WHEN the smart-wallet list comes
/// online, add its weight (+25) here too or scores will saturate at 100.
const ATTAINABLE_BASE_MAX: f64 = 45.0;

/// Funding-diversity weight (spec §5), added to the attainable max only when a
/// snapshot has resolved funding — see `ATTAINABLE_BASE_MAX`.
const FUNDING_WEIGHT: f64 = 10.0;

/// The rescale denominator for a given snapshot: base plus the funding weight
/// once funding is resolved, so the 0..100 rescale is honest about which
/// signals were actually attainable for *this* snapshot.
fn attainable_max(m: &TokenMetrics) -> f64 {
    if m.funding_resolved {
        ATTAINABLE_BASE_MAX + FUNDING_WEIGHT
    } else {
        ATTAINABLE_BASE_MAX
    }
}

/// Distribution term reference points (see `structural` below). The floor
/// matches `Config::min_pool_supply_pct`'s hard-reject default (25%) — below
/// that a token is rejected by the gate and never reaches scoring at all.
/// Full credit at 70% in-pool: high enough to reward genuinely well-locked
/// launches without demanding the old (too strict for this chain) 60% floor.
const DIST_FLOOR_PCT: f64 = 25.0;
const DIST_FULL_CREDIT_PCT: f64 = 70.0;

#[derive(Debug, Clone)]
pub struct TokenMetrics {
    pub age_secs: u64,
    pub unique_buyers: u32,
    pub distinct_funding_sources: u32,
    pub buy_count: u32,
    pub sell_count: u32,
    pub top10_pct: f64,
    /// Whether `distinct_funding_sources` reflects real resolved funding. When
    /// false (Phase 2's swap feed does not resolve funding), the scorer awards
    /// no sybil-resistance bonus rather than reading a meaningless 0/N ratio as
    /// "zero diversity" and collapsing the whole crowd signal to 0.
    pub funding_resolved: bool,
    pub smart_wallets_in_first_10: u32,
    pub liquidity_growing: bool,
    /// % of total supply held by the pool at gate time (from the safety
    /// verdict), i.e. how much was NOT held off-pool by the deployer/team at
    /// launch. `None` if the gate never recorded it (e.g. it errored before
    /// fetching liquidity). This used to be a hard 60%-floor gate rejection;
    /// it is now a soft scoring signal (see `structural` below) because real,
    /// clean, sellable tokens on this chain routinely sit in the 40-50% range
    /// and a hard 60% floor was silently dropping legitimate candidates.
    pub pool_supply_pct_at_gate: Option<u8>,
}

/// Weights (spec §5): buyer shape 30, smart wallets 25, structural 20 (+5
/// Phase-1 distribution addition, see `DIST_FLOOR_PCT`), cross-venue 15
/// (deferred to Phase 2 enrichment; treated as 0 here), contract confidence 5
/// (from gate; folded in by caller), narrative 5 (Phase 2). Phase 1 scores the
/// on-chain groups it can compute now and scales to 100.
pub fn score_token(m: &TokenMetrics) -> Score {
    // Buyer shape splits into two independent parts so an unresolved funding
    // signal (Phase 2 swap feed) does NOT zero the whole crowd component:
    //   - velocity (0..20): unique buyers/min, always computable from swaps
    //   - funding bonus (0..10): sybil resistance, ONLY when funding is resolved
    let buyers_per_min = m.unique_buyers as f64 / (m.age_secs.max(1) as f64 / 60.0);
    let velocity = (buyers_per_min / 40.0).min(1.0) * 20.0;
    let funding_diversity = if m.unique_buyers == 0 {
        0.0
    } else {
        m.distinct_funding_sources as f64 / m.unique_buyers as f64
    };
    let funding_bonus = if m.funding_resolved {
        funding_diversity.min(1.0) * FUNDING_WEIGHT
    } else {
        0.0
    };
    let buyer_shape = velocity + funding_bonus;
    // Smart wallets (0..25).
    let smart = (m.smart_wallets_in_first_10 as f64 / 3.0).min(1.0) * 25.0;
    // Structural (0..25): buy/sell pressure, concentration, liquidity trend,
    // and supply-in-pool distribution at gate time.
    let bs_ratio = m.buy_count as f64 / (m.sell_count.max(1) as f64);
    let pressure = (bs_ratio / 2.5).min(1.0) * 8.0;
    let concentration = ((30.0 - m.top10_pct).max(0.0) / 30.0) * 7.0;
    let liq = if m.liquidity_growing { 5.0 } else { 0.0 };
    // Linear ramp from the gate's hard floor (no credit) to a "well
    // distributed" reference (full credit); unknown -> no credit (conservative,
    // not neutral — an unmeasured signal should not help the score).
    let distribution = m.pool_supply_pct_at_gate.map_or(0.0, |pct| {
        ((pct as f64 - DIST_FLOOR_PCT) / (DIST_FULL_CREDIT_PCT - DIST_FLOOR_PCT)).clamp(0.0, 1.0)
            * 5.0
    });
    let structural = pressure + concentration + liq + distribution;

    // Rescale by the currently-attainable max (unwired signals contribute 0;
    // funding weight counts only when this snapshot resolved funding).
    let raw = buyer_shape + smart + structural;
    let score = ((raw / attainable_max(m)) * 100.0)
        .round()
        .clamp(0.0, 100.0) as i32;

    let liquidity_label = if m.liquidity_growing {
        "growing"
    } else {
        "flat/falling"
    };
    let pool_supply_label = m
        .pool_supply_pct_at_gate
        .map(|p| format!("{p}%"))
        .unwrap_or_else(|| "unknown".to_string());
    let funding_label = if m.funding_resolved {
        format!(
            "{} funding sources (diversity {funding_diversity:.2})",
            m.distinct_funding_sources
        )
    } else {
        "funding unresolved".to_string()
    };
    let explanation = format!(
        "{} buyers in {}s ({buyers_per_min:.0}/min); {funding_label}; {} smart wallet(s) early; buy/sell {bs_ratio:.1}; top10 {:.1}%; liquidity {liquidity_label}; {pool_supply_label} of supply in pool at gate",
        m.unique_buyers, m.age_secs,
        m.smart_wallets_in_first_10, m.top10_pct,
    );

    Score {
        token_address: String::new(), // set by caller
        pool_address: String::new(),  // set by caller
        score,
        buyer_count: m.unique_buyers as i32,
        funding_sources: m.distinct_funding_sources as i32,
        top10_pct: Some(m.top10_pct),
        explanation,
        age_secs: m.age_secs,
        buyers_per_min,
        buy_sell_ratio: bs_ratio,
        liquidity_growing: m.liquidity_growing,
        funding_resolved: m.funding_resolved,
        smart_wallets_in_first_10: m.smart_wallets_in_first_10,
        pool_supply_pct_at_gate: m.pool_supply_pct_at_gate,
        haircut_bps: None, // set by caller (pipeline::run has the verdict)
    }
}
