use super::revert::EXTERNAL_BUYS_DISABLED;
use super::surface::ExecutionSurface;
use alloy::primitives::{keccak256, Address, B256};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeFingerprint {
    pub unlocker_codehash: Option<B256>,
    pub hook_codehash: Option<B256>,
    /// The hook's runtime code embeds a known gate error selector. Positive
    /// evidence that this hook refuses outside buyers — available before any
    /// leader has cost us a fill (design §5.4).
    ///
    /// **Classification only.** Never let this refuse a buy the generic cold
    /// sim clears; a false positive must not cost us ungated fills.
    pub hook_contains_gate_selector: bool,
}

pub fn code_contains_gate_selector(code: &[u8]) -> bool {
    code.windows(EXTERNAL_BUYS_DISABLED.len())
        .any(|w| w == EXTERNAL_BUYS_DISABLED)
}

/// Family identity: what the code *is*, not where it is deployed (A3). A
/// launchpad that redeploys the same unlocker/hook code for its next token
/// hashes identically, so an existing reviewed adapter keeps working.
pub fn family_hash(surface: &ExecutionSurface, fp: &CodeFingerprint) -> B256 {
    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(&surface.chain_id.to_be_bytes());
    buf.extend_from_slice(&surface.selector.unwrap_or_default());
    buf.extend_from_slice(fp.unlocker_codehash.unwrap_or(B256::ZERO).as_slice());
    buf.extend_from_slice(fp.hook_codehash.unwrap_or(B256::ZERO).as_slice());
    keccak256(buf)
}

/// Per-address runtime-code cache. Codehashes are needed once per newly seen
/// address, not per trade, so the hot path pays at most two `eth_getCode`
/// calls the first time a launchpad appears.
#[derive(Default)]
pub struct CodeCache {
    entries: Mutex<HashMap<Address, (B256, bool)>>,
}

impl CodeCache {
    pub async fn fingerprint(&self, rpc: &str, surface: &ExecutionSurface) -> CodeFingerprint {
        // Concurrent, not sequential (see task's Performance note): a
        // cache-miss cold path must pay one RPC round trip, not two, on the
        // exact trade where speed matters most.
        let unlocker_fut = async {
            match surface.unlocker {
                Some(a) => self.lookup(rpc, a).await,
                None => None,
            }
        };
        let hook_fut = async {
            match surface.hooks.first().copied() {
                Some(a) => self.lookup(rpc, a).await,
                None => None,
            }
        };
        let (unlocker, hook) = tokio::join!(unlocker_fut, hook_fut);
        CodeFingerprint {
            unlocker_codehash: unlocker.map(|(h, _)| h),
            hook_codehash: hook.map(|(h, _)| h),
            hook_contains_gate_selector: hook.map(|(_, gated)| gated).unwrap_or(false),
        }
    }

    async fn lookup(&self, rpc: &str, addr: Address) -> Option<(B256, bool)> {
        if let Some(hit) = self.entries.lock().ok().and_then(|m| m.get(&addr).copied()) {
            return Some(hit);
        }
        let code = match crate::chain::get_code(rpc, addr).await {
            Ok(c) => c,
            Err(e) => {
                // Fail soft: a missing codehash degrades family matching to
                // the address-keyed `surface_hash`, it must not drop the trade.
                tracing::debug!(%addr, ?e, "launchpad codehash lookup failed");
                return None;
            }
        };
        let entry = (keccak256(&code), code_contains_gate_selector(&code));
        if let Ok(mut m) = self.entries.lock() {
            m.insert(addr, entry);
        }
        Some(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy::primitives::Address;

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    fn surface(unlocker: Option<Address>, hooks: Vec<Address>) -> ExecutionSurface {
        ExecutionSurface {
            chain_id: 8008,
            tx_to: Some(addr(0x32)),
            selector: Some([0x06, 0x50, 0x1a, 0x6a]),
            unlocker,
            hooks,
            side: "buy",
        }
    }

    #[test]
    fn gate_selector_is_found_as_a_push4_constant_in_runtime_code() {
        // solc emits a custom error as `PUSH4 <selector>` before the revert.
        let code = [
            vec![0x60, 0x00, 0x63],
            EXTERNAL_BUYS_DISABLED.to_vec(),
            vec![0xfd],
        ]
        .concat();
        assert!(code_contains_gate_selector(&code));
    }

    #[test]
    fn unrelated_code_does_not_fingerprint_as_gated() {
        assert!(!code_contains_gate_selector(&[
            0x60, 0x00, 0x60, 0x00, 0xf3
        ]));
        assert!(!code_contains_gate_selector(&[]));
    }

    #[test]
    fn family_hash_ignores_addresses_so_a_redeploy_matches() {
        // Same launchpad code, brand-new hook and unlocker instances: the
        // family must match or the RIP adapter would be re-derived per token.
        let fp = CodeFingerprint {
            unlocker_codehash: Some(B256::from([1u8; 32])),
            hook_codehash: Some(B256::from([2u8; 32])),
            hook_contains_gate_selector: true,
        };
        let first = family_hash(&surface(Some(addr(0x91)), vec![addr(0xf2)]), &fp);
        let redeployed = family_hash(&surface(Some(addr(0x77)), vec![addr(0x88)]), &fp);
        assert_eq!(first, redeployed);
    }

    #[test]
    fn family_hash_separates_different_code() {
        let s = surface(Some(addr(0x91)), vec![addr(0xf2)]);
        let a = CodeFingerprint {
            unlocker_codehash: Some(B256::from([1u8; 32])),
            hook_codehash: Some(B256::from([2u8; 32])),
            hook_contains_gate_selector: true,
        };
        let b = CodeFingerprint {
            unlocker_codehash: Some(B256::from([9u8; 32])),
            hook_codehash: Some(B256::from([2u8; 32])),
            hook_contains_gate_selector: true,
        };
        assert_ne!(family_hash(&s, &a), family_hash(&s, &b));
    }

    #[test]
    fn family_hash_separates_different_selectors_on_the_same_code() {
        let fp = CodeFingerprint {
            unlocker_codehash: Some(B256::from([1u8; 32])),
            hook_codehash: Some(B256::from([2u8; 32])),
            hook_contains_gate_selector: true,
        };
        let mut buy_for = surface(Some(addr(0x91)), vec![addr(0xf2)]);
        let mut accept_bid = buy_for.clone();
        buy_for.selector = Some([0x06, 0x50, 0x1a, 0x6a]);
        accept_bid.selector = Some([0x20, 0xbd, 0x63, 0xba]);
        assert_ne!(family_hash(&buy_for, &fp), family_hash(&accept_bid, &fp));
    }
}
