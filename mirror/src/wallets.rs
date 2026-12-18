use alloy::primitives::{Address, U256};
use alloy::signers::local::PrivateKeySigner;
use std::collections::HashMap;

use crate::types::{USDG, WETH};

pub struct Wallet {
    pub address: Address,
    pub swapper: Address,
    nonce: u64,
    reserved: Option<u64>,
    pair: bool,
    execute_as_eoa: bool,
    balances: HashMap<Address, U256>, // Address::ZERO = native
}

pub struct WalletPool {
    wallets: Vec<Wallet>,
}

#[derive(Clone, Copy, Debug)]
pub struct Claim {
    pub index: usize,
    pub address: Address,
    pub swapper: Address,
    pub nonce: u64, // the reserved nonce
}

#[derive(Clone, Copy, Debug)]
pub struct ClaimPair {
    pub index: usize,
    pub address: Address,
    pub swapper: Address,
    pub buy_nonce: u64,
    pub sell_nonce: u64,
}

impl Wallet {
    pub fn seeded(
        address: Address,
        swapper: Address,
        nonce: u64,
        balances: HashMap<Address, U256>,
    ) -> Self {
        Self {
            address,
            swapper,
            nonce,
            reserved: None,
            pair: false,
            execute_as_eoa: false,
            balances,
        }
    }
}

impl WalletPool {
    pub fn new(wallets: Vec<Wallet>) -> Self {
        Self { wallets }
    }

    pub fn nonce(&self, index: usize) -> u64 {
        self.wallets[index].nonce
    }

    pub fn set_nonce(&mut self, index: usize, nonce: u64) {
        if let Some(w) = self.wallets.get_mut(index) {
            if w.reserved.is_none() {
                w.nonce = nonce;
            }
        }
    }

    pub fn set_execute_as_eoa(&mut self, index: usize, on: bool) {
        if let Some(w) = self.wallets.get_mut(index) {
            w.execute_as_eoa = on;
        }
    }

    pub fn executes_as_eoa(&self, index: usize) -> bool {
        self.wallets.get(index).is_some_and(|w| w.execute_as_eoa)
    }

    pub fn reserved(&self, index: usize) -> bool {
        self.wallets
            .get(index)
            .is_some_and(|w| w.reserved.is_some())
    }

    /// The nonce held in flight, if any. The sidecar re-signs a parked sell
    /// only while this is still the nonce it signed.
    pub fn reserved_nonce(&self, index: usize) -> Option<u64> {
        self.wallets.get(index).and_then(|w| w.reserved)
    }

    /// First wallet with no in-flight send and `balances[funding] >= need`.
    /// Open bags do not block. Reserves the current nonce without incrementing it.
    pub fn claim(&mut self, funding: Address, need: U256) -> Option<Claim> {
        let index = self.wallets.iter().position(|w| {
            w.reserved.is_none() && w.balances.get(&funding).copied().unwrap_or(U256::ZERO) >= need
        })?;
        let w = &mut self.wallets[index];
        w.reserved = Some(w.nonce);
        Some(Claim {
            index,
            address: w.address,
            swapper: w.swapper,
            nonce: w.nonce,
        })
    }

    /// `reserved.take();` nonce unchanged. Other open bags stay.
    pub fn rollback(&mut self, index: usize) {
        if let Some(w) = self.wallets.get_mut(index) {
            w.reserved.take();
            w.pair = false;
        }
    }

    /// `nonce += 1; reserved = None`.
    pub fn commit(&mut self, index: usize) {
        let w = &mut self.wallets[index];
        w.nonce += 1;
        w.reserved = None;
        w.pair = false;
    }

    /// After the last position closes. No-op on in-flight: reserved is the source of truth.
    pub fn release(&mut self, index: usize) {
        if let Some(w) = self.wallets.get_mut(index) {
            if w.reserved.is_none() {
                let _ = index;
            }
        }
    }

    /// Next nonce. Fails if a send is already reserved.
    pub fn reserve(&mut self, index: usize) -> Option<Claim> {
        let w = self.wallets.get_mut(index)?;
        if w.reserved.is_some() {
            return None;
        }
        w.reserved = Some(w.nonce);
        Some(Claim {
            index,
            address: w.address,
            swapper: w.swapper,
            nonce: w.nonce,
        })
    }

    /// Clear a reserve without touching nonce.
    pub fn unreserve(&mut self, index: usize) {
        if let Some(w) = self.wallets.get_mut(index) {
            w.reserved.take();
            w.pair = false;
        }
    }

    pub fn pair(&self, index: usize) -> Option<(Address, Address)> {
        let w = self.wallets.get(index)?;
        Some((w.address, w.swapper))
    }

    pub fn claim_pair(&mut self, funding: Address, need: U256) -> Option<ClaimPair> {
        let index = self.wallets.iter().position(|w| {
            w.reserved.is_none() && w.balances.get(&funding).copied().unwrap_or(U256::ZERO) >= need
        })?;
        let w = &mut self.wallets[index];
        w.reserved = Some(w.nonce);
        w.pair = true;
        Some(ClaimPair {
            index,
            address: w.address,
            swapper: w.swapper,
            buy_nonce: w.nonce,
            sell_nonce: w.nonce + 1,
        })
    }

