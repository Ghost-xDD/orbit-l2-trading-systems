use crate::detect::never_arm::is_never_arm;
use crate::detect::pointers::PointerState;
use crate::feed::FeedTx;
use alloy::primitives::{Address, Bytes};
use alloy::sol;
use alloy::sol_types::SolCall;

sol! {
    struct BridgeData {
        bytes32 transactionId;
        string bridge;
        string integrator;
        address referrer;
        address sendingAssetId;
        address receiver;
        uint256 minAmount;
        uint256 destinationChainId;
        bool hasSourceSwaps;
        bool hasDestinationCalls;
    }

    struct SwapData {
        address callTo;
        address approveTo;
        address sendingAssetId;
        address receivingAssetId;
        uint256 fromAmount;
        bytes callData;
        bool requiresDeposit;
    }

    struct TokenPermissions {
        address token;
        uint256 amount;
    }

    struct PermitTransferFrom {
        TokenPermissions permitted;
        uint256 nonce;
        uint256 deadline;
    }

    function startBridgeTokensViaGeneric(BridgeData _bridgeData);
    function swapAndStartBridgeTokensViaGeneric(BridgeData _bridgeData, SwapData[] _swapData);
    function callDiamondWithPermit2(bytes _diamondCalldata, PermitTransferFrom _permit, bytes _signature);
    function callDiamondWithPermit2Witness(bytes _diamondCalldata, address _signer, PermitTransferFrom _permit, bytes _signature);
}

fn from_is_operator_or_treasury(tx_from: Address, pointers: &PointerState) -> bool {
    tx_from == pointers.treasury || tx_from == pointers.operator
}

pub fn decode_lifi_dest(
    tx: &FeedTx,
    pointers: &PointerState,
    lifi_diamond: Address,
    permit2_proxy: Address,
) -> Option<Address> {
    if !from_is_operator_or_treasury(tx.from, pointers) {
        return None;
    }
    let inner = if tx.to == Some(permit2_proxy) {
        unwrap_permit2(&tx.input)?
    } else if tx.to == Some(lifi_diamond) {
        tx.input.clone()
    } else {
        return None;
    };
    let dest = bridge_receiver(&inner)?;
    if dest.is_zero() || is_never_arm(dest) {
        return None;
    }
    Some(dest)
}

pub fn decode_relay_dest(
    tx: &FeedTx,
    pointers: &PointerState,
    relay_depository: Address,
) -> Option<Address> {
    if !from_is_operator_or_treasury(tx.from, pointers) {
        return None;
    }
    if tx.to != Some(relay_depository) {
        return None;
    }
    // depositNative(address depositor, bytes32 id) has no dest.
    None
}

fn unwrap_permit2(input: &Bytes) -> Option<Bytes> {
    if let Ok(call) = callDiamondWithPermit2Call::abi_decode(input, false) {
        return Some(call._diamondCalldata);
    }
    if let Ok(call) = callDiamondWithPermit2WitnessCall::abi_decode(input, false) {
        return Some(call._diamondCalldata);
    }
    None
}

fn bridge_receiver(input: &Bytes) -> Option<Address> {
    if let Ok(call) = startBridgeTokensViaGenericCall::abi_decode(input, false) {
        return Some(call._bridgeData.receiver);
    }
    if let Ok(call) = swapAndStartBridgeTokensViaGenericCall::abi_decode(input, false) {
        return Some(call._bridgeData.receiver);
    }
    None
}

