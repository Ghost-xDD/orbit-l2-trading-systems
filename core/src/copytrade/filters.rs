//! Signal filters — dust + per-leader MC window classification (the plan's
//! "Signal filters" section). Pure functions over already-decoded numbers,
//! no RPC/store, so the filter logic itself is unit-tested without a chain.
//! The "is this even a swap buy?" question is answered earlier, in
//! `watcher::classify_leader_tx` — these filters only run on an
//! already-confirmed buy.

use crate::types::LeaderConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyGateDecision {
    Enter,
    Reject(&'static str),
}

/// Gate the simulated executable fill, not the stale spot mark.
///
/// Missing/zero sim data (`simulated_price_weth` empty, or no `haircut_bps`)
/// fails OPEN, not closed (changed 2026-07-29). The revm round-trip sim can
/// only catch a defect that already exists in the contract AT simulation
/// time — sell disabled, a blacklist, a baked-in tax. It structurally cannot
/// see a liquidity pull that happens after we're in, which is the dominant
/// real rug mode here: of 137 closed copytrade positions, exactly one ever
/// died to `rug_liquidity`, and that one *passed* this gate cleanly (its
/// haircut was in range) — the gate had nothing to say about it either way.
/// Meanwhile `gate_reason='haircut'` rejected zero live buys in the same 7
/// days. So a missing/zero sim result is overwhelmingly RPC/pool-inference
/// noise (dead mark, wrong pool, stale state), not a safety signal — the old
/// fail-closed behavior was refusing real leader signals (`simulation_
/// unavailable`, `haircut_unavailable`) to guard against a risk class this
/// specific check can't detect regardless. `price_gap` / `haircut` stay
/// fail-closed below: those numbers, when the sim DOES return them, are real
/// and worth enforcing.
pub fn gate_simulated_fill(
    leader: &LeaderConfig,
    leader_price_weth: f64,
    simulated_price_weth: Option<f64>,
    haircut_bps: Option<i32>,
) -> CopyGateDecision {
    let Some(simulated_price) = simulated_price_weth.filter(|v| v.is_finite() && *v > 0.0) else {
        return CopyGateDecision::Enter;
    };
    let Some(haircut) = haircut_bps else {
        return CopyGateDecision::Enter;
    };
    if !leader.copy_gate_enabled {
        return CopyGateDecision::Enter;
    }
    if !leader_price_weth.is_finite() || leader_price_weth <= 0.0 {
        return CopyGateDecision::Reject("leader_price_invalid");
    }
    let price_gap_bps = (simulated_price - leader_price_weth) / leader_price_weth * 10_000.0;
    if !price_gap_bps.is_finite() || price_gap_bps > leader.max_revm_price_gap_bps as f64 {
        return CopyGateDecision::Reject("price_gap");
    }
    if haircut < 0 || haircut > leader.max_haircut_bps {
        return CopyGateDecision::Reject("haircut");
    }
    CopyGateDecision::Enter
}

/// What an observed, already-confirmed BUY should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classification {
    /// Below the leader's dust floor — not even worth a Layer B mark (a
    /// leader's incidental/probe-sized clip, not a real conviction buy).
    Dust,
    /// Passed the dust floor but outside this leader's MC window (or the MC
    /// couldn't be resolved at all) — gets a Layer B latency mark, but never
    /// a Layer A sim or a position: measuring, not risking capital.
    BMarkOnly,
    /// Passed dust + MC filters: Layer A sim + a real shadow (paper)
    /// position + a full `leader_trades` log row.
    Actionable,
}

