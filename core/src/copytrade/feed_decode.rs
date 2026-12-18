//! Calldata decoder for the dominant V4 leader router
//! (`to=0x65050a9b…` / selector `0x4d819a2a`). Pure — no IO. Unknown
//! router/selector/short input → `None` (receipt fallback later).
//!
//! On-chain signature (verified against live Yoda/NEO buys):
//! `swap((uint8,address,address,address,uint24,int24,address,bytes,address,bytes32)[],address,uint256,uint256,uint256)`
//! — not the bare PoolManager `swap(PoolKey,SwapParams,bytes)`.

use alloy::primitives::{address, Address, U256};
use alloy::sol;
use alloy::sol_types::SolCall;

pub const KNOWN_ROUTER: Address = address!("65050a9b7e5075a2ba5ced7b1b64ee66262c40dc");
pub const SWAP_SELECTOR: [u8; 4] = [0x4d, 0x81, 0x9a, 0x2a];

sol! {
    /// One hop in the leader router's `swap` calldata. Layout matches the
    /// canonical ABI tuple behind selector `0x4d819a2a`.
    struct SwapCommand {
        uint8 commandType;
        address currency0;
        address currency1;
        address payer;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
        bytes hookData;
        address poolManager;
        bytes32 salt;
    }

    function swap(
        SwapCommand[] commands,
        address recipient,
        uint256 amountIn,
        uint256 amountOutMin,
        uint256 deadline
    ) external payable;
}

#[derive(Debug, Clone)]
pub struct DecodedSwap {
    pub token: Address,
    pub amount_in_wei: U256,
    pub fee: u32,
    pub tick_spacing: i32,
    pub hooks: Address,
}

pub fn try_decode_swap(to: Option<Address>, input: &[u8]) -> Option<DecodedSwap> {
    let to = to?;
    if to != KNOWN_ROUTER {
        return None;
    }
    if input.len() < 4 {
        return None;
    }
    if input[0..4] != SWAP_SELECTOR {
        return None;
    }

    // alloy-sol-types 0.8: `abi_decode` wants selector-prefixed bytes;
    // `abi_decode_raw` wants the body only. We already checked the selector.
    let call = swapCall::abi_decode_raw(&input[4..], true).ok()?;
    let cmd = call.commands.first()?;

    // Native (Address::ZERO) pairs only — guessing the meme side of a
    // WETH/token pair is wrong for the fast path; receipt fallback covers it.
    let token = if cmd.currency0 == Address::ZERO {
        cmd.currency1
    } else if cmd.currency1 == Address::ZERO {
        cmd.currency0
    } else {
        return None;
    };

    if token == Address::ZERO || call.amountIn.is_zero() {
        return None;
    }

    Some(DecodedSwap {
        token,
        amount_in_wei: call.amountIn,
        fee: cmd.fee.to::<u32>(),
        tick_spacing: cmd.tickSpacing.as_i32(),
        hooks: cmd.hooks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::address;

    #[test]
    fn selector_matches_sol_binding() {
        assert_eq!(swapCall::SELECTOR, SWAP_SELECTOR);
    }

    #[test]
    fn decode_yoda_913_swap() {
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        let decoded =
            try_decode_swap(Some(KNOWN_ROUTER), input).expect("should decode known router+selector");

        assert_eq!(
            decoded.token,
            address!("d2259fcb0408417ab93a637e1ea357c6ffb7d786")
        );
        assert_eq!(
            decoded.amount_in_wei,
            U256::from(250_000_000_000_000_000u64)
        );
        assert_eq!(decoded.fee, 2500);
        assert_eq!(decoded.tick_spacing, 60);
        assert_eq!(decoded.hooks, Address::ZERO);
    }

    #[test]
    fn decode_neo_swap() {
        let input = include_bytes!("testdata/swap_calldata_neo.bin");
        let decoded =
            try_decode_swap(Some(KNOWN_ROUTER), input).expect("should decode known router+selector");

        assert_eq!(
            decoded.token,
            address!("b358766827d7c704d3c52a57b5cf181d1b0ffc6c")
        );
        assert_eq!(decoded.amount_in_wei, U256::from(1_000_000_000_000_000u64));
        assert_eq!(decoded.fee, 2500);
        assert_eq!(decoded.tick_spacing, 50);
        assert_eq!(decoded.hooks, Address::ZERO);
    }

    #[test]
    fn unknown_router_returns_none() {
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        let result = try_decode_swap(Some(Address::repeat_byte(0xAB)), input);
        assert!(result.is_none());
    }

    #[test]
    fn unknown_selector_returns_none() {
        let mut input = include_bytes!("testdata/swap_calldata_yoda_913.bin").to_vec();
        input[0..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let result = try_decode_swap(Some(KNOWN_ROUTER), &input);
        assert!(result.is_none());
    }

    #[test]
    fn too_short_input_returns_none() {
        let result = try_decode_swap(Some(KNOWN_ROUTER), &[0x4d, 0x81, 0x9a, 0x2a]);
        assert!(result.is_none());
    }

    #[test]
    fn none_to_returns_none() {
        let input = include_bytes!("testdata/swap_calldata_yoda_913.bin");
        assert!(try_decode_swap(None, input).is_none());
    }

    #[test]
    fn both_non_zero_currencies_returns_none() {
        let cmd = SwapCommand {
            commandType: 0u8,
            currency0: address!("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"), // WETH
            currency1: address!("d2259fcb0408417ab93a637e1ea357c6ffb7d786"),
            payer: Address::repeat_byte(0x11),
            fee: 2500u32.try_into().unwrap(),
            tickSpacing: 60i32.try_into().unwrap(),
            hooks: Address::ZERO,
            hookData: Default::default(),
            poolManager: Address::repeat_byte(0x22),
            salt: Default::default(),
        };
        let call = swapCall {
            commands: vec![cmd],
            recipient: Address::repeat_byte(0x33),
            amountIn: U256::from(1_000_000_000_000_000u64),
            amountOutMin: U256::ZERO,
            deadline: U256::from(u64::MAX),
        };
        // SolCall::abi_encode includes the 4-byte selector.
        let input = call.abi_encode();

        assert!(
            try_decode_swap(Some(KNOWN_ROUTER), &input).is_none(),
            "fast path must not fire on a guessed token"
        );
    }
}
