// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {Hop, RadarSwapperV4} from "../src/RadarSwapperV4.sol";

interface IBuyFor {
    function buyFor(address recipient, uint256 minOut) external payable;
}

interface IERC20 {
    function balanceOf(address) external view returns (uint256);
}

interface IStockRipView {
    function stockRip() external view returns (address);
}

/// Scratch fork probe for design open question §14.1/#1 — permanent research
/// artifact. Phase 1 / `RadarLaunchpadAdapter` was cancelled: `buyFor` is
/// `OnlyStockRip`-gated and StockRip is an NFT-acquisition marketplace, not a
/// swap router. Keep this probe; do not replace it with an adapter test.
///
/// Run: `forge test --root validation --match-contract RipForkProbeTest --fork-url "$ALCHEMY_RPC" -vvv`
contract RipForkProbeTest is Test {
    address constant UNLOCKER = 0x91D032555CB90A8B2792eEaB5F192c41A6a647eF;
    address constant TOKEN = 0xe4b8723d202FDD0298B1D7496A86656b2986C532;
    address constant HOOK = 0xf295127365a2C3055FdfBa01b0596dA56DCFa444;
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;
    // Outer StockRip router — the only address allowed to call buyFor.
    address constant STOCK_RIP = 0x32E8D5b0b8643dC002864a2F5e4481E59eb714CB;

    /// Direct EOA/contract call is refused: buyFor is StockRip-gated.
    function test_buyFor_reverts_OnlyStockRip_for_stranger() public {
        address us = address(0xBEEF);
        vm.deal(us, 1 ether);
        vm.prank(us);
        vm.expectRevert(bytes4(0x06362d0d)); // OnlyStockRip()
        IBuyFor(UNLOCKER).buyFor{value: 0.01 ether}(us, 0);
    }

    /// When the caller is stockRip(), buyFor credits an arbitrary recipient
    /// via msg.value (no ERC20 pull for the ETH leg).
    function test_buyFor_credits_an_arbitrary_recipient_when_caller_is_stockRip() public {
        assertEq(IStockRipView(UNLOCKER).stockRip(), STOCK_RIP, "stockRip mismatch");
        address us = address(0xBEEF);
        uint256 beforeBal = IERC20(TOKEN).balanceOf(us);
        vm.deal(STOCK_RIP, 1 ether);
        vm.prank(STOCK_RIP);
        IBuyFor(UNLOCKER).buyFor{value: 0.01 ether}(us, 0);
        assertGt(
            IERC20(TOKEN).balanceOf(us),
            beforeBal,
            "buyFor did not credit our chosen recipient"
        );
    }

    /// Capture the outer wrapper when RadarSwapperV4 buys this gated pool.
    function test_radar_swapper_buy_outer_wrapper_is_WrappedError() public {
        Hop[] memory hops = new Hop[](1);
        hops[0] = Hop({
            isV4: true,
            tokenIn: address(0),
            tokenOut: TOKEN,
            fee: 0,
            tickSpacing: 60,
            hooks: HOOK,
            v3Pool: address(0)
        });
        bytes memory data = abi.encodeWithSignature(
            "execute((bool,address,address,uint24,int24,address,address)[],uint256,uint256)",
            hops,
            uint256(0.01 ether),
            uint256(1)
        );
        address swapper = address(new RadarSwapperV4(POOL_MANAGER));
        vm.deal(swapper, 1 ether);
        address owner = _owner(swapper);
        vm.prank(owner);
        (bool ok, bytes memory ret) = swapper.call(data);
        assertFalse(ok, "RadarSwapperV4 buy unexpectedly succeeded");
        assertGe(ret.length, 4, "empty revert data");
        bytes4 outer;
        assembly {
            outer := mload(add(ret, 32))
        }
        // bytes4(keccak256("WrappedError(address,bytes4,bytes,bytes)"))
        assertEq(outer, bytes4(0x90bfb865), "outer wrapper selector mismatch");
        // Inner gate must still be scannable in the payload (Task 2 approach).
        assertTrue(_contains(ret, hex"9e63f991"), "missing ExternalBuysDisabled inner");
        assertTrue(_contains(ret, abi.encodePacked(HOOK)), "missing hook address");
    }

    function _owner(address target) internal view returns (address o) {
        (bool ok, bytes memory ret) = target.staticcall(abi.encodeWithSignature("owner()"));
        require(ok && ret.length >= 32, "owner()");
        o = abi.decode(ret, (address));
    }

    function _contains(bytes memory hay, bytes memory needle) internal pure returns (bool) {
        if (needle.length == 0 || hay.length < needle.length) return false;
        for (uint256 i = 0; i <= hay.length - needle.length; i++) {
            bool match_ = true;
            for (uint256 j = 0; j < needle.length; j++) {
                if (hay[i + j] != needle[j]) {
                    match_ = false;
                    break;
                }
            }
            if (match_) return true;
        }
        return false;
    }
}
