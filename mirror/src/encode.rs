use crate::pons::{buyCall, sellCall, BUY};
use crate::types::{
    is_funding_asset, plausible_meme, Call, Hop, LeaderTrade, Position, Route, POOL_MANAGER,
};
use alloy::primitives::{Address, U256};
use alloy::sol;
use alloy::sol_types::SolCall;
use std::sync::OnceLock;

pub use crate::types::{EncodeCtx, EncodeSkip, USDG, WETH};

/// What the deployed `MirrorSwapper` can execute. Read once from the environment at
/// boot (`MIRROR_SWAPPER_PONS_CURVE=1`) — no RPC, no per-tx cost. Decoders consult it
/// so a curve route is `Exact` only when the swapper on the box has kind 3.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwapperCaps {
    /// Kind-3 hop: Pons bonding curve (`_swapCurve`, `pairToken == tokenIn/Out`).
    pub pons_curve: bool,
    /// B4 `executeResolve` (packed PatchedCopy sell). Off → packed Passthrough is Single.
    pub resolve: bool,
}

static CAPS: OnceLock<SwapperCaps> = OnceLock::new();

/// The process-wide caps, from the environment. Test builds never reach this through
/// `caps()` while a `with_caps` override is in force on the calling thread.
pub fn swapper_caps() -> SwapperCaps {
    *CAPS.get_or_init(|| SwapperCaps {
        pons_curve: matches!(
            std::env::var("MIRROR_SWAPPER_PONS_CURVE").as_deref(),
            Ok("1") | Ok("true") | Ok("yes")
        ),
        resolve: matches!(
            std::env::var("MIRROR_SWAPPER_RESOLVE").as_deref(),
            Ok("1") | Ok("true") | Ok("yes")
        ),
    })
}

/// Decoders and `map_hop` call this. Test builds read the per-thread `with_caps`
/// override first (see the test-only section at the bottom of this file); production
/// builds have no override and always answer from the environment.
pub fn caps() -> SwapperCaps {
    if let Some(c) = test_caps_override() {
        return c;
    }
    swapper_caps()
}

#[cfg(not(test))]
#[inline(always)]
fn test_caps_override() -> Option<SwapperCaps> {
    None
}

sol! {
    struct SwapperHop {
        uint8 kind;
        address tokenIn;
        address tokenOut;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
        address pool;
    }
    function execute(SwapperHop[] hops, uint256 amountIn, uint256 minAmountOut) external returns (uint256 amountOut);
    function forward(address to, uint256 value, bytes data, address[] tokens) external returns (bytes memory);
    function executeResolve(address[] candidates, address quote, uint256 amountIn, uint256 minAmountOut) external returns (address token, uint256 amountOut);
}

pub const PATCHED_GAS_LIMIT: u128 = 3_000_000;
pub const RESOLVE_GAS_LIMIT: u128 = 1_500_000;
pub const APPROVE_GAS_LIMIT: u128 = 100_000;
pub const SWEEP_GAS_LIMIT: u128 = 200_000;

sol! {
    function approve(address spender, uint256 amount) external returns (bool);
    function sweepToken(address token, uint256 amount, address to) external;
}

pub fn encode_approve(token: Address, spender: Address) -> Call {
    Call {
        to: token,
        value: U256::ZERO,
        calldata: approveCall {
            spender,
            amount: U256::MAX,
        }
        .abi_encode(),
    }
}

pub fn encode_sweep(token: Address, amount: U256, to: Address, ctx: &EncodeCtx) -> Call {
    Call {
        to: ctx.swapper,
        value: U256::ZERO,
        calldata: sweepTokenCall { token, amount, to }.abi_encode(),
    }
}

fn weth_native_wrap(a: Address, b: Address) -> bool {
    (a == WETH && b.is_zero()) || (a.is_zero() && b == WETH)
}

fn uniswap_hops(route: &Route) -> Result<&[Hop], EncodeSkip> {
    match route {
        Route::Uniswap(h) if h.is_empty() => Err(EncodeSkip::EmptyRoute),
        Route::Uniswap(h) => Ok(h),
        Route::Direct { .. } | Route::Passthrough { .. } => Err(EncodeSkip::NotUniswap),
    }
}

fn check_contiguous(hops: &[Hop]) -> Result<(), EncodeSkip> {
    for w in hops.windows(2) {
        if w[0].token_out == w[1].token_in {
            continue;
        }
        if weth_native_wrap(w[0].token_out, w[1].token_in) {
            continue; // MirrorSwapper bridges; do not rewrite hops
        }
        return Err(EncodeSkip::BrokenPath);
    }
    Ok(())
}