#[cfg(test)]
pub(crate) fn encode_test_lifi_permit2(receiver: Address) -> Bytes {
    let inner = Bytes::from(
        startBridgeTokensViaGenericCall {
            _bridgeData: BridgeData {
                transactionId: alloy::primitives::B256::ZERO,
                bridge: "relay".into(),
                integrator: "jumper.exchange".into(),
                referrer: Address::ZERO,
                sendingAssetId: Address::ZERO,
                receiver,
                minAmount: alloy::primitives::U256::from(10u64.pow(18)),
                destinationChainId: alloy::primitives::U256::from(4663u64),
                hasSourceSwaps: false,
                hasDestinationCalls: false,
            },
        }
        .abi_encode(),
    );
    Bytes::from(
        callDiamondWithPermit2Call {
            _diamondCalldata: inner,
            _permit: PermitTransferFrom {
                permitted: TokenPermissions {
                    token: Address::ZERO,
                    amount: alloy::primitives::U256::from(10u64.pow(18)),
                },
                nonce: alloy::primitives::U256::ZERO,
                deadline: alloy::primitives::U256::from(1u64),
            },
            _signature: Bytes::from(vec![0u8; 65]),
        }
        .abi_encode(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::never_arm::{eth_wei, is_never_arm};
    use crate::detect::observe_native_hopper;
    use crate::detect::pointers::PointerState;
    use crate::feed::FeedTx;
    use alloy::primitives::{B256, U256};

    fn seed_pointers() -> PointerState {
        PointerState {
            treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
                .parse()
                .unwrap(),
            operator: "0x62A89722B96991a8cE3cF98d877aBbCcc24208E7"
                .parse()
                .unwrap(),
            helper: Some(
                "0xAC166bAf1c8b6370bcfC236778F5796B72cb7968"
                    .parse()
                    .unwrap(),
            ),
            candidate: None,
        }
    }

    fn native(from: Address, to: Address, value: U256, input: Bytes) -> FeedTx {
        FeedTx {
            tx_hash: B256::ZERO,
            from,
            to: Some(to),
            input,
            value,
            timestamp: None,
        }
    }

    fn dest_6ab5() -> Address {
        "0x6ab5eF2efCf63fd9C7DE014BC21612300E46A4Ee"
            .parse()
            .unwrap()
    }

    fn permit2_proxy() -> Address {
        "0x8eABB4E117fB70b346592e013855f6d825F50af1"
            .parse()
            .unwrap()
    }

    fn lifi_diamond() -> Address {
        "0xb477751b76cf82d00a686a1232f5fcd772414af3"
            .parse()
            .unwrap()
    }

    fn encoded_bridge(receiver: Address) -> Bytes {
        Bytes::from(
            startBridgeTokensViaGenericCall {
                _bridgeData: BridgeData {
                    transactionId: B256::ZERO,
                    bridge: "relay".into(),
                    integrator: "jumper.exchange".into(),
                    referrer: Address::ZERO,
                    sendingAssetId: Address::ZERO,
                    receiver,
                    minAmount: U256::from(10u64.pow(18)),
                    destinationChainId: U256::from(4663u64),
                    hasSourceSwaps: false,
                    hasDestinationCalls: false,
                },
            }
            .abi_encode(),
        )
    }

    fn encoded_permit2(inner: Bytes) -> Bytes {
        Bytes::from(
            callDiamondWithPermit2Call {
                _diamondCalldata: inner,
                _permit: PermitTransferFrom {
                    permitted: TokenPermissions {
                        token: Address::ZERO,
                        amount: U256::from(10u64.pow(18)),
                    },
                    nonce: U256::ZERO,
                    deadline: U256::from(1u64),
                },
                _signature: Bytes::from(vec![0u8; 65]),
            }
            .abi_encode(),
        )
    }

    #[test]
    fn f70d_payout_is_never_armed() {
        let f70d: Address = "0xf70da97812cb96acdf810712aa562db8dfa3dbef"
            .parse()
            .unwrap();
        let stranger = Address::from([0x44; 20]);
        let tx = native(f70d, stranger, eth_wei(0.70), Bytes::new());
        assert!(observe_native_hopper(&tx, &seed_pointers()).is_none());
        assert!(is_never_arm(f70d));
    }

    #[test]
    fn operator_to_lifi_without_fixture_returns_none() {
        let p = seed_pointers();
        let lifi = lifi_diamond();
        let tx = native(p.operator, lifi, U256::ZERO, Bytes::from(vec![0u8; 4]));
        assert!(decode_lifi_dest(&tx, &p, lifi, permit2_proxy()).is_none());
    }

    #[test]
    fn operator_to_relay_without_fixture_returns_none() {
        let p = seed_pointers();
        let relay: Address = "0x4cd00e387622c35bddb9b4c962c136462338bc31"
            .parse()
            .unwrap();
        let tx = native(p.operator, relay, U256::ZERO, Bytes::from(vec![0u8; 4]));
        assert!(decode_relay_dest(&tx, &p, relay).is_none());
    }

    #[test]
    fn operator_diamond_bridge_data_returns_6ab5() {
        let p = seed_pointers();
        let tx = native(
            p.operator,
            lifi_diamond(),
            U256::ZERO,
            encoded_bridge(dest_6ab5()),
        );
        assert_eq!(
            decode_lifi_dest(&tx, &p, lifi_diamond(), permit2_proxy()),
            Some(dest_6ab5())
        );
    }

    #[test]
    fn operator_permit2proxy_bridge_data_returns_6ab5() {
        let p = seed_pointers();
        let inner = encoded_bridge(dest_6ab5());
        let tx = native(
            p.operator,
            permit2_proxy(),
            U256::ZERO,
            encoded_permit2(inner),
        );
        assert_eq!(
            decode_lifi_dest(&tx, &p, lifi_diamond(), permit2_proxy()),
            Some(dest_6ab5())
        );
    }

    #[test]
    fn stranger_permit2proxy_is_ignored() {
        let p = seed_pointers();
        let inner = encoded_bridge(dest_6ab5());
        let tx = native(
            Address::from([0x11; 20]),
            permit2_proxy(),
            U256::ZERO,
            encoded_permit2(inner),
        );
        assert!(decode_lifi_dest(&tx, &p, lifi_diamond(), permit2_proxy()).is_none());
    }
}
