use alloy::primitives::{address, keccak256, Address, U256};
use alloy::sol;
use alloy::sol_types::SolValue;
use mirror::encode::{encode_uniswap_buy, encode_uniswap_sell};
use mirror::sign::sign_call;
use mirror::types::{
    is_funding_asset, Call, EncodeCtx, ExitMode, Hop, LeaderTrade, MinOutBasis, Position, Route,
    VenueId, POOL_MANAGER, USDG,
};
use mirror::ur::decode_ur;
use mirror::types::FeedTx;

use crate::swap::Side;

pub const PONS: Address = address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044");
/// USDG on this chain has 6 decimals. $1 is 1_000_000 raw.
pub const USDG_PER_DOLLAR: u128 = 1_000_000;

sol! {
    struct PoolKey {
        address currency0;
        address currency1;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
    }
}

#[derive(Clone, Debug)]
pub struct Seen {
    pub pool: [u8; 32],
    pub token: [u8; 20],
    pub spend: [u8; 20],
    pub side: Side,
    pub spend_raw: u128,
    pub trader: Address,
    pub fee: u32,
    pub tick_spacing: i32,
    /// The route as decoded. Hop 0 spends USDG on a buy. Empty means one v4 hop built from `fee`.
    pub hops: Vec<Hop>,
}

/// A route whose funding asset is ETH, WETH, or USDG. The meme pool is the Pons v4 hop.
/// Their funding asset and ours can differ. Our own buy still spends USDG.
pub fn seen_from_tx(tx: &FeedTx) -> Vec<Seen> {
    let Some(decoded) = decode_ur(tx) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for trade in decoded.trades {
        let Route::Uniswap(hops) = &trade.route else {
            continue;
        };
        let Some(seen) = seen_from_hops(hops, trade.amount_in.try_into().unwrap_or(0), tx.from) else {
            continue;
        };
        out.push(seen);
    }
    out
}

pub fn seen_from_hops(hops: &[Hop], amount_in: u128, trader: Address) -> Option<Seen> {
    if hops.is_empty() || !contiguous(hops) {
        return None;
    }
    let spent = hops[0].token_in;
    let received = hops.last().unwrap().token_out;
    let buy = is_funding_asset(spent) && !is_funding_asset(received);
    let sell = is_funding_asset(received) && !is_funding_asset(spent);
    if buy == sell {
        return None;
    }
    let (side, token, spend) = if buy {
        (Side::Buy, received, spent)
    } else {
        (Side::Sell, spent, received)
    };
    let meme = hops.iter().find(|hop| hop.command_type == 2 && hop.hooks == PONS)?;
    Some(Seen {
        pool: pool_id(meme.token_in, meme.token_out, meme.fee, meme.tick_spacing),
        token: token.into(),
        spend: spend.into(),
        side,
        spend_raw: if side == Side::Buy { amount_in } else { 0 },
        trader,
        fee: meme.fee,
        tick_spacing: meme.tick_spacing,
        hops: hops.to_vec(),
    })
}

fn contiguous(hops: &[Hop]) -> bool {
    hops.windows(2).all(|pair| pair[0].token_out == pair[1].token_in)
}

pub fn dollars(spend: &[u8; 20], raw: u128) -> f64 {
    if Address::from(*spend) == USDG {
        raw as f64 / USDG_PER_DOLLAR as f64
    } else {
        0.0
    }
}

/// One `eth_call`: USDG in, pool token out, then the token back to USDG.
pub fn roundtrip_call(
    seen: &Seen,
    usd: u64,
    min_back: u128,
    ctx: &EncodeCtx,
) -> Result<Call, ()> {
    let amount = U256::from(usd) * U256::from(USDG_PER_DOLLAR);
    let hops = our_buy_hops(seen).ok_or(())?;
    let back: Vec<Hop> = hops.iter().rev().map(reverse).collect();
    let mut route = hops;
    route.extend(back);
    let trade = LeaderTrade {
        tx_hash: Default::default(),
        leader: Address::ZERO,
        venue: VenueId::Ur,
        token: Address::from(seen.token),
        amount_in: amount,
        amount_out_min: U256::from(min_back),
        route: Route::Uniswap(route),
        min_out_basis: MinOutBasis::AbsoluteFloor,
        is_sell: false,
        unknown_cmd: 0,
    };
    encode_uniswap_buy(&trade, amount, U256::from(min_back), ctx).map_err(|_| ())
}

