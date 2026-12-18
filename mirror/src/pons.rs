use crate::classify::is_static_known;
use crate::encode::{
    caps, encode_curve_sell, encode_direct_buy, encode_direct_sell, encode_uniswap_sell,
};
use crate::index::WarmIndex;
use crate::types::{
    Call, Decoded, EncodeCtx, EncodeSkip, FeedTx, Hop, LeaderTrade, MinOutBasis, Position, Route,
    VenueId, POOL_MANAGER,
};
use crate::venue::Venue;
use alloy::primitives::{address, b256, keccak256, Address, B256, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};

pub const PONS_LAB: Address = address!("e33E9E479dF8802cb0866d5d05258bEc4cF62948");
pub const LAUNCH_AND_BUY: Address = PONS_LAB;
pub const LAUNCH_DEPLOYER: Address = address!("3711cEa4fEAdE896c913c68F01eDa97cB06d1A42");
const PONS_FACTORY: Address = address!("7eD598BcEf8bd9Edd8C97A195C6d13f40801EC7e");
/// Singleton `V2MemeHook` on every graduated Pons v2 pool.
pub const MEME_HOOK: Address = address!("E5e702641Ea86F4ae6cC3cDaeD2B886f976Be044");
/// Graduated pools are keyed `(native, token, fee 0, tickSpacing, MEME_HOOK)`;
/// the tick spacing is a launch parameter. Every native-pair launch seen so far
/// used 200 (older: 60). The sidecar quotes each in order; the one that answers
/// is the pool. A wrong key reverts the quote, it cannot mis-sell.
pub const POOL_TICKS: [i32; 2] = [200, 60];

/// The graduated-pool route for `token`, in buy orientation (native → token) so
/// `encode_uniswap_sell` reverses it exactly like any other v4 bag. Same hop the
/// x39 decoder emits for post-graduation Pons buys (`oracle.rs` pins its PoolId).
pub fn pool_route(token: Address, tick_spacing: i32) -> Route {
    Route::Uniswap(vec![Hop {
        command_type: 2,
        token_in: Address::ZERO,
        token_out: token,
        fee: 0,
        tick_spacing,
        hooks: MEME_HOOK,
        payer: Address::ZERO,
        pool_manager: POOL_MANAGER,
        execute_in_phase2: true,
    }])
}

/// A bag that lives (or lived) on a Pons curve: a Pons `Direct` row, or any
/// router route with a kind-3 hop (GMGN ct-27, x39, Sigma…). These graduate.
pub fn is_curve_bag(p: &Position) -> bool {
    match &p.route {
        Route::Direct { .. } => p.venue == VenueId::Pons,
        Route::Uniswap(hops) => hops.iter().any(|h| h.command_type == 3),
        Route::Passthrough { .. } => false,
    }
}
const FEE_ESCROW: Address = address!("d3AFEB2a57f70eF218Aa82451c51B2fb0416Ac9e");
const BUYBACK_VAULT: Address = address!("42df2a798f82289E177311362e8f5ccC45c1219c");
const PROTOCOL_FEE_RECIPIENT: Address = address!("Fdde5A1e3CDf791DA71E49F817d70C7Ced72Cc36");
pub const BUY: [u8; 4] = [0x59, 0xa8, 0x7b, 0xc1];
pub const LAB: [u8; 4] = [0xf8, 0x5f, 0x8e, 0x41];
pub const SELL: [u8; 4] = [0xd0, 0x4c, 0x69, 0x83];
const PROTOCOL_FEE_SHARE_BPS: u16 = 3_000;
const BUYBACK_BURN_BPS: u16 = 5_000;
const HOOK_FEE_BPS: u16 = 100;
const MAX_INTERNAL_PRICE_IMPACT_BPS: u16 = 300;
const CURVE_FEE_BPS: u64 = 100;
const PHANTOM_QUOTE: u64 = 1_680_000_000_000_000_000;
const GRADUATION_THRESHOLD: u64 = 4_200_000_000_000_000_000;
const SUPPLY_TOKENS: u64 = 1_000_000_000;
const POISON_TOKEN_CEILING: u64 = 0x1_0000;
const CURVE_CREATION_CODE: &[u8] = include_bytes!("../testdata/bytecode/curve.creation.bin");
const TOKEN_CREATION_CODE: &[u8] = include_bytes!("../testdata/bytecode/token.creation.bin");
const CONFIG_0_ECONOMICS: B256 =
    b256!("a9fc75d4203a33fe660e8fa32c74c3aa41c1fda4bf23d3a39b6bc22a1f8b1ca7");

