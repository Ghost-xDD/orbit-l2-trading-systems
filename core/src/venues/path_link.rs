//! Linking normalized swap legs into the one path the leader actually took.
//!
//! Chaining is on **token identity**, never on amounts. Amounts do not
//! survive a hop: the reference CARCAT buy sends 0.594 ETH, a hook skims 1%,
//! and 0.58806 reaches the pool. Requiring `amount_out[i] == amount_in[i+1]`
//! would reject that route, and loosening it to a tolerance would be a
//! tolerance nobody can justify. Token identity is both exact and precisely
//! what `RadarSwapperV4.unlockCallback` enforces.
//!
//! Two consequences fall out for free. A hook's own fee swap is skipped
//! without special-casing, because it does not chain from the input to the
//! target. And a split route — the one shape a `Hop[]` cannot express — is
//! detected as two distinct solutions and rejected rather than half-copied.

use crate::venues::route_plan::{PlanHop, PlanRejection, RoutePlan, MAX_HOPS, NATIVE};
use crate::venues::swap_legs::{LegVenue, SwapLeg};
use alloy::primitives::Address;

/// Depth-first search for chains from `current` to `target`, appending every
/// distinct solution found. Stops exploring once two solutions exist —
/// ambiguity is already proven at that point and enumerating the rest costs
/// time on the hot path for no extra information.
fn walk(
    legs: &[SwapLeg],
    current: Address,
    target: Address,
    used: &mut Vec<usize>,
    solutions: &mut Vec<Vec<usize>>,
) {
    if solutions.len() > 1 {
        return;
    }
    if current == target && !used.is_empty() {
        solutions.push(used.clone());
        return;
    }
    if used.len() >= MAX_HOPS {
        return;
    }
    for (i, leg) in legs.iter().enumerate() {
        if leg.token_in != current || used.contains(&i) {
            continue;
        }
        used.push(i);
        walk(legs, leg.token_out, target, used, solutions);
        used.pop();
    }
}

/// Indices into `legs` naming the unique path from one of `inputs` to
/// `target`, in execution order.
///
/// `inputs` is the set of currencies the swapper can actually fund a trade
/// with (native ETH and WETH today). Searching from those rather than from
/// "whatever the first leg happened to be" is deliberate: it makes a leader
/// who entered from some third currency fail as an unreachable path instead
/// of producing a plan we could never pay for.
pub fn link_path(
    legs: &[SwapLeg],
    inputs: &[Address],
    target: Address,
) -> Result<Vec<usize>, PlanRejection> {
    if legs.is_empty() {
        return Err(PlanRejection::NoSwaps);
    }
    let mut solutions: Vec<Vec<usize>> = Vec::new();
    for &input in inputs {
        let mut used = Vec::new();
        walk(legs, input, target, &mut used, &mut solutions);
    }
    match solutions.len() {
        0 => Err(PlanRejection::NoPathToToken),
        1 => Ok(solutions.remove(0)),
        _ => Err(PlanRejection::AmbiguousPath),
    }
}

/// Turn linked legs into a [`RoutePlan`], rejecting anything the swapper
/// cannot execute or that we cannot vouch for.
///
/// `pool_manager` is the configured `V4_POOL_MANAGER`. Every V4 hop must
/// have been emitted by it; a `Swap` topic0 at any other address is a
/// collision, not evidence.
pub fn plan_from_legs(
    legs: &[SwapLeg],
    indices: &[usize],
    pool_manager: Address,
) -> Result<RoutePlan, PlanRejection> {
    let mut hops = Vec::with_capacity(indices.len());
    for &i in indices {
        let leg = legs.get(i).ok_or(PlanRejection::NoPathToToken)?;
        match leg.venue {
            LegVenue::V2 => return Err(PlanRejection::UnsupportedVenue),
            LegVenue::V3 => {
                let pool = leg.v3_pool.ok_or(PlanRejection::UnknownCurrencies)?;
                hops.push(PlanHop::v3(leg.token_in, leg.token_out, pool));
            }
            LegVenue::V4 => {
                if leg.emitter != pool_manager {
                    return Err(PlanRejection::WrongPoolManager);
                }
                let key = leg
                    .pool_key
                    .as_ref()
                    .ok_or(PlanRejection::UnknownCurrencies)?;
                let pool_id = leg.pool_id.ok_or(PlanRejection::UnknownCurrencies)?;
                hops.push(
                    PlanHop::v4(leg.token_in, leg.token_out, key, pool_id)
                        .ok_or(PlanRejection::UnknownCurrencies)?,
                );
            }
        }
    }
    RoutePlan::new(hops)
}