    pub fn rollback_pair(&mut self, index: usize) {
        if let Some(w) = self.wallets.get_mut(index) {
            w.reserved.take();
            w.pair = false;
        }
    }

    pub fn commit_pair(&mut self, index: usize) {
        let w = &mut self.wallets[index];
        w.nonce += 2;
        w.reserved = None;
        w.pair = false;
    }

    pub fn commit_buy_only(&mut self, index: usize) {
        let w = &mut self.wallets[index];
        w.nonce += 1;
        w.reserved = None;
        w.pair = false;
    }

    /// Buy landed, packed sell is held. Advance one nonce and keep the pair
    /// reserved so nothing else can take n+1.
    pub fn commit_buy_keep_pair(&mut self, index: usize) {
        let w = &mut self.wallets[index];
        w.nonce += 1;
        w.reserved = Some(w.nonce);
        w.pair = true;
    }

    /// Delayed packed sell posted (or dropped). Releases the pair.
    pub fn commit_held_sell(&mut self, index: usize) {
        let w = &mut self.wallets[index];
        w.nonce += 1;
        w.reserved = None;
        w.pair = false;
    }

    /// Restart: re-arm the sell half at the nonce the retained raw was signed with.
    pub fn restore_held_sell_slot(&mut self, index: usize, sell_nonce: u64) {
        let w = &mut self.wallets[index];
        w.nonce = sell_nonce;
        w.reserved = Some(sell_nonce);
        w.pair = true;
    }
}

