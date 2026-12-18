//! Zero-RPC prefetch: ABI-decode `launchToken` and CREATE2 the token/curve.
//!
//! Live factory calldata is ABI (`word[0] = 0x60` offset), not packed
//! addresses. Treating that offset as `launchToken` was caching
//! `address(96)` and resetting age on every ETH launch.
//!
//! Addresses are `Create2.computeAddress` on `PonsV2LaunchDeployer` with
//! pinned creation bytecode + LaunchConfig `id=0` + the fee-policy snapshot
//! current when that bytecode was captured. If the hook policy or a new
//! config id lands, prefetch fail-closes (no insert, no RPC). The fire path
//! can still `getLaunchedToken`.

use crate::detect::factory::{
    PONS_V2_LAUNCH, PONS_V2_LAUNCH_AND_BUY, PONS_V2_LAUNCH_EXEMPTIONS, PONS_V2_LAUNCH_FOR,
};
use crate::detect::poolkey::LaunchSnapshot;
use alloy::primitives::{address, b256, keccak256, Address, B256, U256};
use alloy::sol;
use alloy::sol_types::{SolCall, SolValue};

pub const LAUNCH_DEPLOYER: Address = address!("3711cea4feade896c913c68f01eda97cb06d1a42");
pub const PONS_V2_FACTORY: Address = address!("7ed598bcef8bd9edd8c97a195c6d13f40801ec7e");
pub const MEME_HOOK: Address = address!("e5e702641ea86f4ae6cc3cdaed2b886f976be044");
pub const FEE_ESCROW: Address = address!("d3afeb2a57f70ef218aa82451c51b2fb0416ac9e");
pub const BUYBACK_VAULT: Address = address!("42df2a798f82289e177311362e8f5ccc45c1219c");
pub const PROTOCOL_FEE_RECIPIENT: Address = address!("fdde5a1e3cdf791da71e49f817d70c7ced72cc36");

const PROTOCOL_FEE_SHARE_BPS: u16 = 3_000;
const BUYBACK_BURN_BPS: u16 = 5_000;
const HOOK_FEE_BPS: u16 = 100;
const MAX_INTERNAL_PRICE_IMPACT_BPS: u16 = 300;

/// keccak256(abi.encode) of config 0 + the pinned fee policy. Creators who
/// set `expectedEconomics` pin this digest; a mismatch means our pins are
/// stale and CREATE2 would be wrong.
pub const CONFIG_0_ECONOMICS: B256 =
    b256!("a9fc75d4203a33fe660e8fa32c74c3aa41c1fda4bf23d3a39b6bc22a1f8b1ca7");

const CURVE_CREATION_CODE: &[u8] = include_bytes!("bytecode/curve.creation.bin");
const TOKEN_CREATION_CODE: &[u8] = include_bytes!("bytecode/token.creation.bin");