/// The hop kinds `map_hop` translates into a swapper hop. Everything else is
/// `BadCommandType` (or `CurveUnsupported` for kind 3 without caps) and the route is
/// never fired. The oracle sweep uses this to check only what would actually be
/// fired. Kept as an independent list on purpose:
/// `fireable_command_type_agrees_with_map_hop_for_every_value` cross-checks it
/// against `map_hop`'s arms for all 256 values under both caps settings, so the two
/// cannot drift. Kind 3 (Pons curve) is fireable only when the swapper has it.
pub(crate) fn fireable_command_type(ct: u8) -> bool {
    matches!(ct, 0 | 1 | 2 | 12) || (ct == 3 && caps().pons_curve)
}

fn map_hop(h: &Hop) -> Result<SwapperHop, EncodeSkip> {
    match h.command_type {
        // Track B (Task 21-Sigma, after Task 4): HopVenue::Curve → kind-3 hop under caps.
        // gmgn ct 27 (Pons curve buy, `payer` = curve address) is NOT mapped here: its hop
        // carries the curve, not the meme/quote orientation `_swapCurve` needs (Track B).
        3 => {
            if !caps().pons_curve {
                return Err(EncodeSkip::CurveUnsupported);
            }
            Ok(SwapperHop {
                kind: 3,
                tokenIn: h.token_in,
                tokenOut: h.token_out,
                fee: Default::default(),
                tickSpacing: Default::default(),
                hooks: Address::ZERO,
                pool: Address::ZERO,
            })
        }
        0 => Ok(SwapperHop {
            kind: 0,
            tokenIn: h.token_in,
            tokenOut: h.token_out,
            fee: Default::default(),
            tickSpacing: Default::default(),
            hooks: Address::ZERO,
            pool: h.payer,
        }),
        1 | 12 => Ok(SwapperHop {
            kind: 1,
            tokenIn: h.token_in,
            tokenOut: h.token_out,
            fee: h.fee.try_into().map_err(|_| EncodeSkip::BadCommandType)?,
            tickSpacing: h
                .tick_spacing
                .try_into()
                .map_err(|_| EncodeSkip::BadCommandType)?,
            hooks: h.hooks,
            pool: h.payer,
        }),
        2 => {
            if !(h.pool_manager.is_zero() || h.pool_manager == POOL_MANAGER) {
                return Err(EncodeSkip::BadPoolManager);
            }
            Ok(SwapperHop {
                kind: 2,
                tokenIn: h.token_in,
                tokenOut: h.token_out,
                fee: h.fee.try_into().map_err(|_| EncodeSkip::BadCommandType)?,
                tickSpacing: h
                    .tick_spacing
                    .try_into()
                    .map_err(|_| EncodeSkip::BadCommandType)?,
                hooks: h.hooks,
                pool: Address::ZERO,
            })
        }
        _ => Err(EncodeSkip::BadCommandType),
    }
}

fn encode_execute(
    hops: &[Hop],
    amount: U256,
    min_out: U256,
    ctx: &EncodeCtx,
) -> Result<Call, EncodeSkip> {
    check_contiguous(hops)?;
    let mut out = Vec::with_capacity(hops.len());
    for h in hops {
        out.push(map_hop(h)?);
    }
    let data = executeCall {
        hops: out,
        amountIn: amount,
        minAmountOut: min_out,
    }
    .abi_encode();
    Ok(Call {
        to: ctx.swapper,
        value: U256::ZERO,
        calldata: data,
    })
}

pub fn encode_uniswap_buy(
    trade: &LeaderTrade,
    size: U256,
    min_out: U256,
    ctx: &EncodeCtx,
) -> Result<Call, EncodeSkip> {
    let hops = uniswap_hops(&trade.route)?;
    if !is_funding_asset(hops[0].token_in) {
        return Err(EncodeSkip::NotFundingAsset);
    }
    if !plausible_meme(trade.token) {
        return Err(EncodeSkip::ImplausibleMeme);
    }
    encode_execute(hops, size, min_out, ctx)
}

