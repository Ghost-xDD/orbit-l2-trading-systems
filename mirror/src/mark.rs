//! Sidecar mark for Lane A arms: quote our *own* exit calldata with `eth_call`
//! from the EOA, off the fire path. Whatever we can encode a sell for, we can
//! mark — every venue, every pool kind the swapper fires, plus the swapper's
//! `executeResolve` (curve if live, else deepest V3, else V2) for bags whose
//! entry route stopped selling (graduation). Never GMGN. Never on `detect.rs`.
//!
//! This file is pure: it builds calls and reads returns. The RPC round-trip is
//! `send::DualPath::eth_call_text`; the loop is the exit sidecar in `mirror-detect`.

use crate::encode::{caps, encode_resolve};
use crate::pons::{is_curve_bag, pool_route, POOL_TICKS};
use crate::types::{is_funding_asset, Call, EncodeCtx, ExitMode, Position, Route, WETH};
use crate::venue::Venue;
use alloy::primitives::{Address, B256, U256};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Minimum gap between two quotes of the same row. One Robinhood block.
pub const QUOTE_GAP: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotePath {
    /// The row's own venue sell (`execute` reversed hops, or Pons `sell`).
    Venue,
    /// A curve bag after graduation: the same venue's sell on the hooked v4
    /// pool route. The answering candidate's route replaces the row's.
    PonsPool,
    /// Swapper `executeResolve([token], quote, 0)`; returns `(token, amountOut)`.
    Resolve,
}

#[derive(Debug, Clone)]
pub struct QuoteCall {
    pub path: QuotePath,
    pub call: Call,
    /// The route this call sells through when it is not the row's own
    /// (`PonsPool`). A fire on this quote must use — and persist — it.
    pub route: Option<Route>,
}

/// Rows the sidecar quotes: armed Lane A bags with a landed fill and no exit in flight.
pub fn quote_gate(p: &Position) -> bool {
    p.exit_mode == ExitMode::MirrorOrTimer
        && p.fill_known
        && !p.claimed
        && p.pending.is_none()
        && p.pending_exit.is_none()
        && !p.mark_disarmed
        && (p.tp_bps.is_some() || p.sl_bps.is_some())
        && !p.token.is_zero()
        && !p.amount.saturating_sub(p.sold).is_zero()
}

/// Quote asset for `executeResolve`: the curve's native pair for WETH/native
/// bags (the contract probes WETH for pools), else the funding asset itself.
pub fn resolve_quote(funding_asset: Address) -> Address {
    if funding_asset == WETH {
        Address::ZERO
    } else {
        funding_asset
    }
}

/// Ordered calls to try. First one that returns a number is the mark.
/// Own venue sell → (curve bags) the graduated-pool sell per candidate tick →
/// `executeResolve`. A curve sell reverts once the curve graduated, so the pool
/// candidates are exactly the "what now" of a bag that outgrew its curve.
pub fn quote_calls(
    p: &Position,
    remaining: U256,
    venue: Option<&dyn Venue>,
    ctx: &EncodeCtx,
) -> Vec<QuoteCall> {
    let mut out = Vec::with_capacity(4);
    if let Some(v) = venue {
        if let Ok(call) = v.encode_sell(p, remaining, U256::ZERO, ctx) {
            out.push(QuoteCall {
                path: QuotePath::Venue,
                call,
                route: None,
            });
        }
        if is_curve_bag(p) && !p.token.is_zero() {
            for tick in POOL_TICKS {
                let route = pool_route(p.token, tick);
                let mut on_pool = p.clone();
                on_pool.route = route.clone();
                if let Ok(call) = v.encode_sell(&on_pool, remaining, U256::ZERO, ctx) {
                    out.push(QuoteCall {
                        path: QuotePath::PonsPool,
                        call,
                        route: Some(route),
                    });
                }
            }
        }
    }
    if caps().resolve && !p.token.is_zero() && !is_funding_asset(p.token) {
        out.push(QuoteCall {
            path: QuotePath::Resolve,
            call: encode_resolve(
                &[p.token],
                resolve_quote(p.funding_asset),
                remaining,
                U256::ZERO,
                ctx,
            ),
            route: None,
        });
    }
    out
}

/// `eth_call` at `latest` from `from`. Exec only; the sidecar never asks the sequencer.
pub fn eth_call_rpc_body(from: Address, to: Address, value: U256, data: &[u8]) -> String {
    let mut call = serde_json::json!({
        "from": format!("{from:#x}"),
        "to": format!("{to:#x}"),
        "data": format!("0x{}", hex::encode(data)),
    });
    if !value.is_zero() {
        call["value"] = serde_json::Value::String(format!("{value:#x}"));
    }
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_call",
        "params": [call, "latest"],
    })
    .to_string()
}

