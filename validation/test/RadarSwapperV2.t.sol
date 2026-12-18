// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test} from "forge-std/Test.sol";
import {RadarSwapperV2} from "../src/RadarSwapperV2.sol";

interface IMockToken {
    function balanceOf(address) external view returns (uint256);
    function transfer(address, uint256) external returns (bool);
    function mint(address, uint256) external;
}

/// Minimal ERC20 with optional transfer tax (fee-on-transfer).
contract MockERC20 is IMockToken {
    string public name;
    string public symbol;
    uint8 public constant decimals = 18;
    uint256 public totalSupply;
    /// Tax in basis points taken on every transfer (0 = clean).
    uint256 public taxBps;
    mapping(address => uint256) public balanceOf;

    constructor(string memory name_, string memory symbol_, uint256 taxBps_) {
        name = name_;
        symbol = symbol_;
        taxBps = taxBps_;
    }

    function mint(address to, uint256 amount) external {
        balanceOf[to] += amount;
        totalSupply += amount;
    }

    function transfer(address to, uint256 amount) external returns (bool) {
        require(balanceOf[msg.sender] >= amount, "bal");
        uint256 tax = (amount * taxBps) / 10000;
        uint256 send = amount - tax;
        balanceOf[msg.sender] -= amount;
        balanceOf[to] += send;
        // Tax is burned — sufficient for FoT accounting tests.
        if (tax > 0) totalSupply -= tax;
        return true;
    }
}

/// Mock WETH: deposit() mints 1:1 against msg.value.
contract MockWETH is IMockToken {
    string public constant name = "WETH";
    string public constant symbol = "WETH";
    uint8 public constant decimals = 18;
    uint256 public totalSupply;
    mapping(address => uint256) public balanceOf;

    function deposit() external payable {
        balanceOf[msg.sender] += msg.value;
        totalSupply += msg.value;
    }

    function mint(address to, uint256 amount) external {
        balanceOf[to] += amount;
        totalSupply += amount;
    }

    function transfer(address to, uint256 amount) external returns (bool) {
        require(balanceOf[msg.sender] >= amount, "bal");
        balanceOf[msg.sender] -= amount;
        balanceOf[to] += amount;
        return true;
    }
}

/// Minimal Uniswap V2 pair: reserves track balances; swap enforces K with fee.
contract MockV2Pair {
    address public token0;
    address public token1;
    uint112 private reserve0;
    uint112 private reserve1;
    uint256 public immutable feeBps;

    constructor(address t0, address t1, uint256 feeBps_) {
        require(t0 < t1, "sort");
        token0 = t0;
        token1 = t1;
        feeBps = feeBps_;
    }

    function getReserves() external view returns (uint112, uint112, uint32) {
        return (reserve0, reserve1, 0);
    }

    function sync() public {
        reserve0 = uint112(IMockToken(token0).balanceOf(address(this)));
        reserve1 = uint112(IMockToken(token1).balanceOf(address(this)));
    }

    function swap(uint256 amount0Out, uint256 amount1Out, address to, bytes calldata) external {
        require(amount0Out > 0 || amount1Out > 0, "zero out");
        require(amount0Out < reserve0 && amount1Out < reserve1, "liq");

        if (amount0Out > 0) require(IMockToken(token0).transfer(to, amount0Out), "t0");
        if (amount1Out > 0) require(IMockToken(token1).transfer(to, amount1Out), "t1");

        uint256 bal0 = IMockToken(token0).balanceOf(address(this));
        uint256 bal1 = IMockToken(token1).balanceOf(address(this));

        uint256 amount0In = bal0 > reserve0 - amount0Out ? bal0 - (reserve0 - amount0Out) : 0;
        uint256 amount1In = bal1 > reserve1 - amount1Out ? bal1 - (reserve1 - amount1Out) : 0;
        require(amount0In > 0 || amount1In > 0, "no in");

        uint256 bal0Adj = (bal0 * 10000) - (amount0In * feeBps);
        uint256 bal1Adj = (bal1 * 10000) - (amount1In * feeBps);
        require(
            bal0Adj * bal1Adj >= uint256(reserve0) * uint256(reserve1) * (10000 ** 2),
            "K"
        );

        reserve0 = uint112(bal0);
        reserve1 = uint112(bal1);
    }
}

