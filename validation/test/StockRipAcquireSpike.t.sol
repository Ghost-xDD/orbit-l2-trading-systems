// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test, console2, Vm} from "forge-std/Test.sol";

/// Spike: can StockRip.acquire credit RIP synchronously with our ETH, no bid?
/// forge test --root validation --match-contract StockRipAcquireSpike --fork-url "$ALCHEMY_RPC" -vvv
interface IStockRip {
    function quoteAcquisitionPrice() external view returns (uint256);
    function acquisitionFee() external view returns (uint256);
    function token() external view returns (address);
    function activeListingCount() external view returns (uint256);
    function pendingAcquisitionCount() external view returns (uint256);
    function unsettledAcquisitionCount() external view returns (uint256);
    function unfulfilledVrfCount() external view returns (uint256);
    function acquire(uint256 count, uint256 maxFee) external payable;
    function acquire(uint256 count, uint256 maxFee, uint256 a) external payable;
    function acquireBatch(uint256 count, uint256 maxFee, uint256 a) external payable;
    function processAcquisitions(uint256 max) external returns (uint256);
    function finalizeUnsettled(uint256 max) external;
    function prepareRequests(uint256 max) external payable;
    function requestFee() external view returns (uint256);
}

interface IERC20 {
    function balanceOf(address) external view returns (uint256);
}

contract StockRipAcquireSpike is Test {
    address constant STOCK = 0x32E8D5b0b8643dC002864a2F5e4481E59eb714CB;
    address us = makeAddr("radar");

    function setUp() public {
        vm.deal(us, 50 ether);
    }

    function test_spike_acquire_one_sync_credits_rip() public {
        IStockRip s = IStockRip(STOCK);
        uint256 fee = s.acquisitionFee();
        uint256 quote = s.quoteAcquisitionPrice();
        address token = s.token();
        console2.log("fee", fee);
        console2.log("quote", quote);
        console2.log("activeListings", s.activeListingCount());
        console2.log("pending", s.pendingAcquisitionCount());
        console2.log("unsettled", s.unsettledAcquisitionCount());
        try s.unfulfilledVrfCount() returns (uint256 n) {
            console2.log("unfulfilledVrf", n);
        } catch {}

        uint256 balBefore = IERC20(token).balanceOf(us);
        vm.recordLogs();

        // Pass maxFee = type(uint256).max so AcquisitionFeeTooHigh cannot fire.
        bool ok;
        vm.prank(us);
        try s.acquire{value: quote}(1, type(uint256).max) {
            ok = true;
            console2.log("acquire(1,max) value=quote OK");
        } catch (bytes memory r) {
            console2.log("acquire(1,max) value=quote REVERT");
            console2.logBytes(r);
        }

        if (!ok) {
            vm.prank(us);
            try s.acquire{value: quote * 2}(1, type(uint256).max) {
                ok = true;
                console2.log("acquire(1,max) value=2*quote OK");
            } catch (bytes memory r) {
                console2.log("acquire(1,max) value=2*quote REVERT");
                console2.logBytes(r);
            }
        }

        if (!ok) {
            vm.prank(us);
            try s.acquire{value: quote * 2}(1, type(uint256).max, 0) {
                ok = true;
                console2.log("acquire3 OK");
            } catch (bytes memory r) {
                console2.log("acquire3 REVERT");
                console2.logBytes(r);
            }
        }

        if (!ok) {
            console2.log("ANSWER: NO - could not even enter acquire");
            return;
        }

        uint256 balAfter = IERC20(token).balanceOf(us);
        uint256 pending = s.pendingAcquisitionCount();
        uint256 unsettled = s.unsettledAcquisitionCount();
        console2.log("balAfter", balAfter);
        console2.log("delta", balAfter - balBefore);
        console2.log("pending", pending);
        console2.log("unsettled", unsettled);
        try s.unfulfilledVrfCount() returns (uint256 n) {
            console2.log("unfulfilledVrfAfter", n);
        } catch {}

        Vm.Log[] memory logs = vm.getRecordedLogs();
        bytes32 tfer = keccak256("Transfer(address,address,uint256)");
        bool credited;
        uint256 xfers;
        for (uint256 i; i < logs.length; i++) {
            if (logs[i].topics.length >= 3 && logs[i].topics[0] == tfer && logs[i].emitter == token) {
                xfers++;
                address to = address(uint160(uint256(logs[i].topics[2])));
                if (to == us) credited = true;
            }
        }
        console2.log("tokenTransfersInTx", xfers);
        console2.log("creditedViaTransfer", credited);

        if (balAfter == balBefore) {
            console2.log("No RIP yet - trying processAcquisitions / prepareRequests");
            try s.processAcquisitions(10) returns (uint256 n) {
                console2.log("processAcquisitions", n);
            } catch (bytes memory r) {
                console2.log("processAcquisitions revert");
                console2.logBytes(r);
            }
            console2.log("bal after process", IERC20(token).balanceOf(us));
            console2.log("pending after process", s.pendingAcquisitionCount());
            console2.log("unsettled after process", s.unsettledAcquisitionCount());

            try s.requestFee() returns (uint256 rf) {
                console2.log("requestFee", rf);
                vm.deal(us, us.balance + rf * 5);
                vm.prank(us);
                try s.prepareRequests{value: rf}(1) {
                    console2.log("prepareRequests OK");
                } catch (bytes memory r) {
                    console2.log("prepareRequests revert");
                    console2.logBytes(r);
                }
            } catch {}
            console2.log("bal after prepare", IERC20(token).balanceOf(us));
            try s.unfulfilledVrfCount() returns (uint256 n) {
                console2.log("unfulfilledVrf final", n);
            } catch {}
        }

        if (IERC20(token).balanceOf(us) > balBefore) {
            console2.log("ANSWER: YES - RIP credited without pre-existing bid");
            console2.log("SYNC_IN_ACQUIRE_TX", balAfter > balBefore);
        } else {
            console2.log("ANSWER: NO - acquire did not credit RIP without VRF/settlement wait");
        }
    }
}