/// Raw return bytes of an `eth_call`. A revert / error body is `None`.
pub fn parse_eth_call_bytes(body: &str) -> Option<Vec<u8>> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if matches!(v.get("error"), Some(e) if !e.is_null()) {
        return None;
    }
    let s = v.get("result")?.as_str()?;
    let s = s.strip_prefix("0x").unwrap_or(s);
    if s.is_empty() {
        return None;
    }
    hex::decode(s).ok()
}

fn word(ret: &[u8], i: usize) -> Option<U256> {
    let start = i.checked_mul(32)?;
    let end = start.checked_add(32)?;
    ret.get(start..end).map(U256::from_be_slice)
}

/// Proceeds in funding wei from the call's return. `execute` / Pons `sell`
/// return one word; `executeResolve` returns `(address token, uint256 amountOut)`.
pub fn proceeds_from_return(path: QuotePath, ret: &[u8]) -> Option<U256> {
    let out = match path {
        QuotePath::Venue | QuotePath::PonsPool => word(ret, 0)?,
        QuotePath::Resolve => word(ret, 1)?,
    };
    if out.is_zero() {
        return None;
    }
    Some(out)
}

/// Per-row throttle. Keyed by entry hash (or a leader/token fold when absent).
#[derive(Debug, Default)]
pub struct QuoteClock {
    last: HashMap<B256, Instant>,
}

pub fn quote_key(p: &Position) -> B256 {
    if let Some(h) = p.our_hash {
        return h;
    }
    let mut buf = [0u8; 40];
    buf[..20].copy_from_slice(p.leader.as_slice());
    buf[20..].copy_from_slice(p.token.as_slice());
    alloy::primitives::keccak256(buf)
}

impl QuoteClock {
    pub fn due(&mut self, key: B256, now: Instant, gap: Duration) -> bool {
        match self.last.get(&key) {
            Some(prev) if now.duration_since(*prev) < gap => false,
            _ => {
                self.last.insert(key, now);
                true
            }
        }
    }

    pub fn forget(&mut self, key: B256) {
        self.last.remove(&key);
    }

    /// Push the next quote of `key` out by `extra` past `now` (after a fire attempt,
    /// so a row the wallet cannot serve yet is not re-quoted every block).
    pub fn hold(&mut self, key: B256, now: Instant, extra: Duration) {
        self.last.insert(key, now + extra);
    }

