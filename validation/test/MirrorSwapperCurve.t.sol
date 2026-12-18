// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {MirrorSwapper, Hop} from "../src/MirrorSwapper.sol";

interface IERC20t {
    function balanceOf(address) external view returns (uint256);
    function transfer(address, uint256) external returns (bool);
    function approve(address, uint256) external returns (bool);
    function allowance(address owner, address spender) external view returns (uint256);
}

interface IPonsCurveT {
    function graduated() external view returns (bool);
}

interface IPonsTokenT {
    function curve() external view returns (address);
}

/// Run: forge test --match-contract MirrorSwapperCurveTest --fork-url "$ALCHEMY_RPC" -vv
/// Blocks come from mirror/testdata/receipts/2fd1.jsonl (field `block`), minus one.
contract MirrorSwapperCurveTest is Test {
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;
    address constant USDG = 0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168;

    // tx 0xdb5f6bcf408da7c3fa198571013a2447801f0f6d07e0d530c547f6f47e317bc3 (block 57633172):
    // native → curve; the curve's inner buy(495000000000000000, 0, leader) returned
    // 0x1b5fa98a3b8e1d4fe88d82 MEME_A4B2 (router kept 0.005 ETH as its fee).
    address constant MEME_A4B2 = 0xa4b2aBE91b90a67b6Af3F19d9e5e9717B8E30520;
    address constant CURVE_A4B2 = 0x8D4548b7098655131205107c2caaa57AD9dC1E4b;
    uint256 constant DB5F_BLOCK = 57633171; // parent of the leader's block
    uint256 constant DB5F_LEADER_OUT = 0x1b5fa98a3b8e1d4fe88d82;

    // tx 0xe2a4bcdfea05013345f528885f2da557f15bbac91d108e7980faa527af827a62 (block 57803392):
    // native → WETH → USDG (V3 fee 100) → D5F3 (V3 fee 500) → MEME_ADB0 via curve 0xc3feb226… (pairToken == D5F3)
    uint256 constant E2A4_BLOCK = 57803391;
    address constant D5F3 = 0xD5f3879160bc7c32ebb4dC785F8a4F505888de68;
    address constant MEME_ADB0 = 0xADB00D7314C909769C66F92E769BB997d44F687a;
    address constant WETH_USDG_V3_100 = 0x52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca;
    address constant USDG_D5F3_V3 = 0xD60A5d14dB690B7Afad71F76B108071D7175597d;
    uint24 constant USDG_D5F3_FEE = 500;
    // All literals above are EIP-55 checksummed (`cast to-check-sum-address`); solc rejects anything else.

    function _curveHop(address tokenIn, address tokenOut) internal pure returns (Hop memory) {
        return Hop({
            kind: 3,
            tokenIn: tokenIn,
            tokenOut: tokenOut,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: address(0)
        });
    }

    function test_native_curve_buy_matches_leader_fill_at_same_block() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        assertFalse(IPonsCurveT(CURVE_A4B2).graduated(), "fixture block must be pre-graduation");
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory hops = new Hop[](1);
        hops[0] = _curveHop(address(0), MEME_A4B2);
        uint256 out = s.execute(hops, 0.495 ether, 1);
        assertEq(out, DB5F_LEADER_OUT, "same block, same size, same curve => same fill");
        assertEq(IERC20t(MEME_A4B2).balanceOf(address(s)), out);
        assertEq(IERC20t(MEME_A4B2).balanceOf(address(this)), 0);
    }

    // 3a13 x39 tx 0x1255e707aba2bb51aa8a614ec3821069d9aead72bafda2e7c21aacaa5535567d (block 58010130):
    // calldata hop says WETH → MEME_88B2 via inner 0x7ed5…, msg.value 0.05 ETH; the router
    // unwrapped and called curve.buy{value: 0.0495 ether}(0.0495 ether, 0, router) →
    // 0x4a1aeb8a14478c41071e0 MEME_88B2. pairToken() == address(0). This is the shape the
    // Rust `as_native` rule (Task 21) produces: kind 3, tokenIn address(0).
    address constant MEME_88B2 = 0x88B21688A8Bfe71Fbcb3ea62fD96dc1F94C25e81;
    address constant CURVE_88B2 = 0x8e84d548D684839F6eB9CbB6f5f55998F0294062;
    uint256 constant X39_1255_BLOCK = 58010129; // parent of the leader's block
    uint256 constant X39_1255_LEADER_OUT = 0x4a1aeb8a14478c41071e0;

    function test_x39_3a13_native_curve_buy_matches_leader_fill() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), X39_1255_BLOCK);
        assertFalse(IPonsCurveT(CURVE_88B2).graduated(), "fixture block must be pre-graduation");
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory hops = new Hop[](1);
        hops[0] = _curveHop(address(0), MEME_88B2);
        uint256 out = s.execute(hops, 0.0495 ether, 1);
        assertEq(out, X39_1255_LEADER_OUT, "same block, same net size, same curve => same fill");
        // The WETH-quoted form the x39 calldata literally describes must be refused, not guessed:
        Hop[] memory wethHops = new Hop[](1);
        wethHops[0] = _curveHop(WETH, MEME_88B2);
        vm.expectRevert(MirrorSwapper.NotPonsCurve.selector);
        s.execute(wethHops, 0.01 ether, 1);
    }

    function test_curve_sell_returns_native() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory buy = new Hop[](1);
        buy[0] = _curveHop(address(0), MEME_A4B2);
        uint256 got = s.execute(buy, 0.1 ether, 1);
        Hop[] memory sell = new Hop[](1);
        sell[0] = _curveHop(MEME_A4B2, address(0));
        uint256 before = address(s).balance;
        uint256 back = s.execute(sell, got, 1);
        assertGt(back, 0.09 ether, "curve round trip loses only fees");
        assertEq(address(s).balance - before, back);
        assertEq(IERC20t(MEME_A4B2).balanceOf(address(s)), 0);
        assertEq(IERC20t(MEME_A4B2).balanceOf(address(this)), 0);
    }

    /// Sidecar mark (mirror/src/mark.rs): an `eth_call` of our own sell calldata from
    /// the owner is the mark. `execute` returns one word (amountOut); `executeResolve`
    /// returns `(token, amountOut)` — the Rust reader takes word 0 / word 1. The
    /// quote must equal what the dump realises at the same state.
    function test_sidecar_quote_layouts_match_realised_dump() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory buy = new Hop[](1);
        buy[0] = _curveHop(address(0), MEME_A4B2);
        uint256 bag = s.execute(buy, 0.1 ether, 1);
        Hop[] memory sell = new Hop[](1);
        sell[0] = _curveHop(MEME_A4B2, address(0));

        // Venue path: raw return of `execute` is exactly one word.
        (bool ok, bytes memory ret) = address(s).call(abi.encodeCall(s.execute, (sell, bag, 0)));
        assertTrue(ok, "venue quote must not revert");
        assertEq(ret.length, 32, "execute returns one word");
        uint256 venueQuote = abi.decode(ret, (uint256));
        assertGt(venueQuote, 0);
        // that call was real, not static (an RPC eth_call discards state; a test call
        // does not): the bag is gone, so buy it back at the round-tripped curve state.
        assertEq(IERC20t(MEME_A4B2).balanceOf(address(s)), 0, "call landed");
        bag = s.execute(buy, 0.1 ether, 1);

        // Resolve path: raw return is (address token, uint256 amountOut) — word 1 is the mark.
        uint256 snap = vm.snapshotState();
        address[] memory cands = new address[](1);
        cands[0] = MEME_A4B2;
        (ok, ret) = address(s).call(
            abi.encodeWithSignature(
                "executeResolve(address[],address,uint256,uint256)",
                cands,
                address(0),
                type(uint256).max,
                uint256(0)
            )
        );
        assertTrue(ok, "resolve quote must not revert on a live curve");
        assertEq(ret.length, 64, "executeResolve returns two words");
        (address tok, uint256 resolveQuote) = abi.decode(ret, (address, uint256));
        assertEq(tok, MEME_A4B2);
        vm.revertToState(snap);

        // Realised dump at the same state equals both quotes.
        uint256 before = address(s).balance;
        uint256 realised = s.execute(sell, bag, 1);
        assertEq(address(s).balance - before, realised);
        assertEq(realised, resolveQuote, "resolve quote == realised dump");
        // The first (venue) quote sold a bag bought at the same curve state, so it is
        // the same number modulo the identical re-buy.
        assertEq(realised, venueQuote, "venue quote == realised dump");
    }

    // Graduated Pons v2 pool: Uni v4, keyed (native, token, fee 0, tick 200, V2MemeHook).
    // 3a13 x39 buy 0x322ccb03… (block 57727666) on MEME_DEE5; `oracle.rs` pins that hop's
    // PoolId to the receipt's `PoolManager.Swap` topic1. This is the route
    // `pons::pool_route` hands a curve bag once its curve graduated.
    address constant MEME_DEE5 = 0xdEe52F2ab639b6942B0d0F0565400b93b7a0fbe5;
    address constant MEME_HOOK = 0xE5e702641Ea86F4ae6cC3cDaeD2B886f976Be044;
    uint256 constant DEE5_BLOCK = 57727666;

    function _poolHop(address tokenIn, address tokenOut, int24 tick) internal pure returns (Hop memory) {
        return Hop({
            kind: 2,
            tokenIn: tokenIn,
            tokenOut: tokenOut,
            fee: 0,
            tickSpacing: tick,
            hooks: MEME_HOOK,
            pool: address(0)
        });
    }

    function test_graduated_pons_bag_sells_on_hooked_v4_pool_from_swapper() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DEE5_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory buy = new Hop[](1);
        buy[0] = _poolHop(address(0), MEME_DEE5, 200);
        uint256 bag = s.execute(buy, 0.01 ether, 1);
        assertGt(bag, 0, "buy on the graduated pool");
        assertEq(IERC20t(MEME_DEE5).balanceOf(address(s)), bag);

        // Sidecar mark: eth_call of the sell is one word, and equals the realised dump.
        Hop[] memory sell = new Hop[](1);
        sell[0] = _poolHop(MEME_DEE5, address(0), 200);
        uint256 snap = vm.snapshotState();
        (bool ok, bytes memory ret) = address(s).call(abi.encodeCall(s.execute, (sell, bag, 0)));
        assertTrue(ok, "pool quote must not revert");
        assertEq(ret.length, 32);
        uint256 quote = abi.decode(ret, (uint256));
        vm.revertToState(snap);

        uint256 before = address(s).balance;
        uint256 realised = s.execute(sell, bag, 1);
        assertEq(realised, quote, "quote == realised");
        assertEq(address(s).balance - before, realised, "native lands in the swapper");
        assertGt(realised, 0.008 ether, "hooked pool round trip loses fees only");
        assertEq(IERC20t(MEME_DEE5).balanceOf(address(s)), 0);
    }

    function test_wrong_pool_tick_reverts_it_cannot_mis_sell() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DEE5_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory buy = new Hop[](1);
        buy[0] = _poolHop(address(0), MEME_DEE5, 200);
        uint256 bag = s.execute(buy, 0.01 ether, 1);
        Hop[] memory sell = new Hop[](1);
        sell[0] = _poolHop(MEME_DEE5, address(0), 60);
        (bool ok,) = address(s).call(abi.encodeCall(s.execute, (sell, bag, 0)));
        assertFalse(ok, "tick 60 is not this pool: the quote reverts, the sidecar tries the next");
        // The kind-3 curve sell is dead after graduation, which is what sends the
        // sidecar to the pool candidates in the first place.
        sell[0] = _curveHop(MEME_DEE5, address(0));
        (ok,) = address(s).call(abi.encodeCall(s.execute, (sell, bag, 0)));
        assertFalse(ok, "curve sell reverts once graduated");
    }

    function _e2a4Hops() internal pure returns (Hop[] memory hops) {
        hops = new Hop[](3);
        hops[0] = Hop({
            kind: 1,
            tokenIn: WETH,
            tokenOut: USDG,
            fee: 100,
            tickSpacing: 0,
            hooks: address(0),
            pool: WETH_USDG_V3_100
        });
        hops[1] = Hop({
            kind: 1,
            tokenIn: USDG,
            tokenOut: D5F3,
            fee: USDG_D5F3_FEE,
            tickSpacing: 0,
            hooks: address(0),
            pool: USDG_D5F3_V3
        });
        hops[2] = _curveHop(D5F3, MEME_ADB0);
    }

    function test_live_revert_route_v3_v3_then_erc20_quote_curve() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), E2A4_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        uint256 out = s.execute(_e2a4Hops(), 0.05 ether, 1);
        assertGt(out, 0);
        assertEq(IERC20t(MEME_ADB0).balanceOf(address(s)), out);
        assertEq(IERC20t(MEME_ADB0).balanceOf(address(this)), 0);
        assertEq(IERC20t(D5F3).balanceOf(address(s)), 0, "ERC20 quote fully spent");
        address curve = IPonsTokenT(MEME_ADB0).curve();
        assertEq(IERC20t(D5F3).allowance(address(s), curve), 0, "quote approval reset after buy");
    }

    function test_erc20_quote_curve_sell_returns_quote() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), E2A4_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        uint256 got = s.execute(_e2a4Hops(), 0.05 ether, 1);
        Hop[] memory sell = new Hop[](1);
        sell[0] = _curveHop(MEME_ADB0, D5F3);
        uint256 before = IERC20t(D5F3).balanceOf(address(s));
        uint256 back = s.execute(sell, got, 1);
        assertGt(back, 0);
        assertEq(IERC20t(D5F3).balanceOf(address(s)) - before, back, "quote delta is the reported output");
        assertEq(IERC20t(MEME_ADB0).balanceOf(address(s)), 0, "meme fully sold");
        assertEq(IERC20t(MEME_ADB0).balanceOf(address(this)), 0, "owner bag sold");
        address curve = IPonsTokenT(MEME_ADB0).curve();
        assertEq(IERC20t(MEME_ADB0).allowance(address(s), curve), 0, "meme approval reset after sell");
    }

    // 3a13 tx 0x2d73eb3cfff56db6bc9b90092370aa138a4aa4f3251bba980a5bf4ca6fd090f2 (block 56469800,
    // receipts/3a13.jsonl): mirror-encode (MIRROR_SWAPPER_PONS_CURVE=1) emits hops [1, 2, 3] —
    // WETH → USDG (V3 fee 100) | USDG → QUOTE_5E81 (V4 fee 2000 / tick 2, no hooks) |
    // QUOTE_5E81 → MEME_0CD2 via curve 0x4A2d28FC… (pairToken == QUOTE_5E81, not graduated at
    // the parent block). The kind-3 hop follows a V4 credit, so the loop must take() first.
    uint256 constant V4_CURVE_BLOCK = 56469799; // parent of the leader's block
    address constant QUOTE_5E81 = 0x5e81213613b6B86EaB4c6c50d718d34359459786;
    address constant MEME_0CD2 = 0x0cD2Ed39986C2Dbc8389E59BF1a3FC801f2BD90B;
    address constant CURVE_0CD2 = 0x4A2d28FCF360589B057FA1CAd66E5853Dc636E99;

    function test_v4_credit_then_curve_hop() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), V4_CURVE_BLOCK);
        assertFalse(IPonsCurveT(CURVE_0CD2).graduated(), "fixture block must be pre-graduation");
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory hops = new Hop[](3);
        hops[0] = Hop({
            kind: 1,
            tokenIn: WETH,
            tokenOut: USDG,
            fee: 100,
            tickSpacing: 0,
            hooks: address(0),
            pool: WETH_USDG_V3_100
        });
        hops[1] = Hop({
            kind: 2,
            tokenIn: USDG,
            tokenOut: QUOTE_5E81,
            fee: 2000,
            tickSpacing: 2,
            hooks: address(0),
            pool: address(0)
        });
        hops[2] = _curveHop(QUOTE_5E81, MEME_0CD2);
        uint256 out = s.execute(hops, 0.01 ether, 1);
        assertGt(out, 0);
        assertEq(IERC20t(MEME_0CD2).balanceOf(address(s)), out);
        assertEq(IERC20t(MEME_0CD2).balanceOf(address(this)), 0);
        assertEq(IERC20t(QUOTE_5E81).balanceOf(address(s)), 0, "V4 credit materialised and fully spent");
        assertEq(IERC20t(USDG).balanceOf(address(s)), 0, "intermediate USDG stranded");
    }

    function test_curve_hop_on_non_pons_token_reverts_not_pons_curve() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        Hop[] memory hops = new Hop[](1);
        hops[0] = _curveHop(address(0), USDG); // USDG has no curve(); its revert must not bubble
        vm.expectRevert(MirrorSwapper.NotPonsCurve.selector);
        s.execute(hops, 0.01 ether, 1);
    }

    function test_token_pointing_at_another_memes_real_curve_is_rejected() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        // A real PONS_FACTORY curve, but its token() is MEME_A4B2, not this token.
        FakeToken t = new FakeToken(CURVE_A4B2);
        Hop[] memory hops = new Hop[](1);
        hops[0] = _curveHop(address(0), address(t));
        vm.expectRevert(MirrorSwapper.NotPonsCurve.selector);
        s.execute(hops, 0.01 ether, 1);
    }

    function test_two_unrelated_pons_memes_revert_not_pons_curve() public {
        // Both sides answer curve() with a PONS_FACTORY child, but neither curve's
        // pairToken() is the other side — the direction-aware resolver must refuse
        // rather than guess a side. (The positive Pons-quoted-Pons case has no known
        // live pair in the 3a13 tape and is not covered here.)
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), X39_1255_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        deal(MEME_A4B2, address(s), 1 ether);
        Hop[] memory hops = new Hop[](1);
        hops[0] = _curveHop(MEME_A4B2, MEME_88B2);
        vm.expectRevert(MirrorSwapper.NotPonsCurve.selector);
        s.execute(hops, 0.5 ether, 1);
    }

    function test_malicious_curve_pointer_is_rejected() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        vm.deal(address(s), 1 ether);
        FakeToken t = new FakeToken(address(new FakeCurve()));
        Hop[] memory hops = new Hop[](1);
        hops[0] = _curveHop(address(0), address(t));
        vm.expectRevert(MirrorSwapper.NotPonsCurve.selector);
        s.execute(hops, 0.01 ether, 1);
    }

    function test_cp_sell_of_fee_on_transfer_token_uses_real_amount_in() public {
        // 547dd6 tx 0xab08a77c18522af403158f2679fe060bf302939f4bb16bc3e4b2d42e08d5e634 (block 55469981)
        // sells MEME_AF4C (taxed: the receipt has a Transfer from the leader to the token itself)
        // via V2 pairs; before the fix `_swapCp` quoted with the pre-tax amountIn and the pair
        // reverted on K.
        uint256 AB08_BLOCK = 55469980;
        address MEME_AF4C = 0xaF4C10fEf50059d1e3E8aB1C80E46DB6A76098B4;
        address VIRTUAL = 0xc6911796042b15d7Fa4F6CDe69e245DdCd3d9c31;
        // V2Swap emitter in the receipt == v2_pair(VIRTUAL, MEME_AF4C)
        address PAIR_VIRTUAL_MEME = 0xC4ad95e1bc22CAC4e163f3405b14729E6462F504;
        address PAIR_WETH_VIRTUAL = 0xd95e8e2Cd04c207625C6F23c974d365a5F3A91D3;
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), AB08_BLOCK);
        MirrorSwapper s = new MirrorSwapper(POOL_MANAGER);
        deal(MEME_AF4C, address(s), 1_000_000 ether);
        Hop[] memory hops = new Hop[](2);
        hops[0] = Hop({
            kind: 0,
            tokenIn: MEME_AF4C,
            tokenOut: VIRTUAL,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: PAIR_VIRTUAL_MEME
        });
        hops[1] = Hop({
            kind: 0,
            tokenIn: VIRTUAL,
            tokenOut: WETH,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: PAIR_WETH_VIRTUAL
        });
        uint256 out = s.execute(hops, 100_000 ether, 1);
        assertGt(out, 0);
        assertEq(IERC20t(WETH).balanceOf(address(s)), out);
    }
}

contract FakeCurve {
    function factory() external pure returns (address) {
        return address(0xBAD);
    }

    function token() external pure returns (address) {
        return address(0);
    }

    function pairToken() external pure returns (address) {
        return address(0);
    }
}

contract FakeToken {
    address private immutable c;

    constructor(address curve_) {
        c = curve_;
    }

    function curve() external view returns (address) {
        return c;
    }

    function balanceOf(address) external pure returns (uint256) {
        return 0;
    }
}
