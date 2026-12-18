// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {MirrorSwapper, Hop} from "../src/MirrorSwapper.sol";

interface IERC20t {
    function balanceOf(address) external view returns (uint256);
    function approve(address, uint256) external returns (bool);
}

/// Minimal ERC20: `balanceOf` only. No pools, no `curve()`.
contract LonelyToken {
    mapping(address => uint256) public balanceOf;

    function mint(address to, uint256 amt) external {
        balanceOf[to] = amt;
    }
}

/// Unit + fork tests for B4 `executeResolve`. Unit tests need no RPC.
/// Fork tests: `forge test --match-contract MirrorSwapperResolveTest --fork-url "$ALCHEMY_RPC" -vv`
contract MirrorSwapperResolveTest is Test {
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;
    address constant USDG = 0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168;

    address constant MEME_A4B2 = 0xa4b2aBE91b90a67b6Af3F19d9e5e9717B8E30520;
    uint256 constant DB5F_BLOCK = 57633171;

    address constant SPY = 0x117cc2133c37B721F49dE2A7a74833232B3B4C0C;
    uint256 constant SAFEMOON_FORK_BLOCK = 49595778;

    MirrorSwapper s;

    function setUp() public {
        s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
    }

    function test_no_balance() public {
        address[] memory c = new address[](1);
        c[0] = address(0xBEEF);
        vm.expectRevert(MirrorSwapper.NoBalance.selector);
        s.executeResolve(c, address(0), 1);
    }

    function test_no_balance_empty_candidates() public {
        address[] memory c = new address[](0);
        vm.expectRevert(MirrorSwapper.NoBalance.selector);
        s.executeResolve(c, address(0), 1);
    }

    function test_no_route_lonely_token() public {
        LonelyToken tok = new LonelyToken();
        tok.mint(address(s), 1e18);
        address[] memory c = new address[](1);
        c[0] = address(tok);
        vm.expectRevert(MirrorSwapper.NoRoute.selector);
        s.executeResolve(c, address(0), 1);
    }

    function test_non_owner_reverts() public {
        address[] memory c = new address[](1);
        c[0] = address(0xBEEF);
        vm.prank(address(0xBEEF));
        vm.expectRevert(MirrorSwapper.NotOwner.selector);
        s.executeResolve(c, address(0), 1);
    }

    function test_first_held_candidate_wins() public {
        LonelyToken empty = new LonelyToken();
        LonelyToken held = new LonelyToken();
        held.mint(address(s), 1e18);
        address[] memory c = new address[](2);
        c[0] = address(empty);
        c[1] = address(held);
        vm.expectRevert(MirrorSwapper.NoRoute.selector);
        s.executeResolve(c, address(0), 1);
    }

    function test_curve_sell_after_buy() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory buy = new Hop[](1);
        buy[0] = Hop({
            kind: 3,
            tokenIn: address(0),
            tokenOut: MEME_A4B2,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: address(0)
        });
        uint256 got = s.execute(buy, 0.1 ether, 1);
        assertGt(got, 0);
        uint256 before = address(s).balance;
        address[] memory c = new address[](1);
        c[0] = MEME_A4B2;
        (address tok, uint256 out) = s.executeResolve(c, address(0), 1);
        assertEq(tok, MEME_A4B2);
        assertGt(out, 0.09 ether, "curve round trip loses only fees");
        assertEq(address(s).balance - before, out);
        assertEq(IERC20t(MEME_A4B2).balanceOf(address(s)), 0);
    }

    function test_v3_sell_after_spy_deal() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), SAFEMOON_FORK_BLOCK);
        s = new MirrorSwapper(POOL_MANAGER);
        deal(SPY, address(s), 1e18);
        uint256 wethBefore = IERC20t(WETH).balanceOf(address(s));
        address[] memory c = new address[](1);
        c[0] = SPY;
        (address tok, uint256 out) = s.executeResolve(c, address(0), 1);
        assertEq(tok, SPY);
        assertGt(out, 0);
        assertEq(IERC20t(SPY).balanceOf(address(s)), 0);
        assertEq(IERC20t(WETH).balanceOf(address(s)) - wethBefore, out);
    }
}