    /// Drop keys for rows that are gone so the map does not grow forever.
    pub fn retain_rows(&mut self, live: &[Position]) {
        let keep: std::collections::HashSet<B256> = live.iter().map(quote_key).collect();
        self.last.retain(|k, _| keep.contains(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::with_caps;
    use crate::encode::SwapperCaps;
    use crate::types::{Hop, Route, VenueId};

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    fn lane_a(route: Route, venue: VenueId, funding: Address) -> Position {
        Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(1_000_000u64),
            funding_asset: funding,
            route,
            venue,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorOrTimer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: Some(B256::repeat_byte(0x77)),
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: Some(1),
            entry_delta: Some(1),
            hold_secs: 480,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::from(2_100_000_000_000_000u64),
            tp_bps: Some(3000),
            sl_bps: Some(5000),
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        }
    }

    fn gmgn_curve_route() -> Route {
        Route::Uniswap(vec![Hop {
            command_type: 3,
            token_in: Address::ZERO,
            token_out: Address::repeat_byte(0x11),
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        }])
    }

    #[test]
    fn gate_wants_armed_filled_idle_lane_a_rows_only() {
        let base = lane_a(gmgn_curve_route(), VenueId::Gmgn, Address::ZERO);
        assert!(quote_gate(&base));
        let mut p = base.clone();
        p.tp_bps = None;
        p.sl_bps = None;
        assert!(!quote_gate(&p), "no arms, no quote");
        let mut p = base.clone();
        p.fill_known = false;
        assert!(!quote_gate(&p));
        let mut p = base.clone();
        p.pending_exit = Some(B256::repeat_byte(0x01));
        assert!(!quote_gate(&p));
        let mut p = base.clone();
        p.claimed = true;
        assert!(!quote_gate(&p));
        let mut p = base.clone();
        p.sold = p.amount;
        assert!(!quote_gate(&p));
        let mut p = base.clone();
        p.exit_mode = ExitMode::Packed;
        assert!(!quote_gate(&p));
        let mut p = base;
        p.venue = VenueId::Pons;
        assert!(quote_gate(&p), "venue is not a gate any more");
    }

    #[test]
    fn gmgn_curve_bag_quotes_own_sell_then_graduated_pools_then_resolve() {
        use crate::encode::executeCall;
        use alloy::sol_types::SolCall;
        with_caps(
            SwapperCaps {
                pons_curve: true,
                resolve: true,
            },
            || {
                let p = lane_a(gmgn_curve_route(), VenueId::Gmgn, Address::ZERO);
                let calls = quote_calls(&p, p.amount, Some(&crate::gmgn::GmgnVenue), &ctx());
                let paths: Vec<QuotePath> = calls.iter().map(|c| c.path).collect();
                assert_eq!(
                    paths,
                    vec![
                        QuotePath::Venue,
                        QuotePath::PonsPool,
                        QuotePath::PonsPool,
                        QuotePath::Resolve
                    ]
                );
                assert_eq!(calls[0].call.to, ctx().swapper, "execute on our swapper");
                assert!(calls[0].call.value.is_zero());
                assert!(calls[0].route.is_none());
                for (c, tick) in calls[1..3].iter().zip(crate::pons::POOL_TICKS) {
                    assert_eq!(c.call.to, ctx().swapper);
                    let ex = executeCall::abi_decode(&c.call.calldata, true).unwrap();
                    assert_eq!(ex.hops.len(), 1);
                    assert_eq!(ex.hops[0].kind, 2, "hooked v4 pool");
                    assert_eq!(ex.hops[0].tokenIn, p.token, "token → native");
                    assert_eq!(ex.hops[0].tokenOut, Address::ZERO);
                    assert_eq!(ex.hops[0].hooks, crate::pons::MEME_HOOK);
                    assert_eq!(ex.hops[0].tickSpacing.as_i32(), tick);
                    assert_eq!(ex.amountIn, p.amount);
                    assert_eq!(
                        format!("{:?}", c.route),
                        format!("{:?}", Some(crate::pons::pool_route(p.token, tick)))
                    );
                }
                assert_eq!(calls[3].call.to, ctx().swapper);
                for c in &calls {
                    assert_ne!(c.call.to, crate::gmgn::GMGN_ROUTER, "never quote via GMGN");
                }
            },
        );
    }

    #[test]
    fn pool_row_does_not_requote_graduation() {
        with_caps(
            SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                let mut p = lane_a(gmgn_curve_route(), VenueId::Gmgn, Address::ZERO);
                p.route = crate::pons::pool_route(p.token, 200);
                let calls = quote_calls(&p, p.amount, Some(&crate::gmgn::GmgnVenue), &ctx());
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].path, QuotePath::Venue);
            },
        );
    }

    #[test]
    fn resolve_is_skipped_when_swapper_lacks_it() {
        with_caps(
            SwapperCaps {
                pons_curve: true,
                resolve: false,
            },
            || {
                let p = lane_a(gmgn_curve_route(), VenueId::Gmgn, Address::ZERO);
                let calls = quote_calls(&p, p.amount, Some(&crate::gmgn::GmgnVenue), &ctx());
                assert_eq!(calls.len(), 3);
                assert_eq!(calls[0].path, QuotePath::Venue);
                assert!(calls[1..].iter().all(|c| c.path == QuotePath::PonsPool));
            },
        );
    }

    #[test]
    fn pons_direct_bag_quotes_swapper_curve_sell_then_pools() {
        use crate::encode::executeCall;
        use alloy::sol_types::SolCall;
        with_caps(
            SwapperCaps {
                pons_curve: true,
                resolve: true,
            },
            || {
                let route = Route::Direct {
                    to: Address::repeat_byte(0xc0),
                    selector: crate::pons::BUY,
                };
                let p = lane_a(route, VenueId::Pons, Address::ZERO);
                let calls = quote_calls(&p, p.amount, Some(&crate::pons::PonsVenue), &ctx());
                let paths: Vec<QuotePath> = calls.iter().map(|c| c.path).collect();
                assert_eq!(
                    paths,
                    vec![
                        QuotePath::Venue,
                        QuotePath::PonsPool,
                        QuotePath::PonsPool,
                        QuotePath::Resolve
                    ]
                );
                assert_eq!(
                    calls[0].call.to,
                    ctx().swapper,
                    "swapper-held, sells via execute"
                );
                let ex = executeCall::abi_decode(&calls[0].call.calldata, true).unwrap();
                assert_eq!(ex.hops[0].kind, 3);
            },
        );
    }

    #[test]
    fn resolve_quote_is_native_for_weth_bags_and_the_asset_otherwise() {
        assert_eq!(resolve_quote(WETH), Address::ZERO);
        assert_eq!(resolve_quote(Address::ZERO), Address::ZERO);
        assert_eq!(resolve_quote(crate::types::USDG), crate::types::USDG);
    }

    #[test]
    fn return_words_by_path() {
        let mut one = vec![0u8; 32];
        one[31] = 0x2a;
        assert_eq!(
            proceeds_from_return(QuotePath::Venue, &one),
            Some(U256::from(42))
        );
        assert_eq!(
            proceeds_from_return(QuotePath::PonsPool, &one),
            Some(U256::from(42))
        );
        assert_eq!(
            proceeds_from_return(QuotePath::Resolve, &one),
            None,
            "needs two words"
        );
        let mut two = vec![0u8; 64];
        two[31] = 0x11;
        two[63] = 0x07;
        assert_eq!(
            proceeds_from_return(QuotePath::Resolve, &two),
            Some(U256::from(7))
        );
        assert_eq!(
            proceeds_from_return(QuotePath::Venue, &two),
            Some(U256::from(0x11))
        );
        let zero = vec![0u8; 32];
        assert_eq!(
            proceeds_from_return(QuotePath::Venue, &zero),
            None,
            "zero is no mark"
        );
        assert_eq!(proceeds_from_return(QuotePath::Venue, &[1, 2, 3]), None);
    }

    #[test]
    fn eth_call_body_is_latest_from_eoa_and_carries_value_only_when_set() {
        let body = eth_call_rpc_body(
            Address::repeat_byte(0x52),
            Address::repeat_byte(0x51),
            U256::ZERO,
            &[0xde, 0xad],
        );
        assert!(body.contains("\"eth_call\""));
        assert!(body.contains("\"latest\""));
        assert!(body.contains("0xdead"));
        assert!(body.contains("\"from\""));
        assert!(!body.contains("\"value\""));
        let with_value = eth_call_rpc_body(
            Address::repeat_byte(0x52),
            Address::repeat_byte(0x51),
            U256::from(5),
            &[],
        );
        assert!(with_value.contains("\"value\":\"0x5\""));
    }

    #[test]
    fn revert_bodies_are_no_mark() {
        assert_eq!(
            parse_eth_call_bytes(
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":3,"message":"execution reverted"}}"#
            ),
            None
        );
        assert_eq!(
            parse_eth_call_bytes(r#"{"jsonrpc":"2.0","id":1,"result":"0x"}"#),
            None
        );
        assert_eq!(
            parse_eth_call_bytes(r#"{"jsonrpc":"2.0","id":1,"result":"0x00ff"}"#),
            Some(vec![0x00, 0xff])
        );
    }

    #[test]
    fn clock_allows_one_quote_per_gap_per_row() {
        let mut clock = QuoteClock::default();
        let k = B256::repeat_byte(0x01);
        let t0 = Instant::now();
        assert!(clock.due(k, t0, QUOTE_GAP));
        assert!(!clock.due(k, t0 + Duration::from_millis(50), QUOTE_GAP));
        assert!(clock.due(k, t0 + Duration::from_millis(100), QUOTE_GAP));
        assert!(
            clock.due(B256::repeat_byte(0x02), t0, QUOTE_GAP),
            "other row"
        );
        clock.forget(k);
        assert!(clock.due(k, t0, QUOTE_GAP));
        clock.hold(k, t0, Duration::from_secs(1));
        assert!(!clock.due(k, t0 + Duration::from_millis(900), QUOTE_GAP));
        assert!(clock.due(k, t0 + Duration::from_millis(1100), QUOTE_GAP));
    }

    #[test]
    fn clock_forgets_rows_that_left_the_book() {
        let mut clock = QuoteClock::default();
        let p = lane_a(gmgn_curve_route(), VenueId::Gmgn, Address::ZERO);
        let t0 = Instant::now();
        assert!(clock.due(quote_key(&p), t0, QUOTE_GAP));
        assert!(clock.due(B256::repeat_byte(0x09), t0, QUOTE_GAP));
        clock.retain_rows(std::slice::from_ref(&p));
        assert!(!clock.due(quote_key(&p), t0, QUOTE_GAP), "kept");
        assert!(
            clock.due(B256::repeat_byte(0x09), t0, QUOTE_GAP),
            "dropped, so due again"
        );
    }

    #[test]
    fn quote_key_falls_back_to_leader_token_without_a_hash() {
        let mut p = lane_a(gmgn_curve_route(), VenueId::Gmgn, Address::ZERO);
        let with_hash = quote_key(&p);
        assert_eq!(with_hash, B256::repeat_byte(0x77));
        p.our_hash = None;
        let folded = quote_key(&p);
        assert_ne!(folded, B256::ZERO);
        let mut q = p.clone();
        q.token = Address::repeat_byte(0x12);
        assert_ne!(quote_key(&q), folded);
    }
}
