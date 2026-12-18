use alloy::primitives::{keccak256, Address, B256};
use alloy::rpc::types::TransactionReceipt;

/// The leader's real execution entrypoint for one classified trade — parallel
/// metadata to `RoutePlan` (which stays pool-path only, so `plan_hash`
/// identity for exit reversal is unaffected; design §7.1).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionSurface {
    pub chain_id: u64,
    pub tx_to: Option<Address>,
    pub selector: Option<[u8; 4]>,
    pub unlocker: Option<Address>,
    pub hooks: Vec<Address>,
    pub side: &'static str,
}

/// Addresses that called `PoolManager.swap` under the lock in this receipt,
/// read from the indexed `sender` of `PoolManager.Swap`
/// (`Swap(bytes32 indexed id, address indexed sender, ...)`) — `topics[2]`.
///
/// This is why the design needs no `debug_traceTransaction`: the authorized
/// buyer the hook authorizes against is already in a log we iterate. Only the
/// configured PoolManager's own logs count, since any contract can emit a
/// colliding topic0 (same posture as `extract::v4_swap_net_deltas`).
pub fn v4_swap_senders(receipt: &TransactionReceipt, pool_manager: Address) -> Vec<Address> {
    let mut out: Vec<Address> = Vec::new();
    for log in receipt.inner.logs() {
        if log.inner.address != pool_manager
            || log.topics().first() != Some(&crate::venues::extract::V4_SWAP_TOPIC0)
        {
            continue;
        }
        let Some(sender) = log.topics().get(2) else {
            continue;
        };
        let sender = Address::from_word(*sender);
        if !out.contains(&sender) {
            out.push(sender);
        }
    }
    out
}

pub fn surface_from_receipt(
    chain_id: u64,
    receipt: &TransactionReceipt,
    tx_to: Option<Address>,
    calldata: &[u8],
    pool_manager: Address,
    hooks: Vec<Address>,
    side: &'static str,
) -> ExecutionSurface {
    ExecutionSurface {
        chain_id,
        tx_to,
        selector: calldata.get(..4).map(|s| [s[0], s[1], s[2], s[3]]),
        // First distinct swap sender: single-hop is the only shape in scope,
        // and a multi-hop route would be refused upstream as `v4_multi_hop`.
        unlocker: v4_swap_senders(receipt, pool_manager).into_iter().next(),
        hooks,
        side,
    }
}

