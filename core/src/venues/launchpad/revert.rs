use crate::venues::sim::{V4SimFailure, V4SimStep};
use alloy::primitives::Address;

/// `bytes4(keccak256("ExternalBuysDisabled()"))` — the RIP-family hook's
/// refusal of any buyer that is not the launchpad's authorized unlocker.
/// Observed on cold `eth_call` through `RadarSwapperV4` (design §2).
///
/// Fork-confirmed outer wrapper (Task 9): the live payload is not bare —
/// Uniswap V4 periphery wraps it as `WrappedError(address,bytes4,bytes,bytes)`
/// (`0x90bfb865`). The byte-scan below still matches because the inner
/// `0x9e63f991` appears inside that wrapper payload. See
/// `docs/superpowers/v4-execution/2026-07-29-rip-buyfor-evidence.md`.
pub const EXTERNAL_BUYS_DISABLED: [u8; 4] = [0x9e, 0x63, 0xf9, 0x91];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateShape {
    /// Decoded a known launchpad gate error.
    ExternalBuysDisabled,
    /// Undecodable buy-step revert that names the hook address. Telemetry /
    /// suspicion only — many unrelated failures can carry the hook bytes, so
    /// this must not permanently fail-close a family. The alternative of
    /// filing it as a honeypot is what hid the RIP class for 64 buys.
    HookRejected,
    /// Not a gate: honeypot round trip, dust, or sim infrastructure.
    NotGateShaped,
}

pub fn outer_selector(data: &[u8]) -> Option<[u8; 4]> {
    data.get(..4).map(|s| [s[0], s[1], s[2], s[3]])
}

/// Classify a failed round-trip step. Only a **buy**-step failure can be gate
/// shaped: if the buy succeeded and the sell failed, that is the honeypot
/// class by definition, and a gate label there would authorize opening bags we
/// cannot exit.
pub fn classify_revert(failure: &V4SimFailure, hook: Address) -> GateShape {
    if failure.step != V4SimStep::Buy {
        return GateShape::NotGateShaped;
    }
    let Some(data) = failure.revert_data.as_ref() else {
        return GateShape::NotGateShaped;
    };
    let bytes = data.as_ref();
    if bytes
        .windows(EXTERNAL_BUYS_DISABLED.len())
        .any(|w| w == EXTERNAL_BUYS_DISABLED)
    {
        return GateShape::ExternalBuysDisabled;
    }
    // An undecodable revert that names the hook is still the hook refusing us.
    if bytes
        .windows(Address::len_bytes())
        .any(|w| w == hook.as_slice())
    {
        return GateShape::HookRejected;
    }
    GateShape::NotGateShaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::sim::{V4SimFailure, V4SimStep};
    use alloy::primitives::{Address, Bytes};

    fn hook() -> Address {
        "0xf295127365a2c3055fdfba01b0596da56dcfa444"
            .parse()
            .expect("valid literal address")
    }

    fn buy_revert(data: Vec<u8>) -> V4SimFailure {
        V4SimFailure {
            step: V4SimStep::Buy,
            revert_data: Some(Bytes::from(data)),
            halt: None,
        }
    }

    #[test]
    fn bare_external_buys_disabled_is_recognized() {
        let f = buy_revert(vec![0x9e, 0x63, 0xf9, 0x91]);
        assert_eq!(classify_revert(&f, hook()), GateShape::ExternalBuysDisabled);
    }

    #[test]
    fn wrapped_external_buys_disabled_is_recognized() {
        // V4-core bubbles a hook revert inside a wrapper whose exact selector
        // is not yet confirmed (Task 9). Scanning the payload for the inner
        // selector must work regardless of the wrapper's shape.
        let mut data = vec![0xaa, 0xbb, 0xcc, 0xdd];
        data.extend_from_slice(&[0u8; 12]);
        data.extend_from_slice(hook().as_slice());
        data.extend_from_slice(&[0x9e, 0x63, 0xf9, 0x91]);
        data.extend_from_slice(&[0u8; 28]);
        assert_eq!(
            classify_revert(&buy_revert(data), hook()),
            GateShape::ExternalBuysDisabled
        );
    }

    #[test]
    fn unknown_revert_naming_the_hook_is_hook_rejected() {
        // Gate we cannot decode yet, but the hook address is in the payload:
        // treat as gated until decoded rather than as a honeypot.
        let mut data = vec![0xaa, 0xbb, 0xcc, 0xdd];
        data.extend_from_slice(&[0u8; 12]);
        data.extend_from_slice(hook().as_slice());
        assert_eq!(
            classify_revert(&buy_revert(data), hook()),
            GateShape::HookRejected
        );
    }

    #[test]
    fn a_sell_step_failure_is_never_gate_shaped() {
        // Buy succeeded and the sell failed: that is the honeypot class, and
        // misfiling it as a launchpad gate would open unsellable bags.
        let f = V4SimFailure {
            step: V4SimStep::Sell,
            revert_data: Some(Bytes::from(vec![0x9e, 0x63, 0xf9, 0x91])),
            halt: None,
        };
        assert_eq!(classify_revert(&f, hook()), GateShape::NotGateShaped);
    }

    #[test]
    fn infrastructure_failures_are_never_gate_shaped() {
        for step in [V4SimStep::SwapperDeploy, V4SimStep::FloatFund] {
            let f = V4SimFailure {
                step,
                revert_data: Some(Bytes::from(vec![0x9e, 0x63, 0xf9, 0x91])),
                halt: None,
            };
            assert_eq!(classify_revert(&f, hook()), GateShape::NotGateShaped);
        }
    }

    #[test]
    fn a_revert_unrelated_to_the_hook_is_not_gate_shaped() {
        let other: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let mut data = vec![0xaa, 0xbb, 0xcc, 0xdd];
        data.extend_from_slice(&[0u8; 12]);
        data.extend_from_slice(other.as_slice());
        assert_eq!(
            classify_revert(&buy_revert(data), hook()),
            GateShape::NotGateShaped
        );
    }

    #[test]
    fn outer_selector_reads_the_first_four_bytes() {
        assert_eq!(outer_selector(&[1, 2, 3, 4, 5]), Some([1, 2, 3, 4]));
        assert_eq!(outer_selector(&[1, 2, 3]), None);
    }
}