sol! {
    struct Socials {
        string twitter;
        string telegram;
        string discord;
        string website;
        string farcaster;
    }

    struct TokenParams {
        string name;
        string symbol;
        string logo;
        string description;
        Socials socials;
        address creatorFeeRecipient;
        uint16 creatorTaxBps;
        bool buybackEnabled;
        bytes32 expectedEconomics;
        bytes32 salt;
    }

    function launchAndBuy(
        TokenParams params,
        uint256 launchConfigId,
        address pairToken,
        uint256 quoteIn,
        uint256 minTokensOut,
        address recipient,
        address[] snipeTaxExemptions
    );

    function buy(uint256 quoteIn, uint256 minTokensOut, address recipient)
        external
        payable
        returns (uint256 tokensOut);

    function sell(uint256 tokensIn, uint256 minQuoteOut, address recipient)
        external
        returns (uint256 quoteOut);
}

pub struct PonsVenue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LaunchPrediction {
    token: Address,
    curve: Address,
}

impl Venue for PonsVenue {
    fn id(&self) -> VenueId {
        VenueId::Pons
    }

    fn claims(&self, to: Address, selector: [u8; 4], idx: &WarmIndex) -> bool {
        (to == LAUNCH_AND_BUY && selector == LAB)
            || (selector == BUY && !is_static_known(to))
            || (idx.is_pons_curve(to) && selector == SELL)
    }

    fn decode(&self, tx: &FeedTx, idx: &WarmIndex) -> Decoded {
        if tx.to == LAUNCH_AND_BUY && tx.selector() == LAB {
            let Some(predicted) = predict_launch(&tx.input, tx.from) else {
                return Decoded::None;
            };
            let Ok(call) = launchAndBuyCall::abi_decode(&tx.input, true) else {
                return Decoded::None;
            };
            return Decoded::Exact(LeaderTrade {
                tx_hash: tx.tx_hash,
                leader: tx.from,
                venue: VenueId::Pons,
                token: predicted.token,
                amount_in: tx.value,
                amount_out_min: call.minTokensOut,
                route: Route::Direct {
                    to: predicted.curve,
                    selector: BUY,
                },
                min_out_basis: min_out_basis(call.minTokensOut),
                is_sell: false,
                unknown_cmd: 0,
            });
        }

        match tx.selector() {
            BUY => {
                if tx.value.is_zero() {
                    return Decoded::None;
                }
                let Ok(call) = buyCall::abi_decode(&tx.input, true) else {
                    return Decoded::None;
                };
                let token = idx.token_for_curve(tx.to).unwrap_or(tx.to);
                Decoded::Exact(LeaderTrade {
                    tx_hash: tx.tx_hash,
                    leader: tx.from,
                    venue: VenueId::Pons,
                    token,
                    amount_in: tx.value,
                    amount_out_min: call.minTokensOut,
                    route: Route::Direct {
                        to: tx.to,
                        selector: BUY,
                    },
                    min_out_basis: min_out_basis(call.minTokensOut),
                    is_sell: false,
                    unknown_cmd: 0,
                })
            }
            SELL => {
                let Some(token) = idx.token_for_curve(tx.to) else {
                    return Decoded::None;
                };
                if token.is_zero() {
                    return Decoded::None;
                }
                let Ok(call) = sellCall::abi_decode(&tx.input, true) else {
                    return Decoded::None;
                };
                Decoded::Exact(LeaderTrade {
                    tx_hash: tx.tx_hash,
                    leader: tx.from,
                    venue: VenueId::Pons,
                    token,
                    amount_in: call.tokensIn,
                    amount_out_min: call.minQuoteOut,
                    route: Route::Direct {
                        to: tx.to,
                        selector: SELL,
                    },
                    min_out_basis: min_out_basis(call.minQuoteOut),
                    is_sell: true,
                    unknown_cmd: 0,
                })
            }
            _ => Decoded::None,
        }
    }

