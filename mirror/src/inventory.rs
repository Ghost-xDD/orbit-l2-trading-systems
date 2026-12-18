use crate::types::LeaderTrade;
use alloy::primitives::{Address, U256};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaderInventory {
    pub received: U256,
    pub sold: U256,
    pub receipt_resolved: bool,
    #[serde(default)]
    pub needs_raise: bool,
}

/// New `received` that makes remaining == `chain`, or `None` if chain is not above the notebook.
pub fn raise_received(inv: Option<&LeaderInventory>, chain: U256) -> Option<U256> {
    let sold = inv.map(|i| i.sold).unwrap_or(U256::ZERO);
    let remaining = inv
        .map(|i| i.received.saturating_sub(i.sold))
        .unwrap_or(U256::ZERO);
    if chain > remaining {
        Some(sold.saturating_add(chain))
    } else {
        None
    }
}

#[derive(Debug, Default, Clone)]
pub struct InventoryBook {
    inner: HashMap<(Address, Address), LeaderInventory>,
}

impl InventoryBook {
    pub fn get(&self, leader: Address, token: Address) -> Option<&LeaderInventory> {
        self.inner.get(&(leader, token))
    }

    pub fn observe_exact(&mut self, trade: &LeaderTrade) {
        let key = (trade.leader, trade.token);
        if trade.is_sell {
            let entry = self.inner.entry(key).or_insert(LeaderInventory {
                received: U256::ZERO,
                sold: U256::ZERO,
                receipt_resolved: false,
                needs_raise: false,
            });
            entry.sold = entry.sold.saturating_add(trade.amount_in);
        } else if let Some(inv) = self.inner.get_mut(&key) {
            inv.needs_raise = true;
            if !inv.receipt_resolved {
                inv.received = inv.received.saturating_add(trade.amount_out_min);
            }
        } else {
            self.inner.insert(
                key,
                LeaderInventory {
                    received: trade.amount_out_min,
                    sold: U256::ZERO,
                    receipt_resolved: false,
                    needs_raise: true,
                },
            );
        }
    }

    pub fn correct_received(&mut self, leader: Address, token: Address, received: U256) {
        let entry = self
            .inner
            .entry((leader, token))
            .or_insert(LeaderInventory {
                received: U256::ZERO,
                sold: U256::ZERO,
                receipt_resolved: false,
                needs_raise: false,
            });
        entry.received = received;
        entry.receipt_resolved = true;
        entry.needs_raise = false;
    }

    pub fn remaining(&self, leader: Address, token: Address) -> U256 {
        self.get(leader, token)
            .map(|inv| inv.received.saturating_sub(inv.sold))
            .unwrap_or(U256::ZERO)
    }

    pub fn reset(&mut self, leader: Address, token: Address) {
        self.inner.remove(&(leader, token));
    }

    pub fn retain_pairs(&mut self, keep: &[(Address, Address)]) {
        let keep: HashSet<(Address, Address)> = keep.iter().copied().collect();
        self.inner.retain(|k, _| keep.contains(k));
    }

    pub fn snapshot_pairs(&self, pairs: &[(Address, Address)]) -> Vec<InventoryRow> {
        pairs
            .iter()
            .filter_map(|(leader, token)| {
                self.get(*leader, *token).map(|inv| InventoryRow {
                    leader: *leader,
                    token: *token,
                    received: inv.received,
                    sold: inv.sold,
                    receipt_resolved: inv.receipt_resolved,
                    needs_raise: inv.needs_raise,
                })
            })
            .collect()
    }

    pub fn snapshot(&self) -> Vec<InventoryRow> {
        self.inner
            .iter()
            .map(|((leader, token), inv)| InventoryRow {
                leader: *leader,
                token: *token,
                received: inv.received,
                sold: inv.sold,
                receipt_resolved: inv.receipt_resolved,
                needs_raise: inv.needs_raise,
            })
            .collect()
    }