/// The currencies the swapper can start a path from. Native ETH first: 16 of
/// the 17 single-hop-copyable leader trades observed in production are
/// native-quoted (2026-07-26 plan §1.1). WETH on this chain is
/// `0x0bd7d308…ad73` (`detector::WETH`) and is a genuinely different currency
/// from native to every check in this module, exactly as it is on-chain.
pub fn fundable_inputs() -> Vec<Address> {
    let mut inputs = vec![NATIVE];
    if let Ok(weth) = crate::detector::WETH.parse::<Address>() {
        inputs.push(weth);
    }
    inputs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::route_plan::HopVenue;
    use crate::venues::PoolKey;

    fn addr(byte: u8) -> Address {
        let mut bytes = [0u8; 20];
        bytes[19] = byte;
        Address::from(bytes)
    }

    /// The real `detector::WETH`, so `fundable_inputs()` genuinely contains
    /// it — a made-up address would make every WETH-start test vacuous.
    fn weth() -> Address {
        crate::detector::WETH.parse().unwrap()
    }

    fn key_for(a: Address, b: Address) -> PoolKey {
        let (c0, c1) = if a < b { (a, b) } else { (b, a) };
        PoolKey {
            currency0: format!("{c0:#x}"),
            currency1: format!("{c1:#x}"),
            fee: 3_000,
            tick_spacing: 60,
            hooks: format!("{:#x}", Address::ZERO),
        }
    }

    fn v4_leg(token_in: Address, token_out: Address, pool_manager: Address) -> SwapLeg {
        SwapLeg {
            venue: LegVenue::V4,
            token_in,
            token_out,
            v3_pool: None,
            pool_id: Some(key_for(token_in, token_out).derive_pool_id().unwrap()),
            pool_key: Some(key_for(token_in, token_out)),
            emitter: pool_manager,
        }
    }

    fn v3_leg(token_in: Address, token_out: Address, pool: Address) -> SwapLeg {
        SwapLeg {
            venue: LegVenue::V3,
            token_in,
            token_out,
            v3_pool: Some(pool),
            pool_id: None,
            pool_key: None,
            emitter: pool,
        }
    }

    fn v2_leg(token_in: Address, token_out: Address, pair: Address) -> SwapLeg {
        SwapLeg {
            venue: LegVenue::V2,
            token_in,
            token_out,
            v3_pool: Some(pair),
            pool_id: None,
            pool_key: None,
            emitter: pair,
        }
    }

    #[test]
    fn links_a_single_hop_from_native() {
        let token = addr(50);
        let legs = vec![v4_leg(NATIVE, token, addr(99))];
        assert_eq!(link_path(&legs, &[NATIVE, weth()], token).unwrap(), vec![0]);
    }

    #[test]
    fn links_a_two_hop_mixed_venue_path_in_order() {
        let mid = addr(40);
        let token = addr(50);
        // Deliberately out of log order: linking must be driven by token
        // identity, not by the order the swaps happened to be emitted in.
        let legs = vec![v4_leg(mid, token, addr(99)), v3_leg(weth(), mid, addr(10))];
        assert_eq!(
            link_path(&legs, &[NATIVE, weth()], token).unwrap(),
            vec![1, 0]
        );
    }

    /// A hook fee swap is a real swap event that is not on the value path.
    /// It has to be ignored without any special-casing — path-finding does
    /// that for free, because it doesn't chain from the input to the target.
    #[test]
    fn ignores_a_swap_that_is_not_on_the_value_path() {
        let token = addr(50);
        let unrelated_a = addr(60);
        let unrelated_b = addr(61);
        let legs = vec![
            v4_leg(unrelated_a, unrelated_b, addr(99)),
            v4_leg(NATIVE, token, addr(99)),
        ];
        assert_eq!(link_path(&legs, &[NATIVE, weth()], token).unwrap(), vec![1]);
    }

    /// A hook that skims a fee emits a *second* `Swap` on the same pool in the
    /// opposite direction, so a plain single-hop buy routinely arrives as two
    /// legs that form a cycle. Confirmed against RIP buy `0xeba2…8d25a`, whose
    /// two logs are `-0.0085 ETH / +233,771.93` then `+0.000085 ETH /
    /// -2,337.72` (see `extract::v4_swap_net_deltas`). The skim must not
    /// register as a second route to the token, or every hooked pool on the
    /// chain reports `AmbiguousPath`.
    /// `v4_leg` sorts its currencies into the key, so the two legs below share
    /// one `PoolKey` and one `PoolId` — genuinely the same pool, as on chain.
    #[test]
    fn ignores_a_hook_fee_skim_on_the_same_pool() {
        let token = addr(50);
        let manager = addr(99);
        let legs = vec![
            v4_leg(NATIVE, token, manager),
            v4_leg(token, NATIVE, manager),
        ];
        assert_eq!(link_path(&legs, &[NATIVE, weth()], token).unwrap(), vec![0]);
    }

    /// The sell side of the same shape: the real exit plus its skim.
    #[test]
    fn ignores_a_hook_fee_skim_when_exiting() {
        let token = addr(50);
        let manager = addr(99);
        let legs = vec![
            v4_leg(token, NATIVE, manager),
            v4_leg(NATIVE, token, manager),
        ];
        assert_eq!(link_path(&legs, &[token], NATIVE).unwrap(), vec![0]);
    }

    #[test]
    fn rejects_when_two_distinct_paths_reach_the_token() {
        let token = addr(50);
        let legs = vec![
            v4_leg(NATIVE, token, addr(99)),
            v3_leg(weth(), token, addr(10)),
        ];
        assert_eq!(
            link_path(&legs, &[NATIVE, weth()], token).unwrap_err(),
            PlanRejection::AmbiguousPath
        );
    }

    #[test]
    fn rejects_when_no_path_reaches_the_token() {
        let legs = vec![v4_leg(NATIVE, addr(60), addr(99))];
        assert_eq!(
            link_path(&legs, &[NATIVE, weth()], addr(50)).unwrap_err(),
            PlanRejection::NoPathToToken
        );
    }

    #[test]
    fn rejects_an_empty_leg_set_as_no_swaps() {
        assert_eq!(
            link_path(&[], &[NATIVE], addr(50)).unwrap_err(),
            PlanRejection::NoSwaps
        );
    }

    /// A leader who entered from some third currency leaves a perfectly real
    /// path we cannot fund. At this layer that is simply "unreachable"; Task
    /// 5's `plan_from_context` is what re-checks and upgrades it to
    /// `plan_input_currency_unsupported`, because only it knows the
    /// difference is worth reporting.
    #[test]
    fn an_unfundable_start_currency_is_unreachable_at_this_layer() {
        let usdc = addr(70);
        let token = addr(50);
        let legs = vec![v4_leg(usdc, token, addr(99))];
        assert_eq!(
            link_path(&legs, &[NATIVE, weth()], token).unwrap_err(),
            PlanRejection::NoPathToToken
        );
    }

    /// The exit leg starts from the token we hold, not from a currency we
    /// fund with, so it needs the same search with a different origin.
    #[test]
    fn links_an_exit_path_starting_from_the_held_token() {
        let token = addr(50);
        let legs = vec![v4_leg(token, NATIVE, addr(99))];
        assert_eq!(link_path(&legs, &[token], NATIVE).unwrap(), vec![0]);
    }

    #[test]
    fn rejects_a_path_longer_than_max_hops() {
        let token = addr(50);
        let mut legs = vec![v4_leg(NATIVE, addr(41), addr(99))];
        for i in 41..(41 + MAX_HOPS as u8) {
            legs.push(v4_leg(addr(i), addr(i + 1), addr(99)));
        }
        legs.push(v4_leg(addr(41 + MAX_HOPS as u8), token, addr(99)));
        assert_eq!(
            link_path(&legs, &[NATIVE], token).unwrap_err(),
            PlanRejection::NoPathToToken,
            "a path beyond MAX_HOPS is not found rather than half-built"
        );
    }

    #[test]
    fn plan_from_legs_builds_hops_in_path_order() {
        let mid = addr(40);
        let token = addr(50);
        let pm = addr(99);
        let legs = vec![v4_leg(mid, token, pm), v3_leg(weth(), mid, addr(10))];
        let indices = link_path(&legs, &[NATIVE, weth()], token).unwrap();
        let plan = plan_from_legs(&legs, &indices, pm).unwrap();
        assert_eq!(plan.hop_count(), 2);
        assert_eq!(plan.input_currency(), weth());
        assert_eq!(plan.output_token(), token);
        assert_eq!(plan.hops()[0].venue, HopVenue::V3);
        assert_eq!(plan.hops()[1].venue, HopVenue::V4);
    }

    #[test]
    fn plan_from_legs_rejects_a_v2_hop_by_name() {
        let token = addr(50);
        let legs = vec![v2_leg(weth(), token, addr(20))];
        let indices = link_path(&legs, &[NATIVE, weth()], token).unwrap();
        assert_eq!(
            plan_from_legs(&legs, &indices, addr(99)).unwrap_err(),
            PlanRejection::UnsupportedVenue
        );
    }

    /// A `PoolManager.Swap` topic0 can collide at an unrelated contract. Only
    /// a log emitted by the configured singleton proves a V4 swap happened.
    #[test]
    fn plan_from_legs_rejects_a_v4_hop_from_the_wrong_emitter() {
        let token = addr(50);
        let legs = vec![v4_leg(NATIVE, token, addr(98))];
        let indices = link_path(&legs, &[NATIVE], token).unwrap();
        assert_eq!(
            plan_from_legs(&legs, &indices, addr(99)).unwrap_err(),
            PlanRejection::WrongPoolManager
        );
    }
}