pub fn load_pool_from_env() -> Option<(WalletPool, HashMap<Address, PrivateKeySigner>)> {
    let key = std::env::var("MIRROR_WALLET_KEY")
        .ok()
        .filter(|s| !s.is_empty())?;
    let swapper: Address = std::env::var("MIRROR_SWAPPER").ok()?.parse().ok()?;
    let nonce: u64 = std::env::var("MIRROR_NONCE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let signer: PrivateKeySigner = key.parse().ok()?;
    let addr = signer.address();
    let balances = HashMap::from([
        (Address::ZERO, U256::MAX),
        (WETH, U256::MAX),
        (USDG, U256::MAX),
    ]);
    let pool = WalletPool::new(vec![Wallet::seeded(addr, swapper, nonce, balances)]);
    let signers = HashMap::from([(addr, signer)]);
    Some((pool, signers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{USDG, WETH};

    fn pool_one() -> WalletPool {
        let w = Wallet {
            address: Address::repeat_byte(0x11),
            swapper: Address::repeat_byte(0x51),
            nonce: 7,
            reserved: None,
            pair: false,
            execute_as_eoa: false,
            balances: HashMap::from([(USDG, U256::from(1_000_000_000u64))]),
        };
        WalletPool { wallets: vec![w] }
    }

    #[test]
    fn claim_reserves_nonce_without_incrementing() {
        let mut p = pool_one();
        let c = p.claim(USDG, U256::from(1)).unwrap();
        assert_eq!(c.nonce, 7);
        assert_eq!(p.wallets[0].nonce, 7);
        assert!(p.reserved(0));
        assert_eq!(p.wallets[0].reserved, Some(7));
    }

    #[test]
    fn rollback_releases_the_same_nonce() {
        let mut p = pool_one();
        let c = p.claim(USDG, U256::from(1)).unwrap();
        p.rollback(c.index);
        assert!(!p.reserved(0));
        assert_eq!(p.wallets[0].nonce, 7);
        assert_eq!(p.wallets[0].reserved, None);
        let c2 = p.claim(USDG, U256::from(1)).unwrap();
        assert_eq!(c2.nonce, 7);
    }

    #[test]
    fn commit_increments_and_allows_next_claim() {
        let mut p = pool_one();
        let c = p.claim(USDG, U256::from(1)).unwrap();
        p.commit(c.index);
        assert_eq!(p.wallets[0].nonce, 8);
        assert!(!p.reserved(0));
        let c2 = p.claim(USDG, U256::from(1)).unwrap();
        assert_eq!(c2.nonce, 8);
    }

    #[test]
    fn insufficient_balance_is_none() {
        let mut p = pool_one();
        assert!(p.claim(USDG, U256::from(u64::MAX)).is_none());
        assert!(p.claim(WETH, U256::from(1)).is_none());
    }

    #[test]
    fn reserved_nonce_reads_the_held_nonce() {
        let mut p = pool_one();
        assert_eq!(p.reserved_nonce(0), None);
        let c = p.claim(USDG, U256::from(1)).unwrap();
        assert_eq!(p.reserved_nonce(c.index), Some(7));
        p.commit(c.index);
        assert_eq!(p.reserved_nonce(c.index), None);
        assert_eq!(p.reserved_nonce(9), None);
    }

    #[test]
    fn reserve_after_commit_is_one_in_flight() {
        let mut p = pool_one();
        let c = p.claim(USDG, U256::from(1)).unwrap();
        p.commit(c.index);
        assert!(p.reserve(c.index).is_some());
        assert_eq!(p.wallets[0].nonce, 8);
        assert_eq!(p.wallets[0].reserved, Some(8));
        assert!(p.reserve(c.index).is_none());
        assert!(p.claim(USDG, U256::from(1)).is_none());
        p.unreserve(c.index);
        assert_eq!(p.wallets[0].reserved, None);
        assert!(p.claim(USDG, U256::from(1)).is_some());
    }

    #[test]
    fn second_claim_while_reserved_is_none() {
        let mut p = pool_one();
        assert!(p.claim(USDG, U256::from(1)).is_some());
        assert!(p.claim(USDG, U256::from(1)).is_none());
    }

    #[test]
    fn claim_pair_holds_n_and_n_plus_one() {
        let mut p = pool_one();
        let c = p.claim_pair(USDG, U256::from(1)).unwrap();
        assert_eq!(c.buy_nonce, 7);
        assert_eq!(c.sell_nonce, 8);
        assert_eq!(p.wallets[0].nonce, 7);
        assert!(p.reserved(0));
        assert!(p.claim(USDG, U256::from(1)).is_none());
        assert!(p.claim_pair(USDG, U256::from(1)).is_none());
        assert!(p.reserve(0).is_none());
    }

    #[test]
    fn rollback_pair_releases_both() {
        let mut p = pool_one();
        p.claim_pair(USDG, U256::from(1)).unwrap();
        p.rollback_pair(0);
        assert!(!p.reserved(0));
        assert_eq!(p.wallets[0].nonce, 7);
        let c = p.claim_pair(USDG, U256::from(1)).unwrap();
        assert_eq!(c.buy_nonce, 7);
    }

    #[test]
    fn commit_pair_advances_two() {
        let mut p = pool_one();
        p.claim_pair(USDG, U256::from(1)).unwrap();
        p.commit_pair(0);
        assert_eq!(p.wallets[0].nonce, 9);
        assert!(!p.reserved(0));
    }

    #[test]
    fn commit_buy_only_advances_one() {
        let mut p = pool_one();
        p.claim_pair(USDG, U256::from(1)).unwrap();
        p.commit_buy_only(0);
        assert_eq!(p.wallets[0].nonce, 8);
        assert!(!p.reserved(0));
        let c = p.claim(USDG, U256::from(1)).unwrap();
        assert_eq!(c.nonce, 8);
    }

    #[test]
    fn commit_buy_keep_pair_blocks_second_claim() {
        let mut p = pool_one();
        p.claim_pair(USDG, U256::from(1)).unwrap();
        p.commit_buy_keep_pair(0);
        assert_eq!(p.wallets[0].nonce, 8);
        assert_eq!(p.reserved_nonce(0), Some(8));
        assert!(p.claim_pair(USDG, U256::from(1)).is_none());
        assert!(p.claim(USDG, U256::from(1)).is_none());
    }

    #[test]
    fn commit_held_sell_releases() {
        let mut p = pool_one();
        p.claim_pair(USDG, U256::from(1)).unwrap();
        p.commit_buy_keep_pair(0);
        p.commit_held_sell(0);
        assert_eq!(p.wallets[0].nonce, 9);
        assert!(!p.reserved(0));
        let c = p.claim_pair(USDG, U256::from(1)).unwrap();
        assert_eq!(c.buy_nonce, 9);
        assert_eq!(c.sell_nonce, 10);
    }

    #[test]
    fn claim_pair_none_when_already_reserved() {
        let mut p = pool_one();
        assert!(p.claim(USDG, U256::from(1)).is_some());
        assert!(p.claim_pair(USDG, U256::from(1)).is_none());
    }

    #[test]
    fn load_signers_none_when_key_unset() {
        let key = std::env::var("MIRROR_WALLET_KEY").ok();
        let swapper = std::env::var("MIRROR_SWAPPER").ok();
        let nonce = std::env::var("MIRROR_NONCE").ok();
        unsafe {
            std::env::remove_var("MIRROR_WALLET_KEY");
            std::env::remove_var("MIRROR_SWAPPER");
            std::env::remove_var("MIRROR_NONCE");
        }
        let got = super::load_pool_from_env();
        unsafe {
            match key {
                Some(v) => std::env::set_var("MIRROR_WALLET_KEY", v),
                None => std::env::remove_var("MIRROR_WALLET_KEY"),
            }
            match swapper {
                Some(v) => std::env::set_var("MIRROR_SWAPPER", v),
                None => std::env::remove_var("MIRROR_SWAPPER"),
            }
            match nonce {
                Some(v) => std::env::set_var("MIRROR_NONCE", v),
                None => std::env::remove_var("MIRROR_NONCE"),
            }
        }
        assert!(got.is_none());
    }

    #[test]
    fn wallets_source_has_no_rpc() {
        let src = include_str!("wallets.rs");
        for needle in [
            concat!("Pro", "vider"),
            concat!("get_transaction_", "count"),
            concat!("estimate", "Gas"),
            concat!("eth_sendRaw", "Transaction"),
        ] {
            assert!(
                !src.contains(needle),
                "wallets.rs must not mention {needle}"
            );
        }
    }
}