    pub fn restore(rows: Vec<InventoryRow>) -> Self {
        let mut inner = HashMap::new();
        for row in rows {
            inner.insert(
                (row.leader, row.token),
                LeaderInventory {
                    received: row.received,
                    sold: row.sold,
                    receipt_resolved: row.receipt_resolved,
                    needs_raise: row.needs_raise,
                },
            );
        }
        Self { inner }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryRow {
    pub leader: Address,
    pub token: Address,
    pub received: U256,
    pub sold: U256,
    pub receipt_resolved: bool,
    #[serde(default)]
    pub needs_raise: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{LeaderTrade, MinOutBasis, Route, VenueId};
    use alloy::primitives::{Address, B256, U256};

    fn buy(token: Address, aom: u64) -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::E492,
            token,
            amount_in: U256::from(100),
            amount_out_min: U256::from(aom),
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    fn sell(token: Address, amount: u64) -> LeaderTrade {
        let mut t = buy(token, 0);
        t.is_sell = true;
        t.amount_in = U256::from(amount);
        t.amount_out_min = U256::from(1);
        t
    }

    #[test]
    fn buy_seeds_received_from_amount_out_min() {
        let mut book = InventoryBook::default();
        let token = Address::repeat_byte(0x11);
        book.observe_exact(&buy(token, 80));
        let inv = book.get(Address::repeat_byte(0xaa), token).unwrap();
        assert_eq!(inv.received, U256::from(80));
        assert!(!inv.receipt_resolved);
        assert_eq!(
            book.remaining(Address::repeat_byte(0xaa), token),
            U256::from(80)
        );
    }

    #[test]
    fn receipt_correction_overwrites_and_flags() {
        let mut book = InventoryBook::default();
        let token = Address::repeat_byte(0x11);
        let leader = Address::repeat_byte(0xaa);
        book.observe_exact(&buy(token, 80));
        book.correct_received(leader, token, U256::from(100));
        let inv = book.get(leader, token).unwrap();
        assert_eq!(inv.received, U256::from(100));
        assert!(inv.receipt_resolved);
    }

    #[test]
    fn sell_past_proxy_remaining_saturates_to_zero() {
        let mut book = InventoryBook::default();
        let token = Address::repeat_byte(0x11);
        let leader = Address::repeat_byte(0xaa);
        book.observe_exact(&buy(token, 50));
        book.observe_exact(&sell(token, 80));
        assert_eq!(book.remaining(leader, token), U256::ZERO);
    }

    #[test]
    fn buy_after_reset_seeds_only_this_amount_out_min() {
        let mut book = InventoryBook::default();
        let token = Address::repeat_byte(0x11);
        let leader = Address::repeat_byte(0xaa);
        book.observe_exact(&buy(token, 50));
        book.observe_exact(&sell(token, 80));
        book.reset(leader, token);
        book.observe_exact(&buy(token, 30));
        let inv = book.get(leader, token).unwrap();
        assert_eq!(inv.received, U256::from(30));
        assert_eq!(inv.sold, U256::ZERO);
        assert!(!inv.receipt_resolved);
        assert_eq!(book.remaining(leader, token), U256::from(30));
    }

    #[test]
    fn raise_received_only_when_chain_exceeds_notebook() {
        let inv = LeaderInventory {
            received: U256::from(590),
            sold: U256::from(325),
            receipt_resolved: false,
            needs_raise: false,
        };
        // remaining 265, chain 324 → received becomes sold + chain
        assert_eq!(
            raise_received(Some(&inv), U256::from(324)),
            Some(U256::from(649))
        );
        assert_eq!(raise_received(Some(&inv), U256::from(265)), None);
        assert_eq!(raise_received(Some(&inv), U256::from(200)), None);
        assert_eq!(raise_received(None, U256::from(10)), Some(U256::from(10)));
        assert_eq!(raise_received(None, U256::ZERO), None);
    }

    #[test]
    fn buy_after_resolve_does_not_add_aom() {
        let mut book = InventoryBook::default();
        let token = Address::repeat_byte(0x11);
        let leader = Address::repeat_byte(0xaa);
        book.observe_exact(&buy(token, 80));
        assert!(book.get(leader, token).unwrap().needs_raise);
        book.correct_received(leader, token, U256::from(100));
        let inv = book.get(leader, token).unwrap();
        assert!(inv.receipt_resolved);
        assert!(!inv.needs_raise);
        book.observe_exact(&buy(token, 50));
        let inv = book.get(leader, token).unwrap();
        assert_eq!(inv.received, U256::from(100));
        assert!(inv.needs_raise);
        assert!(inv.receipt_resolved);
    }

    #[test]
    fn snapshot_pairs_skips_tokens_we_do_not_hold() {
        let mut book = InventoryBook::default();
        let leader = Address::repeat_byte(0xaa);
        let kept = Address::repeat_byte(0x11);
        let junk = Address::repeat_byte(0x22);
        book.observe_exact(&buy(kept, 80));
        book.observe_exact(&buy(junk, 40));
        let rows = book.snapshot_pairs(&[(leader, kept)]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].token, kept);
        assert_eq!(rows[0].received, U256::from(80));
        book.retain_pairs(&[(leader, kept)]);
        assert!(book.get(leader, kept).is_some());
        assert!(book.get(leader, junk).is_none());
    }
}