/// Addresses below this look like ABI head offsets (`0x20`/`0x40`/`0x60`),
/// never a CREATE2 token.
const POISON_TOKEN_CEILING: u64 = 0x1_0000;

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

    function launchToken(TokenParams params, uint256 launchConfigId, address pairToken);
    function launchTokenExemptions(
        TokenParams params,
        uint256 launchConfigId,
        address pairToken,
        address[] snipeTaxExemptions
    );
    function launchTokenFor(
        TokenParams params,
        uint256 launchConfigId,
        address pairToken,
        address originalDeployer,
        address[] snipeTaxExemptions
    );
    function launchAndBuy(
        TokenParams params,
        uint256 launchConfigId,
        address pairToken,
        uint256 quoteIn,
        uint256 minTokensOut,
        address recipient,
        address[] snipeTaxExemptions
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PinnedConfig {
    supply: U256,
    curve_fee_bps: U256,
    phantom_quote: U256,
    graduation_threshold: U256,
    pool_fee: u32,
    tick_spacing: i32,
    economics: B256,
}

fn config_0() -> PinnedConfig {
    PinnedConfig {
        supply: U256::from(1_000_000_000u64) * U256::from(10).pow(U256::from(18)),
        curve_fee_bps: U256::from(100u64),
        phantom_quote: U256::from(1_680_000_000_000_000_000u64),
        graduation_threshold: U256::from(4_200_000_000_000_000_000u64),
        pool_fee: 0,
        tick_spacing: 200,
        economics: CONFIG_0_ECONOMICS,
    }
}

fn config_for_id(id: U256) -> Option<PinnedConfig> {
    if id.is_zero() {
        Some(config_0())
    } else {
        None
    }
}

pub fn is_poison_token(token: Address) -> bool {
    let mut word = [0u8; 32];
    word[12..].copy_from_slice(token.as_slice());
    U256::from_be_slice(&word) < U256::from(POISON_TOKEN_CEILING)
}

pub fn is_launch_selector(selector: &[u8]) -> bool {
    selector.len() >= 4
        && (selector[0..4] == PONS_V2_LAUNCH
            || selector[0..4] == PONS_V2_LAUNCH_EXEMPTIONS
            || selector[0..4] == PONS_V2_LAUNCH_FOR
            || selector[0..4] == PONS_V2_LAUNCH_AND_BUY)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchPredict {
    Snapshot(LaunchSnapshot),
    NotEthPair { pair_token: Address },
}

pub fn predict_launch_snapshot(input: &[u8], tx_from: Address) -> Option<LaunchPredict> {
    let decoded = decode_launch_call(input)?;
    if !decoded.pair_token.is_zero() {
        return Some(LaunchPredict::NotEthPair {
            pair_token: decoded.pair_token,
        });
    }
    let config = config_for_id(decoded.launch_config_id)?;
    if !decoded.expected_economics.is_zero() && decoded.expected_economics != config.economics {
        return None;
    }
    let original_deployer = decoded.original_deployer.unwrap_or(tx_from);
    let snap = create2_snapshot(&decoded, original_deployer, config)?;
    if is_poison_token(snap.token) || is_poison_token(snap.curve) {
        return None;
    }
    Some(LaunchPredict::Snapshot(snap))
}

struct DecodedLaunch {
    params: TokenParams,
    launch_config_id: U256,
    pair_token: Address,
    original_deployer: Option<Address>,
    expected_economics: B256,
}

fn decode_launch_call(input: &[u8]) -> Option<DecodedLaunch> {
    if input.len() < 4 {
        return None;
    }
    let body = &input[4..];
    let (params, launch_config_id, pair_token, original_deployer) = if input[0..4] == PONS_V2_LAUNCH
    {
        let call = launchTokenCall::abi_decode_raw(body, true).ok()?;
        (call.params, call.launchConfigId, call.pairToken, None)
    } else if input[0..4] == PONS_V2_LAUNCH_EXEMPTIONS {
        let call = launchTokenExemptionsCall::abi_decode_raw(body, true).ok()?;
        (call.params, call.launchConfigId, call.pairToken, None)
    } else if input[0..4] == PONS_V2_LAUNCH_FOR {
        let call = launchTokenForCall::abi_decode_raw(body, true).ok()?;
        (
            call.params,
            call.launchConfigId,
            call.pairToken,
            Some(call.originalDeployer),
        )
    } else if input[0..4] == PONS_V2_LAUNCH_AND_BUY {
        let call = launchAndBuyCall::abi_decode_raw(body, true).ok()?;
        (call.params, call.launchConfigId, call.pairToken, None)
    } else {
        return None;
    };
    if params.name.is_empty() || params.symbol.is_empty() {
        return None;
    }
    Some(DecodedLaunch {
        expected_economics: params.expectedEconomics,
        params,
        launch_config_id,
        pair_token,
        original_deployer,
    })
}

fn create2_snapshot(
    decoded: &DecodedLaunch,
    original_deployer: Address,
    config: PinnedConfig,
) -> Option<LaunchSnapshot> {
    let salt = launch_salt(original_deployer, decoded.params.salt);
    let curve_init = curve_init_code(decoded, config);
    let curve = LAUNCH_DEPLOYER.create2_from_code(salt, &curve_init);
    let token_init = token_init_code(decoded, original_deployer, curve, config);
    let token = LAUNCH_DEPLOYER.create2_from_code(salt, &token_init);
    Some(LaunchSnapshot {
        token,
        curve,
        pair_token: decoded.pair_token,
        pool_fee: config.pool_fee,
        tick_spacing: config.tick_spacing,
    })
}

fn launch_salt(original_deployer: Address, params_salt: B256) -> B256 {
    keccak256((original_deployer, params_salt).abi_encode())
}

fn curve_init_code(decoded: &DecodedLaunch, config: PinnedConfig) -> Vec<u8> {
    let args = (
        decoded.pair_token,
        decoded.params.creatorFeeRecipient,
        PONS_V2_FACTORY,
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
        config.phantom_quote,
        config.curve_fee_bps,
        U256::from(decoded.params.creatorTaxBps),
        decoded.params.buybackEnabled,
        config.graduation_threshold,
    )
        .abi_encode();
    let mut out = Vec::with_capacity(CURVE_CREATION_CODE.len() + args.len());
    out.extend_from_slice(CURVE_CREATION_CODE);
    out.extend_from_slice(&args);
    out
}

fn token_init_code(
    decoded: &DecodedLaunch,
    original_deployer: Address,
    curve: Address,
    config: PinnedConfig,
) -> Vec<u8> {
    let args = (
        decoded.params.name.clone(),
        decoded.params.symbol.clone(),
        decoded.params.logo.clone(),
        decoded.params.description.clone(),
        (
            decoded.params.socials.twitter.clone(),
            decoded.params.socials.telegram.clone(),
            decoded.params.socials.discord.clone(),
            decoded.params.socials.website.clone(),
            decoded.params.socials.farcaster.clone(),
        ),
        original_deployer,
        curve,
        PONS_V2_FACTORY,
        config.supply,
    )
        .abi_encode_params();
    let mut out = Vec::with_capacity(TOKEN_CREATION_CODE.len() + args.len());
    out.extend_from_slice(TOKEN_CREATION_CODE);
    out.extend_from_slice(&args);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goodnight_input() -> Vec<u8> {
        let hex = include_str!("testdata/goodnight.launch.hex").trim();
        alloy::primitives::hex::decode(hex.trim_start_matches("0x")).expect("goodnight hex")
    }

    fn goodnight_from() -> Address {
        address!("3bbcac14d26ed047ea8239bdfc1b54612890dc4f")
    }

    fn goodnight_token() -> Address {
        address!("8d59c1ffde1df0a687b53739ed9a20dece2d6b1c")
    }

    fn goodnight_curve() -> Address {
        address!("6621f70872b35384b153c8c24b677b940b94a521")
    }

    #[test]
    fn abi_offset_0x60_is_poison_not_a_token() {
        let token: Address = "0x0000000000000000000000000000000000000060"
            .parse()
            .unwrap();
        assert!(is_poison_token(token));
        assert!(!is_poison_token(goodnight_token()));
    }

    #[test]
    fn packed_five_word_calldata_does_not_decode() {
        let mut input = PONS_V2_LAUNCH.to_vec();
        for _ in 0..5 {
            input.extend_from_slice(&[0u8; 32]);
        }
        input[4 + 12..4 + 32].copy_from_slice(goodnight_token().as_slice());
        assert!(predict_launch_snapshot(&input, goodnight_from()).is_none());
    }

    #[test]
    fn live_abi_word0_is_offset_not_token() {
        let input = goodnight_input();
        assert_eq!(&input[0..4], &PONS_V2_LAUNCH);
        let word0 = U256::from_be_slice(&input[4..36]);
        assert_eq!(word0, U256::from(0x60u64));
        let fake_token = Address::from_slice(&input[16..36]);
        assert!(is_poison_token(fake_token));
    }

    #[test]
    fn goodnight_create2_matches_onchain_token_and_curve() {
        let predicted = predict_launch_snapshot(&goodnight_input(), goodnight_from());
        assert_eq!(
            predicted,
            Some(LaunchPredict::Snapshot(LaunchSnapshot {
                token: goodnight_token(),
                curve: goodnight_curve(),
                pair_token: Address::ZERO,
                pool_fee: 0,
                tick_spacing: 200,
            }))
        );
    }

    #[test]
    fn goodnight_wrong_deployer_does_not_collide_with_0x60() {
        let predicted = predict_launch_snapshot(&goodnight_input(), Address::from([1; 20]));
        let LaunchPredict::Snapshot(snap) = predicted.expect("still CREATE2s") else {
            panic!("expected snapshot");
        };
        assert_ne!(snap.token, goodnight_token());
        assert!(!is_poison_token(snap.token));
    }

    #[test]
    fn exemption_overload_create2_ignores_exemption_list() {
        let base = launchTokenCall::abi_decode(&goodnight_input(), true).unwrap();
        let encoded = launchTokenExemptionsCall {
            params: base.params,
            launchConfigId: base.launchConfigId,
            pairToken: base.pairToken,
            snipeTaxExemptions: vec![Address::from([9; 20])],
        }
        .abi_encode();
        let mut input = PONS_V2_LAUNCH_EXEMPTIONS.to_vec();
        input.extend_from_slice(&encoded[4..]);
        assert_eq!(
            predict_launch_snapshot(&input, goodnight_from()),
            Some(LaunchPredict::Snapshot(LaunchSnapshot {
                token: goodnight_token(),
                curve: goodnight_curve(),
                pair_token: Address::ZERO,
                pool_fee: 0,
                tick_spacing: 200,
            }))
        );
    }

    #[test]
    fn launch_token_for_uses_calldata_original_deployer() {
        let base = launchTokenCall::abi_decode(&goodnight_input(), true).unwrap();
        let encoded = launchTokenForCall {
            params: base.params,
            launchConfigId: base.launchConfigId,
            pairToken: base.pairToken,
            originalDeployer: goodnight_from(),
            snipeTaxExemptions: vec![],
        }
        .abi_encode();
        let mut input = PONS_V2_LAUNCH_FOR.to_vec();
        input.extend_from_slice(&encoded[4..]);
        let forwarder = Address::from([7; 20]);
        assert_eq!(
            predict_launch_snapshot(&input, forwarder),
            Some(LaunchPredict::Snapshot(LaunchSnapshot {
                token: goodnight_token(),
                curve: goodnight_curve(),
                pair_token: Address::ZERO,
                pool_fee: 0,
                tick_spacing: 200,
            }))
        );
    }

    #[test]
    fn non_eth_pair_does_not_create2_or_poison() {
        let base = launchTokenCall::abi_decode(&goodnight_input(), true).unwrap();
        let pair: Address = address!("1111111111111111111111111111111111111111");
        let encoded = launchTokenCall {
            params: base.params,
            launchConfigId: base.launchConfigId,
            pairToken: pair,
        }
        .abi_encode();
        assert_eq!(
            predict_launch_snapshot(&encoded, goodnight_from()),
            Some(LaunchPredict::NotEthPair { pair_token: pair })
        );
    }

    #[test]
    fn unknown_config_id_fail_closes() {
        let base = launchTokenCall::abi_decode(&goodnight_input(), true).unwrap();
        let encoded = launchTokenCall {
            params: base.params,
            launchConfigId: U256::from(7),
            pairToken: Address::ZERO,
        }
        .abi_encode();
        assert!(predict_launch_snapshot(&encoded, goodnight_from()).is_none());
    }

    #[test]
    fn expected_economics_mismatch_fail_closes() {
        let mut base = launchTokenCall::abi_decode(&goodnight_input(), true).unwrap();
        base.params.expectedEconomics = B256::from([0x11; 32]);
        let encoded = launchTokenCall {
            params: base.params,
            launchConfigId: U256::ZERO,
            pairToken: Address::ZERO,
        }
        .abi_encode();
        assert!(predict_launch_snapshot(&encoded, goodnight_from()).is_none());
    }

    #[test]
    fn selector_bytes_round_trip_as_bytes() {
        assert!(is_launch_selector(&PONS_V2_LAUNCH));
        assert!(is_launch_selector(&PONS_V2_LAUNCH_EXEMPTIONS));
        assert!(is_launch_selector(&PONS_V2_LAUNCH_FOR));
        assert!(is_launch_selector(&[0xf8, 0x5f, 0x8e, 0x41]));
        assert!(!is_launch_selector(&[0xde, 0xad, 0xbe, 0xef]));
    }

    fn term_launch_and_buy_input() -> Vec<u8> {
        let hex = include_str!("testdata/term.launchandbuy.hex").trim();
        alloy::primitives::hex::decode(hex.trim_start_matches("0x")).expect("term hex")
    }

    #[test]
    fn term_launch_and_buy_create2_matches_onchain_token_and_curve() {
        let input = term_launch_and_buy_input();
        assert_eq!(&input[0..4], &PONS_V2_LAUNCH_AND_BUY);
        let from = address!("16F791becC3091037b337504bA5cE62C06EB5dfB");
        let token = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
        let curve = address!("564E6853531D5b007C1c60aeC7784B4F4c251D64");
        match predict_launch_snapshot(&input, from) {
            Some(LaunchPredict::Snapshot(snap)) => {
                assert_eq!(snap.token, token);
                assert_eq!(snap.curve, curve);
                assert!(snap.pair_token.is_zero());
            }
            other => panic!("expected ETH snapshot, got {other:?}"),
        }
    }

    #[test]
    fn term_launch_and_buy_wrong_from_does_not_match_onchain() {
        let token = address!("8a3DB67eF14e58d2A7c1c2f609f14c8C184705bB");
        let helper = address!("e33e9e479df8802cb0866d5d05258bec4cf62948");
        match predict_launch_snapshot(&term_launch_and_buy_input(), helper) {
            Some(LaunchPredict::Snapshot(snap)) => {
                assert_ne!(snap.token, token, "salt must use tx.from, not helper/recipient");
            }
            other => panic!("expected a different CREATE2 snapshot, got {other:?}"),
        }
    }
}
