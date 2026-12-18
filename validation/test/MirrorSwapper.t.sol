// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {MirrorSwapper, Hop} from "../src/MirrorSwapper.sol";

interface IERC20t {
    function balanceOf(address) external view returns (uint256);
    function approve(address, uint256) external returns (bool);
}

/// Fork tests for MirrorSwapper: WETH/native unwrap (x17z), mixed V4→V3
/// regression, constant-product hops, BrokenPath, and SAFEMOON / CP
/// better-fill vs the leader receipt.
///
/// Addresses are frozen from:
/// - `mirror/testdata/e492_x17z.bin` (hop-0 payer = USDG/WETH V3; hop-1 V4 key)
/// - tx 0x4e74903a9d5e8b0ab62ed9f7907dee1bd72c4b453cec28acb2a51510ad734b7a
///   (payers and token path for V3→CP→CP)
/// - tx 0x022519d4f6b1184437808236043ee8eae111f7a8dc62966da9e6735d87d543b2
///   (GMGN SAFEMOON: WETH→SPY V3 then SPY→SAFEMOON V4)
///
/// Run: `forge test --match-contract MirrorSwapperTest --fork-url "$ALCHEMY_RPC" -vv`
contract MirrorSwapperTest is Test {
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;
    address constant USDG = 0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168;

    // e492_x17z.bin hop-0 payer (USDG/WETH V3) and hop-1 V4 native pool.
    address constant USDG_WETH_V3 = 0x69BfaF19C9f377BB306a89aEd9F6B07e2c1a8d9a;
    address constant X17Z = 0xf1C66C8d49744067333dBf2Ca2ad01aa92b12777;
    uint24 constant X17Z_FEE = 0;
    int24 constant X17Z_TICK = 200;
    address constant X17Z_HOOKS = 0xE5e702641Ea86F4ae6cC3cDaeD2B886f976Be044;

    // tx 0x4e74903a…4b7a: VIRTUAL dump prefix 0xc6911796…
    address constant VIRTUAL = 0xc6911796042b15d7Fa4F6CDe69e245DdCd3d9c31;
    address constant MEME = 0xc31d45f8A4F319553bB019fD042dfE375bd7d243;
    address constant WETH_VIRTUAL_V2 = 0xd95e8e2Cd04c207625C6F23c974d365a5F3A91D3;
    address constant VIRTUAL_MEME_V2 = 0xDc9B3a75CcBCD07bd4CF0121EB2C8AB9c337cF1a;

    // Mixed V4→V3 regression — same live pools as RadarSwapperV4.t.sol.
    address constant MID_TOKEN = 0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168;
    address constant END_TOKEN = 0xa30FA36Db767ad9eD3f7a60fC79526fB4d56D344;
    address constant MID_V3_POOL = 0x6ED11C7DfD8e2ca5620eed29a7B9b53AE90dD0D2;

    // tx 0x022519d4f6b1184437808236043ee8eae111f7a8dc62966da9e6735d87d543b2
    // (block 49595779). FORK_BLOCK is the parent, before the leader's impact.
    address constant SPY = 0x117cc2133c37B721F49dE2A7a74833232B3B4C0C;
    address constant SAFEMOON = 0xc389aFBfFf03a13544d4f3f1cf190b7815f81E18;
    address constant V3_POOL = 0xDDCBBa3666f578E3F09516f21Ff85BFee859AB5e;
    address constant HOOKS = 0x4e3468951D49f2EEa976eD0D6e75fFCb44a9a544;
    uint24 constant FEE0 = 500;
    int24 constant TICK0 = 10;
    uint24 constant FEE1 = 0x800000;
    int24 constant TICK1 = 8;
    uint256 constant AMOUNT_IN = 0.075 ether;
    uint256 constant SAFEMOON_FORK_BLOCK = 49595778;
    // SAFEMOON transferred to the leader in the receipt.
    uint256 constant LEADER_OUT = 7466217409180738460401290;

    // Same CP tx as Task 1; FORK_BLOCK is the parent of block 48082422.
    uint256 constant CP_FORK_BLOCK = 48082421;
    // MEME transferred to the leader in the receipt.
    uint256 constant CP_LEADER_OUT = 120903554627688431744276;

    // UR tape (spec 2026-09-05), tx 0xea395246…fa5d block 48800992: native-keyed V4 buy.
    address constant UR_NATIVE_MEME = 0xb9972CA7188e511174947E3936a5315ac7073277;
    uint24 constant UR_NATIVE_FEE = 2500;
    int24 constant UR_NATIVE_TICK = 25;
    uint256 constant UR_NATIVE_FORK_BLOCK = 48800991;

    // UR tape, tx 0x879fb8dc…95e6 block 48677807: WETH→USDG (V3, fee 100) → USDG→meme (V4).
    address constant UR_CHAIN_MEME = 0x020bfC650A365f8BB26819deAAbF3E21291018b4;
    address constant WETH_USDG_V3_100 = 0x52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca;
    uint24 constant UR_CHAIN_FEE = 2690;
    int24 constant UR_CHAIN_TICK = 54;
    uint256 constant UR_CHAIN_FORK_BLOCK = 48677806;

    MirrorSwapper s;

    function setUp() public {
        s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
    }

    function test_unwrap_usdg_weth_then_native_meme() public {
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(USDG, address(swapper), 100_000_000); // 100 USDG (6 decimals)
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({
            kind: 1,
            tokenIn: USDG,
            tokenOut: WETH,
            fee: 500,
            tickSpacing: 0,
            hooks: address(0),
            pool: USDG_WETH_V3
        });
        hops[1] = Hop({
            kind: 2,
            tokenIn: address(0),
            tokenOut: X17Z,
            fee: X17Z_FEE,
            tickSpacing: X17Z_TICK,
            hooks: X17Z_HOOKS,
            pool: address(0)
        });
        uint256 out = swapper.execute(hops, 100_000_000, 1);
        assertGt(out, 0);
        assertEq(IERC20t(X17Z).balanceOf(address(swapper)), out);
        assertEq(IERC20t(X17Z).balanceOf(address(this)), 0);
        assertEq(IERC20t(WETH).balanceOf(address(swapper)), 0);
        assertEq(IERC20t(USDG).balanceOf(address(swapper)), 0);
    }

    function test_still_reverts_on_unrelated_broken_path() public {
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), 0.01 ether);
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({
            kind: 2,
            tokenIn: WETH,
            tokenOut: USDG,
            fee: 200,
            tickSpacing: 4,
            hooks: address(0),
            pool: address(0)
        });
        hops[1] = Hop({
            kind: 2,
            tokenIn: address(0xBEEF),
            tokenOut: address(0xCAFE),
            fee: 0,
            tickSpacing: 200,
            hooks: address(0),
            pool: address(0)
        });
        vm.expectRevert(MirrorSwapper.BrokenPath.selector);
        swapper.execute(hops, 0.01 ether, 1);
    }

    function test_cp_v3_then_two_v2_hops() public {
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(USDG, address(swapper), 200_000_000);
        Hop[] memory hops = new Hop[](3);
        hops[0] = Hop({
            kind: 1,
            tokenIn: USDG,
            tokenOut: WETH,
            fee: 500,
            tickSpacing: 0,
            hooks: address(0),
            pool: USDG_WETH_V3
        });
        hops[1] = Hop({
            kind: 0,
            tokenIn: WETH,
            tokenOut: VIRTUAL,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: WETH_VIRTUAL_V2
        });
        hops[2] = Hop({
            kind: 0,
            tokenIn: VIRTUAL,
            tokenOut: MEME,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: VIRTUAL_MEME_V2
        });
        uint256 out = swapper.execute(hops, 200_000_000, 1);
        assertGt(out, 0);
        assertEq(IERC20t(MEME).balanceOf(address(swapper)), out);
        assertEq(IERC20t(MEME).balanceOf(address(this)), 0);
        assertEq(IERC20t(WETH).balanceOf(address(swapper)), 0);
        assertEq(IERC20t(USDG).balanceOf(address(swapper)), 0);
    }

    function test_mixed_v4_then_v3_chain() public {
        vm.deal(address(s), 0);
        deal(WETH, address(s), 0.1 ether);

        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({
            kind: 2,
            tokenIn: WETH,
            tokenOut: MID_TOKEN,
            fee: 200,
            tickSpacing: 4,
            hooks: address(0),
            pool: address(0)
        });
        hops[1] = Hop({
            kind: 1,
            tokenIn: MID_TOKEN,
            tokenOut: END_TOKEN,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: MID_V3_POOL
        });

        uint256 out = s.execute(hops, 0.1 ether, 1);
        assertGt(out, 0, "mixed chain returned zero");
        assertEq(IERC20t(END_TOKEN).balanceOf(address(s)), out, "swapper holds the reported fill");
        assertEq(IERC20t(END_TOKEN).balanceOf(address(this)), 0, "owner does not take the meme");
        assertEq(IERC20t(MID_TOKEN).balanceOf(address(s)), 0, "intermediate token stranded mid-chain");
    }

    function test_safemoon_weth_float_beats_leader_gmgn_fill() public {
        vm.rollFork(SAFEMOON_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), AMOUNT_IN);
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({
            kind: 1,
            tokenIn: WETH,
            tokenOut: SPY,
            fee: FEE0,
            tickSpacing: TICK0,
            hooks: address(0),
            pool: V3_POOL
        });
        hops[1] = Hop({
            kind: 2,
            tokenIn: SPY,
            tokenOut: SAFEMOON,
            fee: FEE1,
            tickSpacing: TICK1,
            hooks: HOOKS,
            pool: address(0)
        });
        uint256 out = swapper.execute(hops, AMOUNT_IN, 1);
        assertGt(out, LEADER_OUT, "copy must beat GMGN-skimmed leader fill");
        assertEq(IERC20t(SAFEMOON).balanceOf(address(swapper)), out);
        assertEq(IERC20t(SAFEMOON).balanceOf(address(this)), 0);
        assertEq(IERC20t(WETH).balanceOf(address(swapper)), 0);
    }

    /// Inverted on 2026-09-05: a native float now funds a WETH hop 0 (spec §3.2).
    function test_native_float_bridges_weth_hop0() public {
        vm.rollFork(SAFEMOON_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(swapper), AMOUNT_IN);
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({kind: 1, tokenIn: WETH, tokenOut: SPY, fee: FEE0, tickSpacing: TICK0, hooks: address(0), pool: V3_POOL});
        hops[1] = Hop({kind: 2, tokenIn: SPY, tokenOut: SAFEMOON, fee: FEE1, tickSpacing: TICK1, hooks: HOOKS, pool: address(0)});
        uint256 out = swapper.execute(hops, AMOUNT_IN, 1);
        assertGt(out, 0);
        assertEq(address(swapper).balance, 0, "ETH was wrapped to cover hop 0");
        assertEq(IERC20t(WETH).balanceOf(address(swapper)), 0, "no WETH left over");
        assertEq(IERC20t(SAFEMOON).balanceOf(address(swapper)), out);
        assertEq(IERC20t(SAFEMOON).balanceOf(address(this)), 0);
    }

    function test_weth_float_bridges_native_hop0() public {
        vm.rollFork(UR_NATIVE_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), 0.1 ether);
        Hop[] memory hops = new Hop[](1);
        hops[0] = Hop({kind: 2, tokenIn: address(0), tokenOut: UR_NATIVE_MEME, fee: UR_NATIVE_FEE, tickSpacing: UR_NATIVE_TICK, hooks: address(0), pool: address(0)});
        uint256 out = swapper.execute(hops, 0.1 ether, 1);
        assertGt(out, 0);
        assertEq(IERC20t(WETH).balanceOf(address(swapper)), 0, "WETH was unwrapped to cover hop 0");
        assertEq(IERC20t(UR_NATIVE_MEME).balanceOf(address(swapper)), out);
        assertEq(IERC20t(UR_NATIVE_MEME).balanceOf(address(this)), 0);
    }

    function test_weth_float_bridges_only_the_shortfall() public {
        vm.rollFork(UR_NATIVE_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(swapper), 0.04 ether);
        deal(WETH, address(swapper), 0.1 ether);
        Hop[] memory hops = new Hop[](1);
        hops[0] = Hop({kind: 2, tokenIn: address(0), tokenOut: UR_NATIVE_MEME, fee: UR_NATIVE_FEE, tickSpacing: UR_NATIVE_TICK, hooks: address(0), pool: address(0)});
        swapper.execute(hops, 0.1 ether, 1);
        assertEq(IERC20t(WETH).balanceOf(address(swapper)), 0.04 ether, "only 0.06 unwrapped");
        assertEq(address(swapper).balance, 0);
    }

    function test_v3_v4_chain_from_ur_tape() public {
        vm.rollFork(UR_CHAIN_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), 0.6 ether);
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({kind: 1, tokenIn: WETH, tokenOut: USDG, fee: 100, tickSpacing: 0, hooks: address(0), pool: WETH_USDG_V3_100});
        hops[1] = Hop({kind: 2, tokenIn: USDG, tokenOut: UR_CHAIN_MEME, fee: UR_CHAIN_FEE, tickSpacing: UR_CHAIN_TICK, hooks: address(0), pool: address(0)});
        uint256 out = swapper.execute(hops, 0.6 ether, 1);
        assertGt(out, 0);
        assertEq(IERC20t(USDG).balanceOf(address(swapper)), 0, "intermediate USDG stranded");
        assertEq(IERC20t(UR_CHAIN_MEME).balanceOf(address(swapper)), out);
        assertEq(IERC20t(UR_CHAIN_MEME).balanceOf(address(this)), 0);
    }

    function test_hooked_v4_pool_min_out_reverts_on_balance_delta() public {
        vm.rollFork(SAFEMOON_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), AMOUNT_IN);
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({kind: 1, tokenIn: WETH, tokenOut: SPY, fee: FEE0, tickSpacing: TICK0, hooks: address(0), pool: V3_POOL});
        hops[1] = Hop({kind: 2, tokenIn: SPY, tokenOut: SAFEMOON, fee: FEE1, tickSpacing: TICK1, hooks: HOOKS, pool: address(0)});
        vm.expectRevert(MirrorSwapper.Slippage.selector);
        swapper.execute(hops, AMOUNT_IN, type(uint256).max);
    }

    function test_cp_chain_beats_leader_aggregator_fill() public {
        // same hops as Task 1 test_cp_v3_then_two_v2_hops; AMOUNT_IN = 200e6 USDG
        // LEADER_OUT = meme transferred to the leader in tx 0x4e74903a…4b7a
        vm.rollFork(CP_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(USDG, address(swapper), 200_000_000);
        Hop[] memory hops = new Hop[](3);
        hops[0] = Hop({
            kind: 1,
            tokenIn: USDG,
            tokenOut: WETH,
            fee: 500,
            tickSpacing: 0,
            hooks: address(0),
            pool: USDG_WETH_V3
        });
        hops[1] = Hop({
            kind: 0,
            tokenIn: WETH,
            tokenOut: VIRTUAL,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: WETH_VIRTUAL_V2
        });
        hops[2] = Hop({
            kind: 0,
            tokenIn: VIRTUAL,
            tokenOut: MEME,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: VIRTUAL_MEME_V2
        });
        uint256 out = swapper.execute(hops, 200_000_000, 1);
        assertGt(out, CP_LEADER_OUT, "copy must beat aggregator path");
        assertEq(IERC20t(MEME).balanceOf(address(swapper)), out);
        assertEq(IERC20t(MEME).balanceOf(address(this)), 0);
    }

    /// Packed sell is signed before the buy fills. `type(uint256).max` on a
    /// non-funding hop 0 must spend the swapper's full meme balance.
    function test_max_meme_amount_spends_full_balance() public {
        vm.rollFork(UR_NATIVE_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), 0.1 ether);
        Hop[] memory buy = new Hop[](1);
        buy[0] = Hop({
            kind: 2,
            tokenIn: address(0),
            tokenOut: UR_NATIVE_MEME,
            fee: UR_NATIVE_FEE,
            tickSpacing: UR_NATIVE_TICK,
            hooks: address(0),
            pool: address(0)
        });
        uint256 tokens = swapper.execute(buy, 0.1 ether, 1);
        assertGt(tokens, 0);
        Hop[] memory sell = new Hop[](1);
        sell[0] = Hop({
            kind: 2,
            tokenIn: UR_NATIVE_MEME,
            tokenOut: address(0),
            fee: UR_NATIVE_FEE,
            tickSpacing: UR_NATIVE_TICK,
            hooks: address(0),
            pool: address(0)
        });
        uint256 ethOut = swapper.execute(sell, type(uint256).max, 1);
        assertGt(ethOut, 0);
        assertEq(IERC20t(UR_NATIVE_MEME).balanceOf(address(swapper)), 0, "full bag sold");
        assertEq(IERC20t(UR_NATIVE_MEME).balanceOf(address(this)), 0, "owner bag sold");
    }

    function test_max_on_empty_meme_reverts_zero_amount() public {
        vm.rollFork(UR_NATIVE_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        Hop[] memory sell = new Hop[](1);
        sell[0] = Hop({
            kind: 2,
            tokenIn: UR_NATIVE_MEME,
            tokenOut: address(0),
            fee: UR_NATIVE_FEE,
            tickSpacing: UR_NATIVE_TICK,
            hooks: address(0),
            pool: address(0)
        });
        vm.expectRevert(MirrorSwapper.ZeroAmount.selector);
        swapper.execute(sell, type(uint256).max, 1);
    }

    /// A MAX amount on WETH hop 0 must not resolve to the float and dump it.
    function test_max_on_weth_does_not_dump_float() public {
        vm.rollFork(SAFEMOON_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), 1 ether);
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({kind: 1, tokenIn: WETH, tokenOut: SPY, fee: FEE0, tickSpacing: TICK0, hooks: address(0), pool: V3_POOL});
        hops[1] = Hop({kind: 2, tokenIn: SPY, tokenOut: SAFEMOON, fee: FEE1, tickSpacing: TICK1, hooks: HOOKS, pool: address(0)});
        vm.expectRevert();
        swapper.execute(hops, type(uint256).max, 1);
        assertEq(IERC20t(WETH).balanceOf(address(swapper)), 1 ether, "WETH float must stay");
    }

    /// Timer / proportion exits pass a real token amount. That must still
    /// be exact — MAX resolution is only for `type(uint256).max`.
    function test_exact_meme_amount_leaves_remainder() public {
        vm.rollFork(UR_NATIVE_FORK_BLOCK);
        MirrorSwapper swapper = new MirrorSwapper(POOL_MANAGER);
        deal(WETH, address(swapper), 0.1 ether);
        Hop[] memory buy = new Hop[](1);
        buy[0] = Hop({
            kind: 2,
            tokenIn: address(0),
            tokenOut: UR_NATIVE_MEME,
            fee: UR_NATIVE_FEE,
            tickSpacing: UR_NATIVE_TICK,
            hooks: address(0),
            pool: address(0)
        });
        uint256 tokens = swapper.execute(buy, 0.1 ether, 1);
        uint256 half = tokens / 2;
        Hop[] memory sell = new Hop[](1);
        sell[0] = Hop({
            kind: 2,
            tokenIn: UR_NATIVE_MEME,
            tokenOut: address(0),
            fee: UR_NATIVE_FEE,
            tickSpacing: UR_NATIVE_TICK,
            hooks: address(0),
            pool: address(0)
        });
        swapper.execute(sell, half, 1);
        assertEq(IERC20t(UR_NATIVE_MEME).balanceOf(address(swapper)), tokens - half);
        assertEq(IERC20t(UR_NATIVE_MEME).balanceOf(address(this)), 0);
    }
}
