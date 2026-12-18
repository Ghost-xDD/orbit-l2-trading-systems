use alloy::primitives::{Address, U256};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ff49Arm {
    pub token: Address,
    pub id: u32,
    pub clip: U256,
    pub holding: bool,
}

#[derive(Debug, Default, Clone)]
pub struct WarmIndex {
    pons_curves: HashMap<Address, Address>, // curve -> token
    ff49: Option<Ff49Arm>,
}

impl WarmIndex {
    pub fn is_pons_curve(&self, to: Address) -> bool {
        self.pons_curves.contains_key(&to)
    }

    pub fn token_for_curve(&self, to: Address) -> Option<Address> {
        self.pons_curves.get(&to).copied()
    }

    pub fn insert_pons_curve(&mut self, curve: Address, token: Address) {
        self.pons_curves.insert(curve, token);
    }

    pub fn knows_token(&self, token: Address) -> bool {
        self.pons_curves.values().any(|&t| t == token)
    }

    pub fn ff49(&self) -> Option<Ff49Arm> {
        self.ff49
    }

    pub fn set_ff49(&mut self, arm: Ff49Arm) {
        self.ff49 = Some(arm);
    }

    pub fn clear_ff49(&mut self) {
        self.ff49 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::Address;

    #[test]
    fn unknown_address_is_not_a_curve() {
        let idx = WarmIndex::default();
        assert!(!idx.is_pons_curve(Address::repeat_byte(0x11)));
    }

    #[test]
    fn observe_curve_then_claims() {
        let mut idx = WarmIndex::default();
        let curve = Address::repeat_byte(0x42);
        let token = Address::repeat_byte(0x43);
        idx.insert_pons_curve(curve, token);
        assert!(idx.is_pons_curve(curve));
        assert_eq!(idx.token_for_curve(curve), Some(token));
    }

    #[test]
    fn ff49_boot_then_same_token_arm_keeps_holding() {
        use alloy::primitives::{address, U256};
        let token = address!("38354ef4be7a52f2c415b894d65fd04835f1c4fd");
        let mut idx = WarmIndex::default();
        idx.set_ff49(Ff49Arm {
            token,
            id: 0x361,
            clip: U256::from(150_000_000_000_000_000u128),
            holding: true,
        });
        let arm = idx.ff49().unwrap();
        assert!(arm.holding);
        assert_eq!(arm.id, 0x361);
        idx.clear_ff49();
        assert!(idx.ff49().is_none());
    }
}
