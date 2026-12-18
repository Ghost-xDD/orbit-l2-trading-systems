// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import {Test, console} from "forge-std/Test.sol";

interface IERC20 {
    function balanceOf(address) external view returns (uint256);
    function transfer(address, uint256) external returns (bool);
}

interface IWETH is IERC20 {
    function deposit() external payable;
}

interface IUniV3Pool {
    function token0() external view returns (address);
    function swap(
        address recipient,
        bool zeroForOne,
        int256 amountSpecified,
        uint160 sqrtPriceLimitX96,
        bytes calldata data
    ) external returns (int256 amount0, int256 amount1);
}

/// Mirrors the bot's revm safety gate: fund a fresh wallet, buy the token,
/// transfer it to a second fresh wallet, sell from there, and measure the
/// effective round-trip cost. Any revert or outsized haircut = honeypot.
contract Swapper {
    uint160 constant MIN_SQRT = 4295128740;
    uint160 constant MAX_SQRT = 1461446703485210103287273052203988822378723970341;

    IUniV3Pool immutable pool;
    address immutable token;
    IWETH immutable weth;
    bool immutable wethIsToken0;

    constructor(address _pool, address _token, address _weth) payable {
        pool = IUniV3Pool(_pool);
        token = _token;
        weth = IWETH(_weth);
        wethIsToken0 = IUniV3Pool(_pool).token0() == _weth;
        if (msg.value > 0) weth.deposit{value: msg.value}();
    }

    // Buy: WETH in -> token out
    function buy(uint256 wethIn) external returns (uint256 tokensOut) {
        (int256 a0, int256 a1) = pool.swap(
            address(this),
            wethIsToken0, // swapping token0->token1 iff WETH is token0
            int256(wethIn),
            wethIsToken0 ? MIN_SQRT : MAX_SQRT,
            ""
        );
        tokensOut = uint256(-(wethIsToken0 ? a1 : a0));
    }

    // Sell: token in -> WETH out
    function sellAll() external returns (uint256 tokensIn, uint256 wethOut) {
        tokensIn = IERC20(token).balanceOf(address(this));
        (int256 a0, int256 a1) = pool.swap(
            address(this),
            !wethIsToken0,
            int256(tokensIn),
            !wethIsToken0 ? MIN_SQRT : MAX_SQRT,
            ""
        );
        wethOut = uint256(-(wethIsToken0 ? a0 : a1));
    }

    function moveTokensTo(address dst) external returns (bool) {
        return IERC20(token).transfer(dst, IERC20(token).balanceOf(address(this)));
    }

    function uniswapV3SwapCallback(int256 amount0Delta, int256 amount1Delta, bytes calldata) external {
        require(msg.sender == address(pool), "bad callback");
        address t0 = wethIsToken0 ? address(weth) : token;
        address t1 = wethIsToken0 ? token : address(weth);
        if (amount0Delta > 0) IERC20(t0).transfer(msg.sender, uint256(amount0Delta));
        if (amount1Delta > 0) IERC20(t1).transfer(msg.sender, uint256(amount1Delta));
    }
}

contract HoneypotSim is Test {
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;

    function _gate(string memory name, address pool, address token) internal {
        vm.deal(address(this), 1 ether);
        uint256 wethIn = 0.02 ether; // ~ $60 entry, mid-range of $50-200 sizing

        // Wallet A: buy
        Swapper walletA = new Swapper{value: 0.05 ether}(pool, token, WETH);
        uint256 tokensOut = walletA.buy(wethIn);
        console.log(name, "BUY  ok, tokens out:", tokensOut);
        require(tokensOut > 0, "HONEYPOT: buy returned zero tokens");

        // Transfer A -> fresh wallet B (catches transfer-blockers and whitelist honeypots)
        Swapper walletB = new Swapper{value: 0}(pool, token, WETH);
        require(walletA.moveTokensTo(address(walletB)), "HONEYPOT: transfer blocked");
        uint256 received = IERC20(token).balanceOf(address(walletB));
        require(received == tokensOut, "HONEYPOT: transfer tax detected");
        console.log(name, "XFER ok, no transfer tax");

        // Sell everything from wallet B
        (, uint256 wethOut) = walletB.sellAll();
        console.log(name, "SELL ok, WETH back (wei):", wethOut);
        require(wethOut > 0, "HONEYPOT: sell returned zero");

        // Effective round-trip haircut = pool fees x2 + price impact + any hidden tax
        uint256 haircutBps = (wethIn - wethOut) * 10_000 / wethIn;
        console.log(name, "round-trip haircut (bps):", haircutBps);
    }

    function test_manhood() external {
        _gate("MANHOOD", 0x03e6B317F6ea6e4EB96b33eC760F07a8c767e875, 0x0381c1050D2c03E26ec59206Af13486AF3A58ec2);
    }

    function test_vibecat() external {
        _gate("VIBECAT", 0x2D71816d8C5017524051f9b7ccf4ED0eaE620383, 0x2355431b83B1A8E40172D099d90243D8D666b56B);
    }
}
