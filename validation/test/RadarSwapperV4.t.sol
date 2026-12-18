// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {RadarSwapperV4, Hop} from "../src/RadarSwapperV4.sol";

interface IERC20t {
    function balanceOf(address) external view returns (uint256);
}

/// Fork tests against the real, live-verified reference pool from Phase 0
/// (2026-07-26 plan §2, `core/tests/v4_phase0.rs`) — CARCAT/native ETH,
/// `PoolId 0x2c343fdc…cb03`, hook `0x3120…60cc` (13 of the 51 observed V4
/// leader trades route through exactly this pool — plan §1.2/§1.3's most-
/// traded copyable pool). Every field below is taken from that verified
/// `PoolKey`, not re-derived or guessed.
///
/// Run: `forge test --match-contract RadarSwapperV4Test --fork-url "$ALCHEMY_RPC" -vv`
/// (mirrors `docs/superpowers/plans/2026-07-13-memecoin-radar-m3-executor.md`
/// Task 3.1 Step 3's convention for `RadarSwapper.t.sol`.)
contract RadarSwapperV4Test is Test {
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;
    address constant NATIVE = address(0);
    address constant CARCAT = 0xF12d7850FdfaCB3Aef433B96a76774A62353cCCc;
    uint24 constant FEE = 0;
    int24 constant TICK_SPACING = 200;
    address constant HOOKS = 0x31200554eCA1EFf6d130dbeC7975aFA1234b60CC;

    RadarSwapperV4 s;

    function setUp() public {
        s = new RadarSwapperV4(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
    }

    function _buyHop() internal pure returns (Hop[] memory hops) {
        hops = new Hop[](1);
        hops[0] = Hop({
            isV4: true,
            tokenIn: NATIVE,
            tokenOut: CARCAT,
            fee: FEE,
            tickSpacing: TICK_SPACING,
            hooks: HOOKS,
            v3Pool: address(0)
        });
    }

    function _sellHop() internal pure returns (Hop[] memory hops) {
        hops = new Hop[](1);
        hops[0] = Hop({
            isV4: true,
            tokenIn: CARCAT,
            tokenOut: NATIVE,
            fee: FEE,
            tickSpacing: TICK_SPACING,
            hooks: HOOKS,
            v3Pool: address(0)
        });
    }

    function test_buy_then_sell_round_trip_native() public {
        uint256 amountIn = 0.02 ether;
        uint256 nativeBeforeBuy = address(s).balance;
        uint256 tokenBeforeBuy = IERC20t(CARCAT).balanceOf(address(s));

        uint256 tokens = s.execute(_buyHop(), amountIn, 1);
        assertGt(tokens, 0, "buy returned zero");
        assertEq(IERC20t(CARCAT).balanceOf(address(s)), tokens, "swapper doesn't actually hold what it reported");
        // 1. Native float decreases by exactly the buy input (no wrap/sweep).
        assertEq(address(s).balance, nativeBeforeBuy - amountIn, "buy must spend exactly amountIn of native float");
        // 2. Token balance increases on buy by the credited amount.
        assertEq(
            IERC20t(CARCAT).balanceOf(address(s)) - tokenBeforeBuy,
            tokens,
            "buy must credit the reported token amount"
        );

        uint256 tokenBeforeSell = IERC20t(CARCAT).balanceOf(address(s));
        uint256 nativeBeforeSell = address(s).balance;

        uint256 back = s.execute(_sellHop(), tokens, 1);
        assertGt(back, 0, "sell returned zero");
        // 3. Reversed execution decreases token balance by the sold amount.
        assertEq(IERC20t(CARCAT).balanceOf(address(s)), tokenBeforeSell - tokens, "sell must spend exactly tokens in");
        // 4. Native balance increases on sell by the credited proceeds.
        assertEq(address(s).balance - nativeBeforeSell, back, "sell must credit native proceeds to the swapper");
        // Round-trip cost is fees (this pool's hook skims ~0.6% per §1.3)
        // + impact; `back` should still be a large fraction of `in`.
        assertGt(back, 0.015 ether, "haircut implausibly large");
    }

    /// 5. Execution reverts when native float is below `amountIn` — the hot
    /// path must never wrap/unwrap/sweep mid-decision; underfunded float
    /// refuses on-chain the same way the Rust gate refuses pre-nonce.
    function test_buy_reverts_when_native_float_below_amount_in() public {
        vm.deal(address(s), 0.01 ether);
        vm.expectRevert();
        s.execute(_buyHop(), 0.02 ether, 1);
    }

    /// Lifecycle: buy → partial sell → remainder sell. Custody token/native
    /// deltas must agree with execute return values (Task 10 Step 2).
    function test_partial_then_remainder_sell_custody_agrees() public {
        uint256 amountIn = 0.02 ether;
        uint256 tokens = s.execute(_buyHop(), amountIn, 1);
        assertGt(tokens, 0, "buy returned zero");

        uint256 half = tokens / 2;
        uint256 rem = tokens - half;
        assertGt(half, 0, "half must be nonzero");
        assertGt(rem, 0, "remainder must be nonzero");

        uint256 tokenBeforePartial = IERC20t(CARCAT).balanceOf(address(s));
        uint256 nativeBeforePartial = address(s).balance;
        uint256 partialOut = s.execute(_sellHop(), half, 1);
        assertGt(partialOut, 0, "partial sell returned zero");
        assertEq(
            IERC20t(CARCAT).balanceOf(address(s)),
            tokenBeforePartial - half,
            "partial sell must debit exactly half"
        );
        assertEq(
            address(s).balance - nativeBeforePartial,
            partialOut,
            "partial sell must credit reported native"
        );

        uint256 tokenBeforeRem = IERC20t(CARCAT).balanceOf(address(s));
        uint256 nativeBeforeRem = address(s).balance;
        uint256 remOut = s.execute(_sellHop(), rem, 1);
        assertGt(remOut, 0, "remainder sell returned zero");
        assertEq(IERC20t(CARCAT).balanceOf(address(s)), 0, "full exit must clear token custody");
        assertEq(tokenBeforeRem, rem, "remainder size must match leftover custody");
        assertEq(
            address(s).balance - nativeBeforeRem,
            remOut,
            "remainder sell must credit reported native"
        );
    }

    /// Fault: malformed/wrong pool key (bad hook) must revert — mirrors the
    /// Rust path treating hook revert as a receipt-class failure (Task 10).
    function test_buy_reverts_on_wrong_hook() public {
        Hop[] memory hops = new Hop[](1);
        hops[0] = Hop({
            isV4: true,
            tokenIn: NATIVE,
            tokenOut: CARCAT,
            fee: FEE,
            tickSpacing: TICK_SPACING,
            hooks: address(0xBEEF),
            v3Pool: address(0)
        });
        vm.expectRevert();
        s.execute(hops, 0.02 ether, 1);
    }

    function test_buy_reverts_when_min_not_met() public {
        vm.expectRevert(RadarSwapperV4.Slippage.selector);
        s.execute(_buyHop(), 0.02 ether, type(uint256).max);
    }

    function test_only_owner() public {
        vm.prank(address(0xBEEF));
        vm.expectRevert(RadarSwapperV4.NotOwner.selector);
        s.execute(_buyHop(), 0.02 ether, 1);
    }

    function test_empty_path_reverts() public {
        Hop[] memory empty = new Hop[](0);
        vm.expectRevert(RadarSwapperV4.EmptyPath.selector);
        s.execute(empty, 0.02 ether, 1);
    }

    function test_unlock_callback_rejects_stranger() public {
        vm.expectRevert(RadarSwapperV4.BadCallback.selector);
        s.unlockCallback(abi.encode(_buyHop(), uint256(1), uint256(0)));
    }

    function test_v3_callback_rejects_stranger() public {
        vm.prank(address(0xBEEF));
        vm.expectRevert(RadarSwapperV4.BadCallback.selector);
        s.uniswapV3SwapCallback(1, 0, abi.encode(NATIVE, CARCAT));
    }

    function test_sweep_eth() public {
        address payable to = payable(address(0xCAFE));
        s.sweepEth(0.1 ether, to);
        assertEq(to.balance, 0.1 ether);
    }

    // ------------------------------------------------------------------
    // Mixed V4->V3 chain, against the exact real pools from a live leader
    // trade (tx 0x04836c07…e7ec6, plan §1.1: 30 of 51 observed V4-tagged
    // trades mix venues like this). Exercises the one boundary case that
    // isn't covered by the pure-V4 round trip above: a V4 leg's output
    // must be `take()`n into a real balance before the V3 leg's callback
    // can pull from it.
    // ------------------------------------------------------------------
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;
    address constant MID_TOKEN = 0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168;
    address constant END_TOKEN = 0xa30FA36Db767ad9eD3f7a60fC79526fB4d56D344;
    address constant MID_V3_POOL = 0x6ED11C7DfD8e2ca5620eed29a7B9b53AE90dD0D2;

    function test_mixed_v4_then_v3_chain() public {
        vm.deal(address(s), 0);
        deal(WETH, address(s), 0.1 ether);

        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({
            isV4: true,
            tokenIn: WETH,
            tokenOut: MID_TOKEN,
            fee: 200,
            tickSpacing: 4,
            hooks: address(0),
            v3Pool: address(0)
        });
        hops[1] = Hop({
            isV4: false,
            tokenIn: MID_TOKEN,
            tokenOut: END_TOKEN,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            v3Pool: MID_V3_POOL
        });

        uint256 out = s.execute(hops, 0.1 ether, 1);
        assertGt(out, 0, "mixed chain returned zero");
        assertEq(IERC20t(END_TOKEN).balanceOf(address(s)), out, "swapper doesn't actually hold what it reported");
        // Confirms the V4 leg's output was fully consumed by the V3 leg
        // (`take()`n then spent), not left stranded as an intermediate
        // balance.
        assertEq(IERC20t(MID_TOKEN).balanceOf(address(s)), 0, "intermediate token stranded mid-chain");
    }
}