    fn unadapted(&self, tx: &FeedTx) -> Option<crate::types::UnadaptedReason> {
        if tx.to != LAUNCH_AND_BUY || tx.selector() != LAB {
            return None;
        }
        let call = launchAndBuyCall::abi_decode(&tx.input, true).ok()?;
        if call.pairToken != Address::ZERO {
            return Some(crate::types::UnadaptedReason::LaunchWithoutPool);
        }
        None
    }

    fn observe(&self, tx: &FeedTx, idx: &mut WarmIndex) {
        if tx.to == LAUNCH_AND_BUY && tx.selector() == LAB {
            let Some(predicted) = predict_launch(&tx.input, tx.from) else {
                return;
            };
            idx.insert_pons_curve(predicted.curve, predicted.token);
            return;
        }
        if tx.selector() == BUY && !is_static_known(tx.to) && idx.token_for_curve(tx.to).is_none() {
            idx.insert_pons_curve(tx.to, tx.to);
        }
    }

    fn encode_buy(
        &self,
        t: &LeaderTrade,
        size: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        encode_direct_buy(t, size, min_out, ctx)
    }

    /// Where the bag is decides the sell. Kind-3 cap → the swapper holds it:
    /// `execute` curve hop while live, or the graduated-pool route once the
    /// sidecar flipped `p.route` to it. No cap → EOA-held, straight to the curve.
    fn encode_sell(
        &self,
        p: &Position,
        amount: U256,
        min_out: U256,
        ctx: &EncodeCtx,
    ) -> Result<Call, EncodeSkip> {
        match p.route {
            Route::Uniswap(_) => encode_uniswap_sell(p, amount, min_out, ctx),
            Route::Direct { .. } if caps().pons_curve => encode_curve_sell(p, amount, min_out, ctx),
            _ => encode_direct_sell(p, amount, min_out, ctx),
        }
    }
}

fn min_out_basis(amount_out_min: U256) -> MinOutBasis {
    if amount_out_min.is_zero() {
        MinOutBasis::AbsoluteFloor
    } else {
        MinOutBasis::Implied
    }
}

fn predict_launch(input: &[u8], tx_from: Address) -> Option<LaunchPrediction> {
    let call = launchAndBuyCall::abi_decode(input, true).ok()?;
    if call.pairToken != Address::ZERO {
        return None;
    }
    if !call.launchConfigId.is_zero() {
        return None;
    }
    let expected = call.params.expectedEconomics;
    if expected != B256::ZERO && expected != CONFIG_0_ECONOMICS {
        return None;
    }
    if call.params.name.is_empty() || call.params.symbol.is_empty() {
        return None;
    }

    let salt = launch_salt(tx_from, call.params.salt);
    let curve = create2(LAUNCH_DEPLOYER, salt, &curve_init_code(&call));
    let token = create2(
        LAUNCH_DEPLOYER,
        salt,
        &token_init_code(&call, tx_from, curve),
    );
    if is_poison_address(curve) || is_poison_address(token) {
        return None;
    }
    Some(LaunchPrediction { token, curve })
}

fn launch_salt(original_deployer: Address, params_salt: B256) -> B256 {
    keccak256((original_deployer, params_salt).abi_encode())
}

fn curve_init_code(call: &launchAndBuyCall) -> Vec<u8> {
    let args = (
        call.pairToken,
        call.params.creatorFeeRecipient,
        PONS_FACTORY,
        MEME_HOOK,
        (
            PROTOCOL_FEE_RECIPIENT,
            PROTOCOL_FEE_SHARE_BPS,
            BUYBACK_BURN_BPS,
            HOOK_FEE_BPS,
            MAX_INTERNAL_PRICE_IMPACT_BPS,
        ),
        FEE_ESCROW,
        BUYBACK_VAULT,
        U256::from(PHANTOM_QUOTE),
        U256::from(CURVE_FEE_BPS),
        U256::from(call.params.creatorTaxBps),
        call.params.buybackEnabled,
        U256::from(GRADUATION_THRESHOLD),
    )
        .abi_encode();
    let mut out = Vec::with_capacity(CURVE_CREATION_CODE.len() + args.len());
    out.extend_from_slice(CURVE_CREATION_CODE);
    out.extend_from_slice(&args);
    out
}