pub fn encode_uniswap_sell(
    p: &Position,
    amount: U256,
    min_out: U256,
    ctx: &EncodeCtx,
) -> Result<Call, EncodeSkip> {
    let hops = uniswap_hops(&p.route)?;
    let reversed: Vec<Hop> = hops
        .iter()
        .rev()
        .map(|h| Hop {
            command_type: h.command_type,
            token_in: h.token_out,
            token_out: h.token_in,
            fee: h.fee,
            tick_spacing: h.tick_spacing,
            hooks: h.hooks,
            payer: h.payer,
            pool_manager: h.pool_manager,
            execute_in_phase2: h.execute_in_phase2,
        })
        .collect();
    let dest = reversed.last().unwrap().token_out;
    if dest != p.funding_asset && !weth_native_wrap(dest, p.funding_asset) {
        return Err(EncodeSkip::NotFundingAsset);
    }
    encode_execute(&reversed, amount, min_out, ctx)
}

pub fn encode_direct_buy(
    trade: &LeaderTrade,
    size: U256,
    min_out: U256,
    ctx: &EncodeCtx,
) -> Result<Call, EncodeSkip> {
    let Route::Direct { to, selector } = trade.route else {
        return Err(EncodeSkip::NotDirect);
    };
    if selector != BUY {
        return Err(EncodeSkip::BadCommandType);
    }
    // The EOA pays the curve directly (one call, no swapper hop) but the bag
    // lands in the swapper when it can sell curve tokens (kind 3): every exit —
    // curve sell, graduated-pool sell, `executeResolve` — then runs from one
    // place, like every router venue. Without kind 3 the EOA keeps the bag and
    // sells straight to the curve (`encode_direct_sell`).
    let recipient = if caps().pons_curve {
        ctx.swapper
    } else {
        ctx.recipient
    };
    let calldata = buyCall {
        quoteIn: size,
        minTokensOut: min_out,
        recipient,
    }
    .abi_encode();
    Ok(Call {
        to,
        value: size,
        calldata,
    })
}

/// Sell a swapper-held curve bag (`Route::Direct` to a Pons curve) through
/// `execute` with one kind-3 hop, token → native. The counterpart of
/// `encode_direct_buy` landing the bag in the swapper. `CurveUnsupported`
/// without the kind-3 cap.
pub fn encode_curve_sell(
    p: &Position,
    amount: U256,
    min_out: U256,
    ctx: &EncodeCtx,
) -> Result<Call, EncodeSkip> {
    let Route::Direct { .. } = p.route else {
        return Err(EncodeSkip::NotDirect);
    };
    if p.token.is_zero() {
        return Err(EncodeSkip::NotDirect);
    }
    let hop = Hop {
        command_type: 3,
        token_in: p.token,
        token_out: Address::ZERO,
        fee: 0,
        tick_spacing: 0,
        hooks: Address::ZERO,
        payer: Address::ZERO,
        pool_manager: Address::ZERO,
        execute_in_phase2: true,
    };
    encode_execute(&[hop], amount, min_out, ctx)
}

pub fn encode_direct_sell(
    p: &Position,
    amount: U256,
    min_out: U256,
    ctx: &EncodeCtx,
) -> Result<Call, EncodeSkip> {
    let Route::Direct { to, selector: _ } = p.route else {
        return Err(EncodeSkip::NotDirect);
    };
    let calldata = sellCall {
        tokensIn: amount,
        minQuoteOut: min_out,
        recipient: ctx.recipient,
    }
    .abi_encode();
    Ok(Call {
        to,
        value: U256::ZERO,
        calldata,
    })
}

/// Wrap a rewritten leader buy as `MirrorSwapper.forward`. Outer value is 0;
/// `inner.value` is spent from the swapper's native float.
pub fn encode_forward(inner: &Call, tokens: &[Address], ctx: &EncodeCtx) -> Call {
    Call {
        to: ctx.swapper,
        value: U256::ZERO,
        calldata: forwardCall {
            to: inner.to,
            value: inner.value,
            data: inner.calldata.clone().into(),
            tokens: tokens.to_vec(),
        }
        .abi_encode(),
    }
}

/// Packed PatchedCopy sell: on-chain token pick + curve/V3/V2 route.
pub fn encode_resolve(
    candidates: &[Address],
    quote: Address,
    amount_in: U256,
    min_out: U256,
    ctx: &EncodeCtx,
) -> Call {
    Call {
        to: ctx.swapper,
        value: U256::ZERO,
        calldata: executeResolveCall {
            candidates: candidates.to_vec(),
            quote,
            amountIn: amount_in,
            minAmountOut: min_out,
        }
        .abi_encode(),
    }
}