impl ExecutionSurface {
    /// Stable key for one surface *instance*. Hooks are sorted so log ordering
    /// cannot produce two hashes for the same surface. Adapter lookup keys on
    /// `family_hash` (Task 4) first — this is the narrower fallback.
    pub fn surface_hash(&self) -> B256 {
        let mut buf: Vec<u8> = Vec::new();
        buf.extend_from_slice(&self.chain_id.to_be_bytes());
        buf.extend_from_slice(self.tx_to.unwrap_or(Address::ZERO).as_slice());
        buf.extend_from_slice(&self.selector.unwrap_or_default());
        buf.extend_from_slice(self.unlocker.unwrap_or(Address::ZERO).as_slice());
        let mut hooks = self.hooks.clone();
        hooks.sort_unstable();
        for h in hooks {
            buf.extend_from_slice(h.as_slice());
        }
        keccak256(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::consensus::{Receipt, ReceiptEnvelope, ReceiptWithBloom};
    use alloy::primitives::{Address, Bytes, LogData, B256};
    use alloy::rpc::types::{Log, TransactionReceipt};

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    /// A `PoolManager.Swap` log: topics = [topic0, poolId, sender].
    fn swap_log(pool_manager: Address, sender: Address) -> Log {
        Log {
            inner: alloy::primitives::Log {
                address: pool_manager,
                data: LogData::new_unchecked(
                    vec![
                        crate::venues::extract::V4_SWAP_TOPIC0,
                        B256::from([7u8; 32]),
                        sender.into_word(),
                    ],
                    Bytes::new(),
                ),
            },
            ..Default::default()
        }
    }

    fn receipt_with(logs: Vec<Log>) -> TransactionReceipt {
        TransactionReceipt {
            inner: ReceiptEnvelope::Legacy(ReceiptWithBloom {
                receipt: Receipt {
                    status: true.into(),
                    cumulative_gas_used: 0,
                    logs,
                },
                logs_bloom: Default::default(),
            }),
            transaction_hash: B256::ZERO,
            transaction_index: None,
            block_hash: None,
            block_number: None,
            gas_used: 0,
            effective_gas_price: 0,
            blob_gas_used: None,
            blob_gas_price: None,
            from: Address::ZERO,
            to: None,
            contract_address: None,
            state_root: None,
            authorization_list: None,
        }
    }

    #[test]
    fn unlocker_is_the_indexed_swap_sender_with_no_trace() {
        let pm = addr(99);
        let unlocker = addr(0x91);
        let receipt = receipt_with(vec![swap_log(pm, unlocker)]);
        assert_eq!(v4_swap_senders(&receipt, pm), vec![unlocker]);
    }

    #[test]
    fn only_the_configured_pool_managers_logs_count() {
        let receipt = receipt_with(vec![swap_log(addr(98), addr(0x91))]);
        assert!(
            v4_swap_senders(&receipt, addr(99)).is_empty(),
            "any contract can emit a colliding topic0"
        );
    }

    #[test]
    fn surface_captures_router_selector_and_unlocker() {
        let pm = addr(99);
        let router = addr(0x32);
        let unlocker = addr(0x91);
        let hook = addr(0xf2);
        // acceptBidAsTokens(uint256,uint256) selector + two words.
        let calldata = [vec![0x20, 0xbd, 0x63, 0xba], vec![0u8; 64]].concat();
        let surface = surface_from_receipt(
            8008,
            &receipt_with(vec![swap_log(pm, unlocker)]),
            Some(router),
            &calldata,
            pm,
            vec![hook],
            "buy",
        );
        assert_eq!(surface.tx_to, Some(router));
        assert_eq!(surface.selector, Some([0x20, 0xbd, 0x63, 0xba]));
        assert_eq!(
            surface.unlocker,
            Some(unlocker),
            "the authorized buyer, not the outer router, is what the hook checks"
        );
        assert_eq!(surface.hooks, vec![hook]);
    }

    #[test]
    fn surface_hash_is_stable_and_order_independent_across_hooks() {
        let pm = addr(99);
        let receipt = receipt_with(vec![swap_log(pm, addr(0x91))]);
        let calldata = vec![1u8, 2, 3, 4];
        let a = surface_from_receipt(
            8008,
            &receipt,
            Some(addr(0x32)),
            &calldata,
            pm,
            vec![addr(1), addr(2)],
            "buy",
        );
        let b = surface_from_receipt(
            8008,
            &receipt,
            Some(addr(0x32)),
            &calldata,
            pm,
            vec![addr(2), addr(1)],
            "buy",
        );
        assert_eq!(a.surface_hash(), b.surface_hash());
        assert_eq!(a.surface_hash(), a.surface_hash());
    }

    #[test]
    fn surface_hash_separates_different_routers() {
        let pm = addr(99);
        let receipt = receipt_with(vec![swap_log(pm, addr(0x91))]);
        let calldata = vec![1u8, 2, 3, 4];
        let a = surface_from_receipt(8008, &receipt, Some(addr(1)), &calldata, pm, vec![], "buy");
        let b = surface_from_receipt(8008, &receipt, Some(addr(2)), &calldata, pm, vec![], "buy");
        assert_ne!(a.surface_hash(), b.surface_hash());
    }

    #[test]
    fn a_generic_receipt_with_no_v4_swap_has_no_unlocker() {
        let surface = surface_from_receipt(
            8008,
            &receipt_with(vec![]),
            Some(addr(5)),
            &[1, 2, 3, 4],
            addr(99),
            vec![],
            "buy",
        );
        assert_eq!(surface.unlocker, None);
    }
}