fn token_init_code(call: &launchAndBuyCall, original_deployer: Address, curve: Address) -> Vec<u8> {
    let args = (
        call.params.name.clone(),
        call.params.symbol.clone(),
        call.params.logo.clone(),
        call.params.description.clone(),
        (
            call.params.socials.twitter.clone(),
            call.params.socials.telegram.clone(),
            call.params.socials.discord.clone(),
            call.params.socials.website.clone(),
            call.params.socials.farcaster.clone(),
        ),
        original_deployer,
        curve,
        PONS_FACTORY,
        U256::from(SUPPLY_TOKENS) * U256::from(10).pow(U256::from(18)),
    )
        .abi_encode_params();
    let mut out = Vec::with_capacity(TOKEN_CREATION_CODE.len() + args.len());
    out.extend_from_slice(TOKEN_CREATION_CODE);
    out.extend_from_slice(&args);
    out
}

fn create2(deployer: Address, salt: B256, init_code: &[u8]) -> Address {
    let init_hash = keccak256(init_code);
    let mut buf = Vec::with_capacity(1 + 20 + 32 + 32);
    buf.push(0xff);
    buf.extend_from_slice(deployer.as_slice());
    buf.extend_from_slice(salt.as_slice());
    buf.extend_from_slice(init_hash.as_slice());
    let digest = keccak256(buf);
    Address::from_slice(&digest.as_slice()[12..])
}