// ---- test-only caps override. Everything above this line is production. It lives
// here, not at the top, because the `phase2_guards` / `encode_source_has_no_rpc`
// source checks treat everything before the first test-cfg attribute as production
// and this must not shorten what they scan.
#[cfg(test)]
thread_local! {
    // Per-thread so a `with_caps(true)` test cannot leak into the caps-off census
    // tests running concurrently on other test threads.
    static TEST_CAPS: std::cell::Cell<Option<SwapperCaps>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn test_caps_override() -> Option<SwapperCaps> {
    TEST_CAPS.with(|c| c.get())
}

/// Run `f` with `caps()` returning `caps` on this thread only; restores the previous
/// override afterwards. Test-only: production has no way to override the environment.
#[cfg(test)]
pub fn with_caps<R>(caps: SwapperCaps, f: impl FnOnce() -> R) -> R {
    let prev = TEST_CAPS.with(|c| c.replace(Some(caps)));
    let r = f();
    TEST_CAPS.with(|c| c.set(prev));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e492::{E492Venue, E492_ROUTER};
    use crate::index::WarmIndex;
    use crate::pons::{sellCall, SELL};
    use crate::types::{Decoded, FeedTx, MinOutBasis, Position, Route, VenueId};
    use crate::venue::Venue;
    use alloy::primitives::{address, Address, Bytes, B256, U256};
    use alloy::sol_types::SolCall;

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    fn trade_from_bin(to: Address, bin: &[u8]) -> crate::types::LeaderTrade {
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: address!("2a16E2aAA49774d4446b1B5732872CF932396b00"),
            to,
            value: U256::ZERO,
            input: Bytes::copy_from_slice(bin),
        };
        match E492Venue.decode(&tx, &WarmIndex::default()) {
            Decoded::Exact(t) => t,
            _ => panic!("exact"),
        }
    }

    const ON: SwapperCaps = SwapperCaps {
        pons_curve: true,
        resolve: false,
    };

    fn assert_fireable_agrees_with_map_hop() {
        for ct in 0..=u8::MAX {
            let hop = Hop {
                command_type: ct,
                token_in: Address::repeat_byte(0x01),
                token_out: Address::repeat_byte(0x02),
                fee: 3000,
                tick_spacing: 60,
                hooks: Address::ZERO,
                payer: Address::repeat_byte(0x03),
                pool_manager: Address::ZERO,
                execute_in_phase2: true,
            };
            assert_eq!(
                map_hop(&hop).is_ok(),
                fireable_command_type(ct),
                "command type {ct} (caps {:?})",
                caps()
            );
        }
        assert!(fireable_command_type(0) && fireable_command_type(12));
        assert!(!fireable_command_type(5) && !fireable_command_type(27));
    }

    /// The cross-check must hold under both caps settings: kind 3 is fireable exactly
    /// when the swapper has it, and `map_hop` agrees.
    #[test]
    fn fireable_command_type_agrees_with_map_hop_for_every_value() {
        assert_fireable_agrees_with_map_hop();
        assert!(!fireable_command_type(3), "caps off by default");
        with_caps(ON, || {
            assert_fireable_agrees_with_map_hop();
            assert!(fireable_command_type(3), "caps on");
        });
        assert!(!fireable_command_type(3), "override restored");
    }

    /// The caps-off pins (3a13 census / oracle / x39 tape shape, every `map_hop` kind-3
    /// refusal) assume the default. They must not silently depend on the developer's
    /// shell exporting the flag.
    #[test]
    fn caps_env_is_unset_in_the_test_process() {
        assert!(
            std::env::var("MIRROR_SWAPPER_PONS_CURVE").is_err(),
            "MIRROR_SWAPPER_PONS_CURVE is set in the test process — unset it; caps-off pins assume the default"
        );
        assert!(
            std::env::var("MIRROR_SWAPPER_RESOLVE").is_err(),
            "MIRROR_SWAPPER_RESOLVE is set in the test process — unset it"
        );
        assert_eq!(swapper_caps(), SwapperCaps::default());
    }

    #[test]
    fn caps_default_off_and_with_caps_is_scoped_to_the_thread() {
        assert_eq!(caps(), SwapperCaps::default());
        assert!(!caps().pons_curve);
        with_caps(ON, || {
            assert!(caps().pons_curve);
            // Another thread does not see this thread's override.
            let other = std::thread::spawn(|| caps().pons_curve).join().unwrap();
            assert!(!other, "with_caps leaked across threads");
        });
        assert!(!caps().pons_curve);
    }

    #[test]
    fn ct3_maps_to_kind3_only_when_caps_on() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = t.route {
            hops[0].command_type = 3;
            hops[0].payer = Address::ZERO;
        }
        // default (caps off)
        assert_eq!(
            encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::CurveUnsupported
        );
        with_caps(ON, || {
            let call = encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap();
            assert!(call.value.is_zero(), "swapper spends its own float");
            let d = executeCall::abi_decode(&call.calldata, true).unwrap();
            assert_eq!(d.hops[0].kind, 3);
            assert_eq!(d.hops[0].pool, Address::ZERO);
            assert_eq!(d.hops[0].hooks, Address::ZERO);
            assert!(d.hops[0].fee.is_zero() && d.hops[0].tickSpacing.is_zero());
            assert_eq!(d.hops[0].tokenIn, USDG);
            assert_eq!(d.hops[1].kind, 2, "the following hop is untouched");
        });
    }

    /// Task 22 encode test, on the real 3a13 Pons buy 0x1255e707… (`WETH → meme` via the
    /// Pons inner, msg.value 0.05 ETH) through `X39Venue::encode_buy`, i.e. exactly what
    /// `mirror-encode --pons-curve` emits for that row. Caps on: a single `[kind 3]`
    /// hop, `tokenIn == address(0)`, `tokenOut == meme`, and `call.value == 0` — the
    /// plan text's "value equal to --size" is wrong: `execute` is `onlyOwner` and the
    /// swapper funds native hops from its own float (`_swapCurve` pays the curve with
    /// contract balance), so no ETH rides along with the call. Caps off: the row does
    /// not decode at all (`CurveHopB1`), so `mirror-encode` emits zero kind-3 lines.
    #[test]
    fn x39_pons_buy_encodes_kind3_only_native_in_value_zero_under_caps() {
        use crate::x39::X39Venue;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let bin = std::fs::read(dir.join("x39_3a13_buy_pons_1255.bin")).unwrap();
        let m: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("x39_3a13_fixtures.json")).unwrap(),
        )
        .unwrap();
        let fx = &m["x39_3a13_buy_pons_1255"];
        let tx = FeedTx {
            tx_hash: fx["tx_hash"].as_str().unwrap().parse().unwrap(),
            from: fx["from"].as_str().unwrap().parse().unwrap(),
            to: fx["to"].as_str().unwrap().parse().unwrap(),
            value: U256::from_str_radix(fx["value"].as_str().unwrap(), 10).unwrap(),
            input: Bytes::from(bin),
        };
        let idx = WarmIndex::default();
        let size = U256::from(1_000_000_000_000_000u128); // --size 0.001 ETH

        // Caps off: not Exact → nothing to encode; a forced kind-3 hop is CurveUnsupported.
        assert!(matches!(X39Venue.decode(&tx, &idx), Decoded::None));
        assert_eq!(
            X39Venue.unadapted(&tx),
            Some(crate::types::UnadaptedReason::CurveHopB1)
        );

        with_caps(ON, || {
            let Decoded::Exact(t) = X39Venue.decode(&tx, &idx) else {
                panic!("Exact under caps")
            };
            assert!(!t.is_sell);
            assert_eq!(
                t.token,
                address!("88b21688a8bfe71fbcb3ea62fd96dc1f94c25e81")
            );
            let call = X39Venue
                .encode_buy(&t, size, U256::from(1), &ctx())
                .unwrap();
            assert_eq!(call.to, ctx().swapper);
            assert_eq!(
                call.value,
                U256::ZERO,
                "swapper pays the curve from its float"
            );
            let d = executeCall::abi_decode(&call.calldata, true).unwrap();
            assert_eq!(d.amountIn, size, "--size lands in amountIn, not in value");
            assert_eq!(d.minAmountOut, U256::from(1));
            assert_eq!(
                d.hops.iter().map(|h| h.kind).collect::<Vec<_>>(),
                vec![3],
                "kind-3 only"
            );
            assert_eq!(d.hops[0].tokenIn, Address::ZERO);
            assert_eq!(d.hops[0].tokenOut, t.token);
            assert!(d.hops[0].pool.is_zero() && d.hops[0].hooks.is_zero());
        });
    }

    /// A native-quoted single-hop curve buy (`0x0 → meme`, kind 3) is what x39 emits
    /// for a Pons buy: `Address::ZERO` is a funding asset, so it encodes.
    #[test]
    fn native_single_hop_curve_buy_encodes_under_caps() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        t.route = Route::Uniswap(vec![Hop {
            command_type: 3,
            token_in: Address::ZERO,
            token_out: t.token,
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        }]);
        assert_eq!(
            encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::CurveUnsupported
        );
        with_caps(ON, || {
            let call = encode_uniswap_buy(&t, U256::from(7), U256::from(1), &ctx()).unwrap();
            let d = executeCall::abi_decode(&call.calldata, true).unwrap();
            assert_eq!(d.hops.len(), 1);
            assert_eq!(d.hops[0].kind, 3);
            assert!(d.hops[0].tokenIn.is_zero());
            assert_eq!(d.hops[0].tokenOut, t.token);
            assert_eq!(d.amountIn, U256::from(7));
        });
    }

    #[test]
    fn native_single_hop_curve_sell_reverses_under_caps() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        t.route = Route::Uniswap(vec![Hop {
            command_type: 3,
            token_in: Address::ZERO,
            token_out: t.token,
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        }]);
        let p = Position {
            token: t.token,
            amount: U256::from(9),
            funding_asset: WETH,
            route: t.route.clone(),
            venue: crate::types::VenueId::Gmgn,
            leader: t.leader,
            exit_mode: crate::types::ExitMode::MirrorOrTimer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 900,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        with_caps(ON, || {
            let call = encode_uniswap_sell(&p, U256::from(9), U256::from(1), &ctx()).unwrap();
            let d = executeCall::abi_decode(&call.calldata, true).unwrap();
            assert_eq!(d.hops.len(), 1);
            assert_eq!(d.hops[0].kind, 3);
            assert_eq!(d.hops[0].tokenIn, t.token);
            assert!(d.hops[0].tokenOut.is_zero());
            assert_eq!(d.amountIn, U256::from(9));
        });
    }

    #[test]
    fn elon_usdg_encodes_execute_to_swapper_value_zero() {
        let t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        let call =
            encode_uniswap_buy(&t, U256::from(100_000_000u64), U256::from(1), &ctx()).unwrap();
        assert_eq!(call.to, ctx().swapper);
        assert!(call.value.is_zero());
        assert_eq!(&call.calldata[..4], executeCall::SELECTOR.as_slice());
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.amountIn, U256::from(100_000_000u64));
        assert_eq!(decoded.minAmountOut, U256::from(1));
        assert_eq!(decoded.hops.len(), 2);
        assert_eq!(decoded.hops[0].kind, 2); // elon hop-0 is ct 2
        assert_eq!(decoded.hops[0].tokenIn, USDG);
        assert_eq!(decoded.hops[1].tokenOut, t.token);
        assert!(decoded.hops.iter().all(|h| h.pool.is_zero() || h.kind != 2));
    }

    #[test]
    fn x17z_encodes_verbatim_weth_then_native() {
        let t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_x17z.bin"));
        let call =
            encode_uniswap_buy(&t, U256::from(100_000_000u64), U256::from(1), &ctx()).unwrap();
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops.len(), 2);
        assert_eq!(decoded.hops[0].tokenIn, USDG);
        assert_eq!(decoded.hops[0].tokenOut, WETH);
        assert!(decoded.hops[1].tokenIn.is_zero());
        assert_eq!(decoded.hops[1].tokenOut, t.token);
        assert_eq!(decoded.hops[0].kind, 1);
        assert_eq!(decoded.hops[1].kind, 2);
    }

    #[test]
    fn hop0_meme_is_not_funding_asset() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = t.route {
            hops[0].token_in = address!("38c4d77938821037D3A42C7Da0519ee5A9158cAD");
        }
        let err = encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err();
        assert_eq!(err, EncodeSkip::NotFundingAsset);
    }

    #[test]
    fn min_out_class_token_is_implausible_meme() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        t.token = address!("0000000000000000001a3de809d644a478dca23d");
        assert_eq!(
            encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::ImplausibleMeme
        );
    }

    #[test]
    fn ct0_hop_encodes_kind_zero() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = t.route {
            hops[0].command_type = 0;
        }
        let call = encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap();
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops[0].kind, 0);
        if let Route::Uniswap(hops) = &t.route {
            assert_eq!(decoded.hops[0].pool, hops[0].payer);
        }
    }

    #[test]
    fn ct4_hop_is_bad_command_type() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = t.route {
            hops[0].command_type = 4;
        }
        assert_eq!(
            encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::BadCommandType
        );
    }

    #[test]
    fn ct20_stays_bad_command_type() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = t.route {
            hops[0].command_type = 20;
        }
        assert_eq!(
            encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::BadCommandType
        );
        // Caps do not widen anything but kind 3.
        with_caps(ON, || {
            assert_eq!(
                encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
                EncodeSkip::BadCommandType
            );
        });
    }

    /// gmgn ct 27 is a Pons curve buy whose hop carries the curve address in `payer`,
    /// not the meme/quote orientation kind 3 needs — it stays unfireable under caps.
    #[test]
    fn ct27_stays_bad_command_type_even_with_caps() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = t.route {
            hops[0].command_type = 27;
        }
        with_caps(ON, || {
            assert_eq!(
                encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
                EncodeSkip::BadCommandType
            );
        });
    }

    #[test]
    fn ct12_encodes_kind_one_pool_is_payer() {
        let t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_ct12.bin"));
        let Route::Uniswap(hops) = &t.route else {
            panic!()
        };
        assert_eq!(hops[0].command_type, 12);
        assert_eq!(hops[1].command_type, 2);
        let call =
            encode_uniswap_buy(&t, U256::from(20_000_000u64), U256::from(1), &ctx()).unwrap();
        assert!(call.value.is_zero());
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops.len(), 2);
        assert_eq!(decoded.hops[0].kind, 1);
        assert_eq!(decoded.hops[0].pool, hops[0].payer);
        assert_eq!(decoded.hops[0].tokenIn, USDG);
        assert_eq!(decoded.hops[1].kind, 2);
        assert_eq!(decoded.hops[1].tokenOut, t.token);
    }

    #[test]
    fn ct12_sell_reverses_v4_then_v3_back_to_usdg() {
        let buy = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_ct12.bin"));
        let Route::Uniswap(hops) = &buy.route else {
            panic!()
        };
        let p = Position {
            token: buy.token,
            amount: U256::from(1),
            funding_asset: USDG,
            route: buy.route.clone(),
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: crate::types::ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        let call = encode_uniswap_sell(&p, U256::from(9), U256::from(1), &ctx()).unwrap();
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops.len(), 2);
        assert_eq!(decoded.hops[0].kind, 2);
        assert_eq!(decoded.hops[0].tokenIn, hops[1].token_out);
        assert_eq!(decoded.hops[0].tokenOut, hops[1].token_in);
        assert_eq!(decoded.hops[1].kind, 1);
        assert_eq!(decoded.hops[1].tokenIn, hops[0].token_out);
        assert_eq!(decoded.hops[1].tokenOut, USDG);
        assert_eq!(decoded.hops[1].pool, hops[0].payer);
        assert!(call.value.is_zero());
    }

    #[test]
    fn v4_foreign_pool_manager_is_skipped() {
        let mut t = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        if let Route::Uniswap(ref mut hops) = t.route {
            hops[0].pool_manager = Address::repeat_byte(0x99);
        }
        assert_eq!(
            encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::BadPoolManager
        );
    }

    #[test]
    fn encode_source_has_no_rpc() {
        let src = include_str!("encode.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        for needle in [
            "Provider",
            "estimateGas",
            "eth_sendRawTransaction",
            "reqwest",
        ] {
            assert!(!production.contains(needle), "{needle}");
        }
    }

    #[test]
    fn uniswap_sell_reverses_elon_hops_back_to_usdg() {
        let buy = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_elon.bin"));
        let Route::Uniswap(hops) = &buy.route else {
            panic!()
        };
        let p = Position {
            token: buy.token,
            amount: U256::from(1),
            funding_asset: USDG,
            route: buy.route.clone(),
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: crate::types::ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        let call = encode_uniswap_sell(&p, U256::from(9), U256::from(1), &ctx()).unwrap();
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops[0].tokenIn, hops[1].token_out);
        assert_eq!(decoded.hops.last().unwrap().tokenOut, USDG);
        assert_eq!(call.to, ctx().swapper);
        assert!(call.value.is_zero());
        assert_eq!(decoded.amountIn, U256::from(9));
        assert_eq!(decoded.minAmountOut, U256::from(1));
    }

    #[test]
    fn uniswap_sell_reverses_x17z_wrap_back_to_usdg() {
        let buy = trade_from_bin(E492_ROUTER, include_bytes!("../testdata/e492_x17z.bin"));
        let Route::Uniswap(hops) = &buy.route else {
            panic!()
        };
        let p = Position {
            token: buy.token,
            amount: U256::from(1),
            funding_asset: USDG,
            route: buy.route.clone(),
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: crate::types::ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        let call = encode_uniswap_sell(&p, U256::from(9), U256::from(1), &ctx()).unwrap();
        let decoded = executeCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.hops.len(), 2);
        assert_eq!(decoded.hops[0].tokenIn, hops[1].token_out);
        assert!(decoded.hops[0].tokenOut.is_zero());
        assert_eq!(decoded.hops[1].tokenIn, WETH);
        assert_eq!(decoded.hops[1].tokenOut, USDG);
        assert_eq!(decoded.hops[0].kind, 2);
        assert_eq!(decoded.hops[1].kind, 1);
    }

    #[test]
    fn pons_sell_is_curve_sell_value_zero() {
        let curve = Address::repeat_byte(0x42);
        let p = Position {
            token: Address::repeat_byte(0x43),
            amount: U256::from(1),
            funding_asset: Address::ZERO,
            route: Route::Direct {
                to: curve,
                selector: SELL,
            },
            venue: VenueId::Pons,
            leader: Address::repeat_byte(0xaa),
            exit_mode: crate::types::ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        let call = encode_direct_sell(&p, U256::from(9), U256::from(1), &ctx()).unwrap();
        assert_eq!(call.to, curve);
        assert!(call.value.is_zero());
        assert_eq!(&call.calldata[..4], SELL.as_slice());
        let decoded = sellCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.tokensIn, U256::from(9));
        assert_eq!(decoded.minQuoteOut, U256::from(1));
        assert_eq!(decoded.recipient, ctx().recipient);
    }

    fn passthrough_route() -> Route {
        Route::Passthrough {
            to: Address::repeat_byte(0x55),
            selector: [0x11, 0x22, 0x33, 0x44],
            candidates: vec![],
        }
    }

    #[test]
    fn passthrough_encode_sell_is_not_uniswap() {
        let t = crate::types::LeaderTrade {
            tx_hash: B256::ZERO,
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::Patched,
            token: Address::ZERO,
            amount_in: U256::from(1),
            amount_out_min: U256::ZERO,
            route: passthrough_route(),
            min_out_basis: MinOutBasis::None,
            is_sell: false,
            unknown_cmd: 0,
        };
        assert_eq!(
            encode_uniswap_buy(&t, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::NotUniswap
        );
        let p = Position {
            token: Address::ZERO,
            amount: U256::from(1),
            funding_asset: Address::ZERO,
            route: passthrough_route(),
            venue: VenueId::Patched,
            leader: Address::repeat_byte(0xaa),
            exit_mode: crate::types::ExitMode::Timer,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        assert_eq!(
            encode_uniswap_sell(&p, U256::from(1), U256::from(1), &ctx()).unwrap_err(),
            EncodeSkip::NotUniswap
        );
    }

    #[test]
    fn encode_forward_wraps_inner_to_swapper_value_zero() {
        let inner = Call {
            to: Address::repeat_byte(0x55),
            value: U256::from(7),
            calldata: vec![0x11, 0x22, 0x33, 0x44],
        };
        let token = Address::repeat_byte(0xab);
        let call = encode_forward(&inner, &[token], &ctx());
        assert_eq!(call.to, ctx().swapper);
        assert!(call.value.is_zero());
        let decoded = forwardCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.to, inner.to);
        assert_eq!(decoded.value, inner.value);
        assert_eq!(decoded.data.as_ref(), inner.calldata.as_slice());
        assert_eq!(decoded.tokens, vec![token]);
    }

    #[test]
    fn encode_resolve_targets_swapper_value_zero() {
        let meme = Address::repeat_byte(0xab);
        let call = encode_resolve(&[meme], Address::ZERO, U256::from(9), U256::from(1), &ctx());
        assert_eq!(call.to, ctx().swapper);
        assert!(call.value.is_zero());
        let decoded = executeResolveCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.candidates, vec![meme]);
        assert!(decoded.quote.is_zero());
        assert_eq!(decoded.amountIn, U256::from(9));
        assert_eq!(decoded.minAmountOut, U256::from(1));
    }
}
