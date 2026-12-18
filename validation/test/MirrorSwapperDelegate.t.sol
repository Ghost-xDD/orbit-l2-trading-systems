// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {MirrorSwapper, Hop} from "../src/MirrorSwapper.sol";

interface IERC20t {
    function balanceOf(address) external view returns (uint256);
}

/// Run: forge test --match-contract MirrorSwapperDelegateTest --fork-url "$ALCHEMY_RPC" -vv
contract MirrorSwapperDelegateTest is Test {
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;
    address constant MEME_A4B2 = 0xa4b2aBE91b90a67b6Af3F19d9e5e9717B8E30520;
    uint256 constant DB5F_BLOCK = 57633171;
    address constant UR_NATIVE_MEME = 0xb9972CA7188e511174947E3936a5315ac7073277;
    uint24 constant UR_NATIVE_FEE = 2500;
    int24 constant UR_NATIVE_TICK = 25;
    uint256 constant UR_NATIVE_FORK_BLOCK = 48800991;
    uint256 constant KEY = 0xA11CE;

    function _delegate() internal returns (address eoa, MirrorSwapper impl) {
        eoa = vm.addr(KEY);
        vm.deal(eoa, 1 ether);
        vm.prank(eoa);
        impl = new MirrorSwapper(POOL_MANAGER);
        vm.signAndAttachDelegation(address(impl), KEY);
    }

    /// Foundry 1.2.3 sets the delegation designator inside `signAndAttachDelegation`
    /// and does not touch the nonce. The following call has to be a broadcast, which
    /// is the transaction path: a self-sponsored 7702 tx moves the account nonce by 2.
    function _asEoa() internal {
        vm.broadcast(KEY);
    }

    function test_delegated_curve_buy_pays_the_eoa() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), DB5F_BLOCK);
        (address eoa, MirrorSwapper impl) = _delegate();
        uint256 nonceBefore = vm.getNonce(eoa);
        Hop[] memory hops = new Hop[](1);
        hops[0] = Hop({
            kind: 3,
            tokenIn: address(0),
            tokenOut: MEME_A4B2,
            fee: 0,
            tickSpacing: 0,
            hooks: address(0),
            pool: address(0)
        });
        _asEoa();
        uint256 out = MirrorSwapper(payable(eoa)).execute(hops, 0.1 ether, 1);
        assertGt(out, 0);
        assertEq(IERC20t(MEME_A4B2).balanceOf(eoa), out);
        assertEq(IERC20t(MEME_A4B2).balanceOf(address(impl)), 0);
        assertEq(eoa.code.length, 23);
        assertEq(vm.getNonce(eoa), nonceBefore + 2);
    }

    function test_delegated_v4_buy_pays_the_eoa() public {
        vm.createSelectFork(vm.envString("ALCHEMY_RPC"), UR_NATIVE_FORK_BLOCK);
        (address eoa,) = _delegate();
        Hop[] memory hops = new Hop[](1);
        hops[0] = Hop({
            kind: 2,
            tokenIn: address(0),
            tokenOut: UR_NATIVE_MEME,
            fee: UR_NATIVE_FEE,
            tickSpacing: UR_NATIVE_TICK,
            hooks: address(0),
            pool: address(0)
        });
        _asEoa();
        uint256 out = MirrorSwapper(payable(eoa)).execute(hops, 0.1 ether, 1);
        assertGt(out, 0);
        assertEq(IERC20t(UR_NATIVE_MEME).balanceOf(eoa), out);
        assertEq(eoa.code.length, 23);
    }

    function test_zero_delegation_clears_code_and_bumps_nonce_by_two() public {
        (address eoa,) = _delegate();
        _asEoa();
        eoa.call("");
        assertEq(eoa.code.length, 23);
        uint256 nonceBefore = vm.getNonce(eoa);
        vm.signAndAttachDelegation(address(0), KEY);
        _asEoa();
        eoa.call("");
        assertEq(eoa.code.length, 0);
        assertEq(vm.getNonce(eoa), nonceBefore + 2);
    }
}
