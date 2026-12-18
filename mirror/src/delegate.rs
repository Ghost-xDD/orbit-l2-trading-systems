use alloy::primitives::Address;

use crate::types::EncodeCtx;

pub fn execute_ctx(eoa: Address, swapper: Address, execute_as_eoa: bool) -> EncodeCtx {
    EncodeCtx {
        swapper: if execute_as_eoa { eoa } else { swapper },
        recipient: eoa,
    }
}

pub struct FloatAccounts {
    pub eth: Address,
    pub weth: Address,
    pub usdg: Address,
}

pub fn float_accounts(execute_as_eoa: bool, eoa: Address, swapper: Address) -> FloatAccounts {
    let holder = if execute_as_eoa { eoa } else { swapper };
    FloatAccounts {
        eth: holder,
        weth: holder,
        usdg: holder,
    }
}

pub fn delegation_matches(code: &[u8], implementation: Address) -> bool {
    code.len() == 23
        && code[0] == 0xef
        && code[1] == 0x01
        && code[2] == 0x00
        && &code[3..] == implementation.as_slice()
}

pub fn decide_self_call(delegate: Option<Address>, code: Option<&[u8]>) -> bool {
    match (delegate, code) {
        (Some(implementation), Some(code)) => delegation_matches(code, implementation),
        _ => false,
    }
}

pub struct BootNonce {
    pub arm: bool,
    pub nonce: Option<u64>,
}

pub fn boot_nonce(
    execute_as_eoa: bool,
    chain: Option<u64>,
    saved: u64,
    env_set: bool,
    dual_some: bool,
) -> BootNonce {
    if execute_as_eoa {
        return match chain {
            Some(n) => BootNonce {
                arm: true,
                nonce: Some(n),
            },
            None => BootNonce {
                arm: false,
                nonce: None,
            },
        };
    }
    if let Some(n) = chain.or(Some(saved).filter(|n| *n > 0)) {
        BootNonce {
            arm: true,
            nonce: Some(n),
        }
    } else {
        BootNonce {
            arm: !dual_some || env_set,
            nonce: None,
        }
    }
}

pub fn fill_destinations(execute_as_eoa: bool, eoa: Address, swapper: Address) -> Vec<Address> {
    if execute_as_eoa {
        vec![eoa]
    } else {
        vec![swapper, eoa]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::Address;

    #[test]
    fn execute_ctx_targets_the_live_swapper_until_the_flag_is_on() {
        let eoa = Address::repeat_byte(0x11);
        let swapper = Address::repeat_byte(0x22);
        let off = execute_ctx(eoa, swapper, false);
        assert_eq!(off.swapper, swapper);
        assert_eq!(off.recipient, eoa);
        let on = execute_ctx(eoa, swapper, true);
        assert_eq!(on.swapper, eoa);
        assert_eq!(on.recipient, eoa);
    }

    #[test]
    fn float_accounts_follow_the_flag() {
        let eoa = Address::repeat_byte(0x11);
        let swapper = Address::repeat_byte(0x22);
        let off = float_accounts(false, eoa, swapper);
        assert_eq!(off.eth, swapper);
        assert_eq!(off.weth, swapper);
        assert_eq!(off.usdg, swapper);
        let on = float_accounts(true, eoa, swapper);
        assert_eq!(on.eth, eoa);
        assert_eq!(on.weth, eoa);
        assert_eq!(on.usdg, eoa);
    }

    #[test]
    fn decide_self_call_requires_the_delegation_designator() {
        let implementation = Address::repeat_byte(0xD1);
        assert!(!decide_self_call(None, Some(&[0xef, 0x01, 0x00])));
        assert!(!decide_self_call(Some(implementation), None));
        assert!(!decide_self_call(Some(implementation), Some(&[])));
        let mut wrong = vec![0xef, 0x01, 0x00];
        wrong.extend_from_slice(Address::repeat_byte(0xD2).as_slice());
        assert!(!decide_self_call(Some(implementation), Some(&wrong)));
        let mut code = vec![0xef, 0x01, 0x00];
        code.extend_from_slice(implementation.as_slice());
        assert!(delegation_matches(&code, implementation));
        assert!(decide_self_call(Some(implementation), Some(&code)));
    }

    #[test]
    fn boot_nonce_in_self_call_mode_requires_the_chain() {
        let missing = boot_nonce(true, None, 400, true, true);
        assert!(!missing.arm);
        assert!(missing.nonce.is_none());
        let ready = boot_nonce(true, Some(402), 400, true, true);
        assert!(ready.arm);
        assert_eq!(ready.nonce, Some(402));
        let fallback = boot_nonce(false, None, 400, false, true);
        assert!(fallback.arm);
        assert_eq!(fallback.nonce, Some(400));
        let blocked = boot_nonce(false, None, 0, false, true);
        assert!(!blocked.arm);
    }

    #[test]
    fn fill_destinations_drop_the_swapper_when_delegated() {
        let eoa = Address::repeat_byte(0x11);
        let swapper = Address::repeat_byte(0x22);
        assert_eq!(fill_destinations(false, eoa, swapper), vec![swapper, eoa]);
        assert_eq!(fill_destinations(true, eoa, swapper), vec![eoa]);
    }
}
