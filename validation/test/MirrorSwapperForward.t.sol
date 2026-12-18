// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {MirrorSwapper} from "../src/MirrorSwapper.sol";

contract PayToken {
    mapping(address => uint256) public balanceOf;
    mapping(address => mapping(address => uint256)) public allowance;

    function mint(address to, uint256 amt) external {
        balanceOf[to] += amt;
    }

    function approve(address spender, uint256 amt) external returns (bool) {
        allowance[msg.sender][spender] = amt;
        return true;
    }

    function transfer(address to, uint256 amt) external returns (bool) {
        balanceOf[msg.sender] -= amt;
        balanceOf[to] += amt;
        return true;
    }

    function transferFrom(address from, address to, uint256 amt) external returns (bool) {
        allowance[from][msg.sender] -= amt;
        balanceOf[from] -= amt;
        balanceOf[to] += amt;
        return true;
    }
}

/// Inner call pays `token` to msg.sender, which is the swapper.
contract Payer {
    PayToken public token;

    constructor(PayToken t) {
        token = t;
    }

    function pay(uint256 amt) external {
        token.transfer(msg.sender, amt);
    }
}

contract MockCallee {
    uint256 public hits;
    uint256 public lastValue;

    receive() external payable {
        hits++;
        lastValue = msg.value;
    }

    function ping() external payable returns (uint256) {
        hits++;
        lastValue = msg.value;
        return msg.value;
    }

    function boom() external pure {
        revert("boom");
    }
}

/// Unit tests for B4 `forward`. No fork — a mock callee is enough.
contract MirrorSwapperForwardTest is Test {
    address constant POOL_MANAGER = 0x8366a39CC670B4001A1121B8F6A443A643e40951;
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;
    address constant USDG = 0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168;

    MirrorSwapper s;
    MockCallee callee;

    function setUp() public {
        s = new MirrorSwapper(POOL_MANAGER);
        callee = new MockCallee();
        vm.deal(address(s), 1 ether);
    }

    function test_owner_forwards_value_and_data() public {
        bytes memory ret = s.forward(address(callee), 0.05 ether, abi.encodeCall(MockCallee.ping, ()));
        assertEq(abi.decode(ret, (uint256)), 0.05 ether);
        assertEq(callee.hits(), 1);
        assertEq(callee.lastValue(), 0.05 ether);
        assertEq(address(callee).balance, 0.05 ether);
        assertEq(address(s).balance, 0.95 ether);
    }

    function test_non_owner_reverts() public {
        vm.prank(address(0xBEEF));
        vm.expectRevert(MirrorSwapper.NotOwner.selector);
        s.forward(address(callee), 0, abi.encodeCall(MockCallee.ping, ()));
    }

    function test_refuse_weth() public {
        vm.expectRevert(MirrorSwapper.ForbiddenTarget.selector);
        s.forward(WETH, 0.01 ether, "");
    }

    function test_four_arg_forward_keeps_meme_on_swapper() public {
        PayToken tok = new PayToken();
        Payer payer = new Payer(tok);
        tok.mint(address(payer), 1_000);
        address[] memory tokens = new address[](1);
        tokens[0] = address(tok);
        s.forward(address(payer), 0, abi.encodeCall(Payer.pay, (400)), tokens);
        assertEq(tok.balanceOf(address(s)), 400);
        assertEq(tok.balanceOf(address(this)), 0);
    }
}
