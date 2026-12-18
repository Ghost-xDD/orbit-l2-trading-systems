// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {RadarSwapper} from "../src/RadarSwapper.sol";

interface IERC20t { function balanceOf(address) external view returns (uint256); }

contract RadarSwapperTest is Test {
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;
    // MANHOOD (known-clean fixture, see safety sim / STATUS.md)
    address constant POOL = 0x03e6B317F6ea6e4EB96b33eC760F07a8c767e875;
    address constant TOKEN = 0x0381c1050D2c03E26ec59206Af13486AF3A58ec2;
    // CONFIRMED via `cast call <POOL> "token0()(address)"` against the live
    // RPC: token0() returns the MANHOOD token address itself, so WETH is
    // token1 -> weth_is_token0 = false. Already verified; no need to re-derive.
    bool constant WETH_IS_TOKEN0 = false;

    RadarSwapper s;

    function setUp() public {
        s = new RadarSwapper(WETH);
        vm.deal(address(s), 1 ether);
        s.wrap(0.1 ether);
    }

    function test_buy_then_sell_round_trip() public {
        uint256 tokens = s.buy(POOL, TOKEN, WETH_IS_TOKEN0, 0.02 ether, 1);
        assertGt(tokens, 0, "buy returned zero");
        uint256 back = s.sell(POOL, TOKEN, WETH_IS_TOKEN0, tokens, 1);
        assertGt(back, 0, "sell returned zero");
        // Round-trip cost is fees + impact; back should be a large fraction of in.
        assertGt(back, 0.015 ether, "haircut implausibly large");
    }

    function test_buy_reverts_when_min_not_met() public {
        vm.expectRevert(RadarSwapper.Slippage.selector);
        s.buy(POOL, TOKEN, WETH_IS_TOKEN0, 0.02 ether, type(uint256).max);
    }

    function test_only_owner() public {
        vm.prank(address(0xBEEF));
        vm.expectRevert(RadarSwapper.NotOwner.selector);
        s.buy(POOL, TOKEN, WETH_IS_TOKEN0, 0.02 ether, 1);
    }

    function test_callback_rejects_stranger() public {
        vm.prank(address(0xBEEF));
        vm.expectRevert(RadarSwapper.BadCallback.selector);
        s.uniswapV3SwapCallback(1, 0, abi.encode(TOKEN, WETH_IS_TOKEN0));
    }

    function test_sweep_weth() public {
        address to = address(0xCAFE);
        s.sweepWeth(0.01 ether, to);
        assertEq(IERC20t(WETH).balanceOf(to), 0.01 ether);
    }
}