/// Classify an observed BUY against `leader`'s dust + MC-window filters.
/// `size_weth` is how much WETH the leader spent; `mc_weth` is the token's
/// market cap (WETH-denominated — see migration `0014`'s doc comment for why
/// not USD) at the leader's fill, when resolvable (`None` when
/// `resolve_launch` couldn't pin a total supply, e.g. a `totalSupply()` RPC
/// error).
pub fn classify_buy(leader: &LeaderConfig, size_weth: f64, mc_weth: Option<f64>) -> Classification {
    if size_weth <= 0.0 || size_weth < leader.min_buy_weth {
        return Classification::Dust;
    }
    let Some(mc) = mc_weth else {
        return Classification::BMarkOnly;
    };
    if let Some(floor) = leader.mc_floor_weth {
        if mc < floor {
            return Classification::BMarkOnly;
        }
    }
    if let Some(ceiling) = leader.mc_ceiling_weth {
        if mc > ceiling {
            return Classification::BMarkOnly;
        }
    }
    Classification::Actionable
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leader(mc_floor: Option<f64>, mc_ceiling: Option<f64>, min_buy: f64) -> LeaderConfig {
        LeaderConfig {
            address: "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6".into(),
            handle: "test".into(),
            enabled: true,
            size_weth: 0.0075,
            mc_floor_weth: mc_floor,
            mc_ceiling_weth: mc_ceiling,
            min_buy_weth: min_buy,
            exit_mode: "mirror".into(),
            copy_gate_enabled: true,
            max_revm_price_gap_bps: 2_500,
            max_haircut_bps: 350,
            prevent_reentry: false,
            personal_tp_mult: 2.0,
            personal_tp_pct: 50,
            max_hold_secs: None,
            stop_loss_enabled: true,
            copy_role: "solo".into(),
        }
    }

    #[test]
    fn below_dust_floor_is_dust_regardless_of_mc() {
        let l = leader(None, None, 0.02);
        assert_eq!(classify_buy(&l, 0.01, Some(50.0)), Classification::Dust);
        assert_eq!(classify_buy(&l, 0.0, Some(50.0)), Classification::Dust);
        assert_eq!(classify_buy(&l, -1.0, Some(50.0)), Classification::Dust);
    }

    #[test]
    fn unresolved_mc_is_b_mark_only_not_actionable() {
        let l = leader(None, None, 0.0);
        assert_eq!(classify_buy(&l, 1.0, None), Classification::BMarkOnly);
    }

    #[test]
    fn below_floor_or_above_ceiling_is_b_mark_only() {
        let l = leader(Some(10.0), Some(100.0), 0.0);
        assert_eq!(classify_buy(&l, 1.0, Some(5.0)), Classification::BMarkOnly);
        assert_eq!(
            classify_buy(&l, 1.0, Some(200.0)),
            Classification::BMarkOnly
        );
    }

    #[test]
    fn inside_window_and_above_dust_is_actionable() {
        let l = leader(Some(10.0), Some(100.0), 0.02);
        assert_eq!(
            classify_buy(&l, 0.05, Some(50.0)),
            Classification::Actionable
        );
    }

    #[test]
    fn no_bounds_configured_means_any_resolved_mc_is_actionable() {
        let l = leader(None, None, 0.0);
        assert_eq!(
            classify_buy(&l, 0.001, Some(1e9)),
            Classification::Actionable
        );
    }

    #[test]
    fn simulated_fill_gate_rejects_bad_price_and_haircut_when_sim_available() {
        let l = leader(None, None, 0.0);
        assert_eq!(
            gate_simulated_fill(&l, 1.0, Some(1.2501), Some(100)),
            CopyGateDecision::Reject("price_gap")
        );
        assert_eq!(
            gate_simulated_fill(&l, 1.0, Some(1.0), Some(351)),
            CopyGateDecision::Reject("haircut")
        );
        assert_eq!(
            gate_simulated_fill(&l, 1.0, Some(1.2), Some(350)),
            CopyGateDecision::Enter
        );
    }

    /// 2026-07-29: missing/zero sim data fails OPEN, not closed — see the
    /// function's doc comment for why (the sim can't see the rug mode that
    /// actually hurts us, and rejecting on it was only costing real signal).
    #[test]
    fn simulated_fill_gate_fails_open_on_missing_or_zero_sim_data() {
        let l = leader(None, None, 0.0);
        assert_eq!(
            gate_simulated_fill(&l, 1.0, None, None),
            CopyGateDecision::Enter
        );
        assert_eq!(
            gate_simulated_fill(&l, 1.0, Some(0.0), Some(100)),
            CopyGateDecision::Enter
        );
        assert_eq!(
            gate_simulated_fill(&l, 1.0, Some(1.0), None),
            CopyGateDecision::Enter
        );
        assert_eq!(
            gate_simulated_fill(&l, 1.0, Some(f64::NAN), Some(100)),
            CopyGateDecision::Enter
        );
    }
}