fn is_poison_address(address: Address) -> bool {
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(address.as_slice());
    U256::from_be_slice(&word) < U256::from(POISON_TOKEN_CEILING)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Decoded, FeedTx, MinOutBasis, Route, VenueId};
    use alloy::primitives::{address, Address, Bytes, B256, U256};
    use alloy::sol_types::SolCall;

    const FROM: Address = address!("16F791becC3091037b337504bA5cE62C06EB5dfB");
    const TOKEN: Address = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
    const CURVE: Address = address!("564E6853531D5b007C1c60aeC7784B4F4c251D64");
    const INSTANT_LAUNCHER: Address = address!("0000ffffbe8efe702c8703ae3477ff5de3d319c0");

    fn term_launch_and_buy_input() -> Vec<u8> {
        let hex = include_str!("../testdata/pons_term.launchandbuy.hex").trim();
        alloy::primitives::hex::decode(hex.trim_start_matches("0x")).expect("term hex")
    }

    fn term_launch_tx(from: Address, value: U256) -> FeedTx {
        FeedTx {
            tx_hash: B256::ZERO,
            from,
            to: PONS_LAB,
            value,
            input: Bytes::from(term_launch_and_buy_input()),
        }
    }

    fn term_launch_call() -> launchAndBuyCall {
        launchAndBuyCall::abi_decode(&term_launch_and_buy_input(), true)
            .expect("launchAndBuy decode")
    }

    #[test]
    fn term_launch_and_buy_observe_inserts_create2_curve_and_token() {
        let mut idx = WarmIndex::default();
        let tx = term_launch_tx(FROM, U256::ZERO);

        PonsVenue.observe(&tx, &mut idx);

        assert!(idx.is_pons_curve(CURVE));
        assert_eq!(idx.token_for_curve(CURVE), Some(TOKEN));
    }

    #[test]
    fn wrong_from_does_not_insert_the_onchain_token() {
        let mut idx = WarmIndex::default();
        let tx = term_launch_tx(PONS_LAB, U256::ZERO);

        PonsVenue.observe(&tx, &mut idx);

        assert_ne!(idx.token_for_curve(CURVE), Some(TOKEN));
    }

    #[test]
    fn non_eth_pair_observe_inserts_nothing() {
        let call = term_launch_call();
        let input = launchAndBuyCall {
            params: call.params,
            launchConfigId: call.launchConfigId,
            pairToken: address!("1111111111111111111111111111111111111111"),
            quoteIn: call.quoteIn,
            minTokensOut: call.minTokensOut,
            recipient: call.recipient,
            snipeTaxExemptions: call.snipeTaxExemptions,
        }
        .abi_encode();
        let mut idx = WarmIndex::default();
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x02),
            from: FROM,
            to: PONS_LAB,
            value: U256::ZERO,
            input: Bytes::from(input),
        };

        PonsVenue.observe(&tx, &mut idx);

        assert!(idx.token_for_curve(CURVE).is_none());
        assert!(!idx.is_pons_curve(CURVE));
        assert!(
            matches!(PonsVenue.decode(&tx, &idx), Decoded::None),
            "non-ETH pairToken is not CREATE2-predictable"
        );
        assert_eq!(
            PonsVenue.unadapted(&tx),
            Some(crate::types::UnadaptedReason::LaunchWithoutPool)
        );
    }

    #[test]
    fn curve_buy_after_observe_is_exact_direct() {
        let launch = term_launch_call();
        let mut idx = WarmIndex::default();
        PonsVenue.observe(&term_launch_tx(FROM, U256::ZERO), &mut idx);
        let input = buyCall {
            quoteIn: U256::from(123u64),
            minTokensOut: U256::from(456u64),
            recipient: launch.recipient,
        }
        .abi_encode();
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x03),
            from: FROM,
            to: CURVE,
            value: U256::from(123u64),
            input: Bytes::from(input),
        };

        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &idx) else {
            panic!("expected exact decode");
        };
        assert_eq!(trade.venue, VenueId::Pons);
        assert_eq!(trade.token, TOKEN);
        assert_eq!(trade.amount_in, U256::from(123u64));
        assert_eq!(trade.amount_out_min, U256::from(456u64));
        assert_eq!(trade.min_out_basis, MinOutBasis::Implied);
        assert!(!trade.is_sell);
        assert!(matches!(
            trade.route,
            Route::Direct {
                to: CURVE,
                selector: BUY
            }
        ));
    }

    #[test]
    fn curve_sell_is_sell() {
        let launch = term_launch_call();
        let mut idx = WarmIndex::default();
        PonsVenue.observe(&term_launch_tx(FROM, U256::ZERO), &mut idx);
        let input = sellCall {
            tokensIn: U256::from(789u64),
            minQuoteOut: U256::from(321u64),
            recipient: launch.recipient,
        }
        .abi_encode();
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x04),
            from: FROM,
            to: CURVE,
            value: U256::ZERO,
            input: Bytes::from(input),
        };

        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &idx) else {
            panic!("expected exact decode");
        };
        assert_eq!(trade.amount_in, U256::from(789u64));
        assert_eq!(trade.amount_out_min, U256::from(321u64));
        assert!(trade.is_sell);
        assert!(matches!(
            trade.route,
            Route::Direct {
                to: CURVE,
                selector: SELL
            }
        ));
    }

    #[test]
    fn launch_and_buy_decode_is_exact_direct_to_predicted_curve() {
        let launch = term_launch_call();
        let tx = term_launch_tx(FROM, launch.quoteIn);
        let idx = WarmIndex::default();

        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &idx) else {
            panic!("expected exact decode");
        };
        assert_eq!(trade.venue, VenueId::Pons);
        assert_eq!(trade.token, TOKEN);
        assert_eq!(trade.amount_in, launch.quoteIn);
        assert_eq!(trade.amount_out_min, launch.minTokensOut);
        assert_eq!(trade.min_out_basis, MinOutBasis::Implied);
        assert!(!trade.is_sell);
        assert!(matches!(
            trade.route,
            Route::Direct {
                to: CURVE,
                selector: BUY
            }
        ));
    }

    fn ctx() -> EncodeCtx {
        EncodeCtx {
            swapper: Address::repeat_byte(0x51),
            recipient: Address::repeat_byte(0x52),
        }
    }

    #[test]
    fn launch_buy_encodes_direct_to_curve() {
        let launch = term_launch_call();
        let tx = term_launch_tx(FROM, launch.quoteIn);
        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact decode");
        };
        let size = U256::from(1_000_000_000_000_000_000u64);
        let min_out = U256::from(1);
        let call = PonsVenue.encode_buy(&trade, size, min_out, &ctx()).unwrap();

        assert_eq!(call.to, CURVE);
        assert!(matches!(
            trade.route,
            Route::Direct {
                to: CURVE,
                selector: BUY
            }
        ));
        assert_eq!(call.value, size);
        assert_eq!(&call.calldata[..4], BUY.as_slice());
        let decoded = buyCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.quoteIn, size);
        assert_eq!(decoded.minTokensOut, min_out);
        assert_eq!(decoded.recipient, ctx().recipient);
        assert_ne!(call.to, LAUNCH_AND_BUY);

        assert_eq!(
            crate::encode::encode_uniswap_buy(&trade, size, min_out, &ctx()).unwrap_err(),
            EncodeSkip::NotUniswap
        );
    }

    fn curve_pos(trade: &LeaderTrade) -> crate::types::Position {
        crate::types::Position {
            token: trade.token,
            amount: U256::from(1),
            funding_asset: Address::ZERO,
            route: trade.route.clone(),
            venue: VenueId::Pons,
            leader: trade.leader,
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
        }
    }

    fn kind3_caps() -> crate::encode::SwapperCaps {
        crate::encode::SwapperCaps {
            pons_curve: true,
            resolve: false,
        }
    }

    #[test]
    fn with_kind3_cap_the_buy_lands_in_the_swapper_and_sells_through_execute() {
        use crate::encode::{executeCall, with_caps};
        let launch = term_launch_call();
        let tx = term_launch_tx(FROM, launch.quoteIn);
        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact decode");
        };
        with_caps(kind3_caps(), || {
            let size = U256::from(1_000_000_000_000_000_000u64);
            let buy = PonsVenue
                .encode_buy(&trade, size, U256::from(1), &ctx())
                .unwrap();
            assert_eq!(buy.to, CURVE, "still one direct call to the curve");
            assert_eq!(buy.value, size, "the EOA still pays");
            let decoded = buyCall::abi_decode(&buy.calldata, true).unwrap();
            assert_eq!(decoded.recipient, ctx().swapper, "bag lands in the swapper");

            let p = curve_pos(&trade);
            let sell = PonsVenue
                .encode_sell(&p, U256::from(9), U256::from(1), &ctx())
                .unwrap();
            assert_eq!(sell.to, ctx().swapper, "sell runs from the swapper");
            assert!(sell.value.is_zero());
            let ex = executeCall::abi_decode(&sell.calldata, true).unwrap();
            assert_eq!(ex.hops.len(), 1);
            assert_eq!(ex.hops[0].kind, 3);
            assert_eq!(ex.hops[0].tokenIn, trade.token);
            assert_eq!(ex.hops[0].tokenOut, Address::ZERO);
            assert_eq!(ex.amountIn, U256::from(9));
            assert_eq!(ex.minAmountOut, U256::from(1));
            // The balance sentinel a packed pre-signed sell uses resolves on-chain.
            let packed = PonsVenue
                .encode_sell(&p, U256::MAX, U256::from(1), &ctx())
                .unwrap();
            let ex = executeCall::abi_decode(&packed.calldata, true).unwrap();
            assert_eq!(ex.amountIn, U256::MAX);
        });
    }

    #[test]
    fn graduated_pool_route_sells_on_the_hooked_v4_pool_from_the_swapper() {
        use crate::encode::{executeCall, with_caps};
        let launch = term_launch_call();
        let tx = term_launch_tx(FROM, launch.quoteIn);
        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact decode");
        };
        let mut p = curve_pos(&trade);
        assert!(is_curve_bag(&p), "Pons Direct row");
        p.route = pool_route(trade.token, 200);
        assert!(!is_curve_bag(&p), "flipped rows are pool rows");
        for caps in [kind3_caps(), crate::encode::SwapperCaps::default()] {
            with_caps(caps, || {
                let sell = PonsVenue
                    .encode_sell(&p, U256::from(9), U256::from(2), &ctx())
                    .unwrap();
                assert_eq!(sell.to, ctx().swapper);
                let ex = executeCall::abi_decode(&sell.calldata, true).unwrap();
                assert_eq!(ex.hops.len(), 1);
                let h = &ex.hops[0];
                assert_eq!(h.kind, 2, "v4 hop");
                assert_eq!(h.tokenIn, trade.token, "reversed: token → native");
                assert_eq!(h.tokenOut, Address::ZERO);
                assert_eq!(h.hooks, MEME_HOOK);
                assert_eq!(h.fee.to::<u32>(), 0);
                assert_eq!(h.tickSpacing.as_i32(), 200);
                assert_eq!(ex.amountIn, U256::from(9));
                assert_eq!(ex.minAmountOut, U256::from(2));
            });
        }
        // Every candidate tick encodes; the quote decides which pool exists.
        for tick in POOL_TICKS {
            let mut q = curve_pos(&trade);
            q.route = pool_route(trade.token, tick);
            assert!(PonsVenue
                .encode_sell(&q, U256::from(1), U256::ZERO, &ctx())
                .is_ok());
        }
    }

    #[test]
    fn gmgn_ct27_bag_is_a_curve_bag_too() {
        let launch = term_launch_call();
        let tx = term_launch_tx(FROM, launch.quoteIn);
        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact decode");
        };
        let mut p = curve_pos(&trade);
        p.venue = VenueId::Gmgn;
        p.route = Route::Uniswap(vec![Hop {
            command_type: 3,
            token_in: Address::ZERO,
            token_out: trade.token,
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        }]);
        assert!(is_curve_bag(&p));
        p.route = Route::Uniswap(vec![Hop {
            command_type: 2,
            token_in: Address::ZERO,
            token_out: trade.token,
            fee: 0,
            tick_spacing: 200,
            hooks: MEME_HOOK,
            payer: Address::ZERO,
            pool_manager: POOL_MANAGER,
            execute_in_phase2: true,
        }]);
        assert!(!is_curve_bag(&p), "a pool bag does not graduate again");
        let mut d = curve_pos(&trade);
        d.venue = VenueId::Ur;
        assert!(!is_curve_bag(&d), "Direct rows are curve bags only on Pons");
    }

    #[test]
    fn launch_entry_encodes_sell_to_curve_value_zero() {
        let launch = term_launch_call();
        let tx = term_launch_tx(FROM, launch.quoteIn);
        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &WarmIndex::default()) else {
            panic!("expected exact decode");
        };
        let p = crate::types::Position {
            token: trade.token,
            amount: U256::from(1),
            funding_asset: Address::ZERO,
            route: trade.route.clone(),
            venue: VenueId::Pons,
            leader: trade.leader,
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
        let call = PonsVenue
            .encode_sell(&p, U256::from(9), U256::from(1), &ctx())
            .unwrap();
        assert_eq!(call.to, CURVE);
        assert!(call.value.is_zero());
        assert_eq!(&call.calldata[..4], SELL.as_slice());
        let decoded = sellCall::abi_decode(&call.calldata, true).unwrap();
        assert_eq!(decoded.tokensIn, U256::from(9));
        assert_eq!(decoded.minQuoteOut, U256::from(1));
        assert_eq!(decoded.recipient, ctx().recipient);
        assert_ne!(call.to, LAUNCH_AND_BUY);
    }

    #[test]
    fn claims_buy_selector_without_index() {
        let idx = WarmIndex::default();
        let curve = Address::repeat_byte(0x42);
        assert!(PonsVenue.claims(curve, BUY, &idx));
        assert!(!PonsVenue.claims(INSTANT_LAUNCHER, BUY, &idx));
        assert!(!PonsVenue.claims(curve, SELL, &idx));
    }

    #[test]
    fn curve_buy_without_index_is_exact_direct() {
        let input = buyCall {
            quoteIn: U256::from(123u64),
            minTokensOut: U256::from(456u64),
            recipient: FROM,
        }
        .abi_encode();
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x13),
            from: FROM,
            to: CURVE,
            value: U256::from(123u64),
            input: Bytes::from(input),
        };
        let idx = WarmIndex::default();
        assert!(idx.token_for_curve(CURVE).is_none());

        let Decoded::Exact(trade) = PonsVenue.decode(&tx, &idx) else {
            panic!("expected exact decode");
        };
        assert_eq!(trade.venue, VenueId::Pons);
        assert_eq!(trade.token, CURVE);
        assert_eq!(trade.amount_in, U256::from(123u64));
        assert_eq!(trade.amount_out_min, U256::from(456u64));
        assert_eq!(trade.min_out_basis, MinOutBasis::Implied);
        assert!(!trade.is_sell);
        assert!(matches!(
            trade.route,
            Route::Direct {
                to: CURVE,
                selector: BUY
            }
        ));
    }

    #[test]
    fn curve_buy_value_zero_without_index_is_none() {
        let input = buyCall {
            quoteIn: U256::from(123u64),
            minTokensOut: U256::from(456u64),
            recipient: FROM,
        }
        .abi_encode();
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x14),
            from: FROM,
            to: CURVE,
            value: U256::ZERO,
            input: Bytes::from(input),
        };
        assert!(matches!(
            PonsVenue.decode(&tx, &WarmIndex::default()),
            Decoded::None
        ));
    }

    #[test]
    fn observe_unindexed_buy_then_sell_claims() {
        let buy_input = buyCall {
            quoteIn: U256::from(123u64),
            minTokensOut: U256::from(456u64),
            recipient: FROM,
        }
        .abi_encode();
        let buy = FeedTx {
            tx_hash: B256::repeat_byte(0x16),
            from: FROM,
            to: CURVE,
            value: U256::from(123u64),
            input: Bytes::from(buy_input),
        };
        let mut idx = WarmIndex::default();
        PonsVenue.observe(&buy, &mut idx);
        assert!(idx.is_pons_curve(CURVE));
        assert_eq!(idx.token_for_curve(CURVE), Some(CURVE));
        assert!(PonsVenue.claims(CURVE, SELL, &idx));

        let sell_input = sellCall {
            tokensIn: U256::from(789u64),
            minQuoteOut: U256::from(321u64),
            recipient: FROM,
        }
        .abi_encode();
        let sell = FeedTx {
            tx_hash: B256::repeat_byte(0x17),
            from: FROM,
            to: CURVE,
            value: U256::ZERO,
            input: Bytes::from(sell_input),
        };
        let Decoded::Exact(trade) = PonsVenue.decode(&sell, &idx) else {
            panic!("expected exact sell after observe");
        };
        assert!(trade.is_sell);
        assert_eq!(trade.token, CURVE);
        assert!(matches!(
            trade.route,
            Route::Direct {
                to: CURVE,
                selector: SELL
            }
        ));
    }

    #[test]
    fn curve_sell_without_index_still_none() {
        let input = sellCall {
            tokensIn: U256::from(789u64),
            minQuoteOut: U256::from(321u64),
            recipient: FROM,
        }
        .abi_encode();
        let tx = FeedTx {
            tx_hash: B256::repeat_byte(0x15),
            from: FROM,
            to: CURVE,
            value: U256::ZERO,
            input: Bytes::from(input),
        };
        assert!(matches!(
            PonsVenue.decode(&tx, &WarmIndex::default()),
            Decoded::None
        ));
    }

    #[test]
    fn pons_rs_has_no_io_runtime_needles() {
        let src = include_str!("pons.rs");
        for needle in [
            concat!("req", "west"),
            concat!("to", "kio"),
            concat!("Pro", "vider"),
        ] {
            assert!(
                !src.contains(needle),
                "pons.rs contains forbidden needle {needle}"
            );
        }
        assert_ne!(LAUNCH_DEPLOYER, Address::ZERO);
        assert_eq!(LAUNCH_AND_BUY, PONS_LAB);
        assert_eq!(launchAndBuyCall::SELECTOR, LAB);
        assert_eq!(buyCall::SELECTOR, BUY);
        assert_eq!(sellCall::SELECTOR, SELL);
    }
}