contract RadarSwapperV2Test is Test {
    uint256 constant FEE_BPS = 30;

    MockWETH weth;
    MockERC20 token;
    MockV2Pair pair;
    RadarSwapperV2 s;
    bool wethIsToken0;

    function setUp() public {
        weth = new MockWETH();
        token = new MockERC20("TOK", "TOK", 0);

        address w = address(weth);
        address t = address(token);
        if (w < t) {
            pair = new MockV2Pair(w, t, FEE_BPS);
            wethIsToken0 = true;
        } else {
            pair = new MockV2Pair(t, w, FEE_BPS);
            wethIsToken0 = false;
        }

        vm.deal(address(this), 200 ether);
        weth.deposit{value: 100 ether}();
        token.mint(address(this), 1_000_000 ether);
        require(weth.transfer(address(pair), 100 ether), "seed weth");
        require(token.transfer(address(pair), 1_000_000 ether), "seed tok");
        pair.sync();

        s = new RadarSwapperV2(address(weth));
        vm.deal(address(s), 10 ether);
        s.wrap(1 ether);
    }

    function test_buy_then_sell_round_trip() public {
        uint256 tokens = s.buy(address(pair), address(token), wethIsToken0, 0.1 ether, 1, FEE_BPS);
        assertGt(tokens, 0, "buy returned zero");
        uint256 back = s.sell(address(pair), address(token), wethIsToken0, tokens, 1, FEE_BPS);
        assertGt(back, 0, "sell returned zero");
        assertGt(back, 0.09 ether, "haircut implausibly large");
    }

    function test_buy_reverts_when_min_not_met() public {
        vm.expectRevert(RadarSwapperV2.Slippage.selector);
        s.buy(address(pair), address(token), wethIsToken0, 0.1 ether, type(uint256).max, FEE_BPS);
    }

    function test_sell_reverts_when_min_not_met() public {
        uint256 tokens = s.buy(address(pair), address(token), wethIsToken0, 0.1 ether, 1, FEE_BPS);
        vm.expectRevert(RadarSwapperV2.Slippage.selector);
        s.sell(address(pair), address(token), wethIsToken0, tokens, type(uint256).max, FEE_BPS);
    }

    function test_only_owner() public {
        vm.prank(address(0xBEEF));
        vm.expectRevert(RadarSwapperV2.NotOwner.selector);
        s.buy(address(pair), address(token), wethIsToken0, 0.1 ether, 1, FEE_BPS);
    }

    function test_bad_fee_reverts() public {
        vm.expectRevert(RadarSwapperV2.BadFee.selector);
        s.buy(address(pair), address(token), wethIsToken0, 0.1 ether, 1, 10000);
    }

    function test_sweep_weth() public {
        address to = address(0xCAFE);
        s.sweepWeth(0.01 ether, to);
        assertEq(weth.balanceOf(to), 0.01 ether);
    }

    function test_fee_on_transfer_sell_uses_actual_received() public {
        MockERC20 fot = new MockERC20("FOT", "FOT", 500);
        address w = address(weth);
        address t = address(fot);
        MockV2Pair fotPair;
        bool w0;
        if (w < t) {
            fotPair = new MockV2Pair(w, t, FEE_BPS);
            w0 = true;
        } else {
            fotPair = new MockV2Pair(t, w, FEE_BPS);
            w0 = false;
        }

        vm.deal(address(this), 200 ether);
        weth.deposit{value: 50 ether}();
        // Mint enough that post-tax seed (5% burn) still leaves deep liquidity.
        fot.mint(address(this), 1_000_000 ether);
        require(weth.transfer(address(fotPair), 50 ether), "seed weth");
        require(fot.transfer(address(fotPair), 1_000_000 ether), "seed fot");
        fotPair.sync();

        RadarSwapperV2 s2 = new RadarSwapperV2(address(weth));
        vm.deal(address(s2), 5 ether);
        s2.wrap(1 ether);

        uint256 tokens = s2.buy(address(fotPair), address(fot), w0, 0.1 ether, 1, FEE_BPS);
        assertGt(tokens, 0, "fot buy zero");

        uint256 back = s2.sell(address(fotPair), address(fot), w0, tokens, 1, FEE_BPS);
        assertGt(back, 0, "fot sell zero");
    }
}