pub fn buy_call(seen: &Seen, usd: u64, min_out: u128, ctx: &EncodeCtx) -> Result<Call, ()> {
    let amount = U256::from(usd) * U256::from(USDG_PER_DOLLAR);
    let route = our_buy_hops(seen).ok_or(())?;
    let trade = LeaderTrade {
        tx_hash: Default::default(),
        leader: Address::ZERO,
        venue: VenueId::Ur,
        token: Address::from(seen.token),
        amount_in: amount,
        amount_out_min: U256::from(min_out),
        route: Route::Uniswap(route),
        min_out_basis: MinOutBasis::AbsoluteFloor,
        is_sell: false,
        unknown_cmd: 0,
    };
    encode_uniswap_buy(&trade, amount, U256::from(min_out), ctx).map_err(|_| ())
}

pub fn sell_call(seen: &Seen, token_raw: U256, min_back: u128, ctx: &EncodeCtx) -> Result<Call, ()> {
    let route = our_buy_hops(seen).ok_or(())?;
    let position = Position {
        token: Address::from(seen.token),
        amount: token_raw,
        funding_asset: USDG,
        route: Route::Uniswap(route),
        venue: VenueId::Ur,
        leader: Address::ZERO,
        exit_mode: ExitMode::Timer,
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
        hold_secs: 0,
        exit_min_out: U256::from(min_back),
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
    encode_uniswap_sell(&position, token_raw, U256::from(min_back), ctx).map_err(|_| ())
}

pub fn sign(signer: &alloy::signers::local::PrivateKeySigner, nonce: u64, call: &Call) -> Vec<u8> {
    sign_call(signer, nonce, call, 1_200_000, 1_000_000_000)
}

/// Our buy spends USDG. Their hop is kept when it already spends USDG into the meme.
/// A different funding asset stays on the tape. The USDG hop into their quote has to be one we have already seen.
fn our_buy_hops(seen: &Seen) -> Option<Vec<Hop>> {
    usdg_buy_hops(seen, &[])
}

/// USDG into the meme. If the meme hop's other token is not USDG, `known` must contain the USDG hop into that token.
pub fn usdg_buy_hops(seen: &Seen, known: &[Hop]) -> Option<Vec<Hop>> {
    if seen.hops.is_empty() {
        if Address::from(seen.spend) == USDG {
            return Some(vec![buy_hop(seen)]);
        }
        let meme = buy_hop(seen);
        let prefix = known.iter().find(|hop| hop.token_in == USDG && hop.token_out == meme.token_in)?.clone();
        return Some(vec![prefix, meme]);
    }
    let meme_token = Address::from(seen.token);
    let meme = seen.hops.iter().find(|hop| hop.command_type == 2 && hop.hooks == PONS)?;
    let meme = if meme.token_out == meme_token {
        meme.clone()
    } else if meme.token_in == meme_token {
        reverse(meme)
    } else {
        return None;
    };
    if meme.token_in == USDG {
        return Some(vec![meme]);
    }
    let prefix = known
        .iter()
        .chain(seen.hops.iter())
        .find(|hop| hop.token_in == USDG && hop.token_out == meme.token_in)?
        .clone();
    Some(vec![prefix, meme])
}

fn buy_hop(seen: &Seen) -> Hop {
    Hop {
        command_type: 2,
        token_in: Address::from(seen.spend),
        token_out: Address::from(seen.token),
        fee: seen.fee,
        tick_spacing: seen.tick_spacing,
        hooks: PONS,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: true,
    }
}

fn reverse(hop: &Hop) -> Hop {
    Hop {
        token_in: hop.token_out,
        token_out: hop.token_in,
        ..hop.clone()
    }
}

fn pool_id(spend: Address, token: Address, fee: u32, tick_spacing: i32) -> [u8; 32] {
    let (currency0, currency1) = if spend < token {
        (spend, token)
    } else {
        (token, spend)
    };
    let key = PoolKey {
        currency0,
        currency1,
        fee: fee.try_into().unwrap_or_default(),
        tickSpacing: tick_spacing.try_into().unwrap_or_default(),
        hooks: PONS,
    };
    keccak256(key.abi_encode()).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::{Bytes, B256};
    use alloy::sol_types::{SolCall, SolValue};
    use mirror::ur::{UR_EXECUTE, UR_ROUTER};

    sol! {
        function execute(bytes commands, bytes[] inputs, uint256 deadline) external payable;
        struct Single {
            PoolKey poolKey;
            bool zeroForOne;
            uint128 amountIn;
            uint128 amountOutMinimum;
            bytes hookData;
        }
    }

    pub(crate) fn usdg_buy(amount: u128, from: Address) -> (FeedTx, Seen) {
        let token = address!("1111111111111111111111111111111111111111");
        let (currency0, currency1, zero_for_one) = if USDG < token {
            (USDG, token, true)
        } else {
            (token, USDG, false)
        };
        let single = Single {
            poolKey: PoolKey {
                currency0,
                currency1,
                fee: 0u32.try_into().unwrap(),
                tickSpacing: 200i32.try_into().unwrap(),
                hooks: PONS,
            },
            zeroForOne: zero_for_one,
            amountIn: amount,
            amountOutMinimum: 1,
            hookData: Bytes::new(),
        };
        let actions = Bytes::from(vec![0x06u8]);
        let params = vec![Bytes::from(single.abi_encode())];
        let input = (actions, params).abi_encode_params();
        let calldata = executeCall {
            commands: Bytes::from(vec![0x10u8]),
            inputs: vec![Bytes::from(input)],
            deadline: U256::from(u64::MAX),
        }
        .abi_encode();
        assert_eq!(&calldata[..4], &UR_EXECUTE);
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from,
            to: UR_ROUTER,
            value: U256::ZERO,
            input: Bytes::from(calldata),
        };
        let seen = seen_from_tx(&tx);
        assert_eq!(seen.len(), 1);
        (tx, seen.into_iter().next().unwrap())
    }

    #[test]
    fn a_usdg_buy_names_the_sender_and_the_pool_token() {
        let buyer = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let (_tx, seen) = usdg_buy(600 * USDG_PER_DOLLAR, buyer);
        assert_eq!(seen.side, Side::Buy);
        assert_eq!(seen.trader, buyer);
        assert_eq!(seen.spend, <[u8; 20]>::from(USDG));
        assert_eq!(dollars(&seen.spend, seen.spend_raw), 600.0);
        assert_ne!(Address::from(seen.token), USDG);
    }

    #[test]
    fn roundtrip_and_sell_encode_through_the_swapper_and_sign() {
        let (_tx, seen) = usdg_buy(
            600 * USDG_PER_DOLLAR,
            address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        );
        let ctx = EncodeCtx {
            swapper: address!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
            recipient: address!("cccccccccccccccccccccccccccccccccccccccc"),
        };
        let round = roundtrip_call(&seen, 600, 1, &ctx).unwrap();
        assert_eq!(round.to, ctx.swapper);
        assert!(round.value.is_zero());
        assert!(round.calldata.len() > 4);
        let sell = sell_call(&seen, U256::from(50), 1, &ctx).unwrap();
        assert_eq!(sell.to, ctx.swapper);
        assert!(sell.value.is_zero());
        let signer: alloy::signers::local::PrivateKeySigner =
            "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80"
                .parse()
                .unwrap();
        let raw = sign(&signer, 3, &sell);
        assert!(!raw.is_empty());
    }

    #[test]
    fn a_stock_quoted_pool_spends_usdg_across_both_hops() {
        let aapl = address!("aF3D76f1834A1d425780943C99Ea8A608f8a93f9");
        let meme = address!("1111111111111111111111111111111111111111");
        let hops = vec![
            Hop {
                command_type: 12,
                token_in: USDG,
                token_out: aapl,
                fee: 0,
                tick_spacing: 1,
                hooks: Address::ZERO,
                payer: address!("19D55ABa3E5d2C389B7011c634725136dFDcaE33"),
                pool_manager: Address::ZERO,
                execute_in_phase2: true,
            },
            Hop {
                command_type: 2,
                token_in: aapl,
                token_out: meme,
                fee: 0,
                tick_spacing: 200,
                hooks: PONS,
                payer: Address::ZERO,
                pool_manager: POOL_MANAGER,
                execute_in_phase2: true,
            },
        ];
        let seen = seen_from_hops(&hops, 100 * USDG_PER_DOLLAR, Address::ZERO).unwrap();
        assert_eq!(seen.hops.len(), 2);
        assert_eq!(seen.spend, <[u8; 20]>::from(USDG));
        assert_eq!(dollars(&seen.spend, seen.spend_raw), 100.0);
        assert_eq!(seen.token, <[u8; 20]>::from(meme));
    }

    #[test]
    fn an_eth_buy_of_the_same_meme_stays_on_the_tape() {
        let meme = address!("1111111111111111111111111111111111111111");
        let hops = vec![
            Hop {
                command_type: 2,
                token_in: Address::ZERO,
                token_out: USDG,
                fee: 0,
                tick_spacing: 1,
                hooks: Address::ZERO,
                payer: Address::ZERO,
                pool_manager: Address::ZERO,
                execute_in_phase2: true,
            },
            Hop {
                command_type: 2,
                token_in: USDG,
                token_out: meme,
                fee: 0,
                tick_spacing: 200,
                hooks: PONS,
                payer: Address::ZERO,
                pool_manager: POOL_MANAGER,
                execute_in_phase2: true,
            },
        ];
        let seen = seen_from_hops(&hops, 1, Address::ZERO).unwrap();
        assert_eq!(seen.token, <[u8; 20]>::from(meme));
        assert_eq!(seen.spend, [0u8; 20]);
        let ctx = EncodeCtx {
            swapper: address!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
            recipient: address!("cccccccccccccccccccccccccccccccccccccccc"),
        };
        let buy = buy_call(&seen, 600, 1, &ctx).unwrap();
        assert!(!buy.calldata.is_empty());
    }

    #[test]
    fn a_direct_weth_buy_uses_a_known_usdg_hop() {
        let meme = address!("1111111111111111111111111111111111111111");
        let direct = Hop {
            command_type: 2,
            token_in: mirror::types::WETH,
            token_out: meme,
            fee: 0,
            tick_spacing: 200,
            hooks: PONS,
            payer: Address::ZERO,
            pool_manager: POOL_MANAGER,
            execute_in_phase2: true,
        };
        let bridge = Hop {
            command_type: 2,
            token_in: USDG,
            token_out: mirror::types::WETH,
            fee: 0,
            tick_spacing: 1,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        };
        let seen = seen_from_hops(&[direct], 1, Address::ZERO).unwrap();
        assert!(usdg_buy_hops(&seen, &[]).is_none());
        let route = usdg_buy_hops(&seen, &[bridge]).unwrap();
        assert_eq!(route.len(), 2);
        assert_eq!(route[0].token_in, USDG);
        assert_eq!(route[0].token_out, mirror::types::WETH);
        assert_eq!(route[1].token_out, meme);
    }
}

#[cfg(test)]
pub(crate) fn sample_buy(from: alloy::primitives::Address) -> mirror::types::FeedTx {
    tests::usdg_buy(600 * USDG_PER_DOLLAR, from).0
}
