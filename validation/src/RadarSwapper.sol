// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

interface IERC20 {
    function balanceOf(address) external view returns (uint256);
    function transfer(address, uint256) external returns (bool);
}
interface IWETH is IERC20 {
    function deposit() external payable;
}
interface IUniV3Pool {
    function swap(
        address recipient, bool zeroForOne, int256 amountSpecified,
        uint160 sqrtPriceLimitX96, bytes calldata data
    ) external returns (int256 amount0, int256 amount1);
}

/// Production swapper for the memecoin radar executor (M3). Owner-only, holds
/// working-capital WETH, trades any V3 pool passed per call, enforces a
/// caller-supplied min-out. Deliberately small and boring.
contract RadarSwapper {
    uint160 constant MIN_SQRT = 4295128740;
    uint160 constant MAX_SQRT = 1461446703485210103287273052203988822378723970341;

    address public immutable owner;
    IWETH public immutable weth;
    // Set for the duration of a single swap so the Uniswap callback can verify
    // its caller is the pool WE just invoked — without this an arbitrary
    // contract calling the callback could drain held funds.
    address private activePool;

    error NotOwner();
    error BadCallback();
    error Slippage();
    error ZeroAddress();

    modifier onlyOwner() {
        if (msg.sender != owner) revert NotOwner();
        _;
    }

    constructor(address _weth) {
        owner = msg.sender;
        weth = IWETH(_weth);
    }

    receive() external payable {}

    /// Wrap `amount` of the contract's ETH balance into WETH.
    function wrap(uint256 amount) external onlyOwner {
        weth.deposit{value: amount}();
    }

    /// Buy `token` from `pool` with `wethIn` WETH; revert unless we get at
    /// least `minTokensOut`. Tokens stay in this contract.
    function buy(
        address pool, address token, bool wethIsToken0,
        uint256 wethIn, uint256 minTokensOut
    ) external onlyOwner returns (uint256 tokensOut) {
        activePool = pool;
        (int256 a0, int256 a1) = IUniV3Pool(pool).swap(
            address(this),
            wethIsToken0,
            int256(wethIn),
            wethIsToken0 ? MIN_SQRT : MAX_SQRT,
            abi.encode(token, wethIsToken0)
        );
        activePool = address(0);
        int256 outDelta = wethIsToken0 ? a1 : a0;
        require(outDelta <= 0, "bad delta sign");
        tokensOut = uint256(-outDelta);
        if (tokensOut < minTokensOut) revert Slippage();
    }

    /// Sell `tokenIn` of `token` into `pool`; revert unless we get at least
    /// `minWethOut` WETH. Proceeds stay in this contract.
    function sell(
        address pool, address token, bool wethIsToken0,
        uint256 tokenIn, uint256 minWethOut
    ) external onlyOwner returns (uint256 wethOut) {
        activePool = pool;
        (int256 a0, int256 a1) = IUniV3Pool(pool).swap(
            address(this),
            !wethIsToken0,
            int256(tokenIn),
            !wethIsToken0 ? MIN_SQRT : MAX_SQRT,
            abi.encode(token, wethIsToken0)
        );
        activePool = address(0);
        int256 outDelta = wethIsToken0 ? a0 : a1;
        require(outDelta <= 0, "bad delta sign");
        wethOut = uint256(-outDelta);
        if (wethOut < minWethOut) revert Slippage();
    }

    function uniswapV3SwapCallback(int256 amount0Delta, int256 amount1Delta, bytes calldata data) external {
        // Read-and-clear before any check or transfer: this makes the callback
        // single-fire per buy/sell invocation, so a malicious pool can't call
        // back multiple times within one swap() to drain funds repeatedly.
        address pool_ = activePool;
        activePool = address(0);
        if (msg.sender != pool_) revert BadCallback();
        (address token, bool wethIsToken0) = abi.decode(data, (address, bool));
        // token0/token1 identity is known deterministically from wethIsToken0;
        // a single swap only ever owes exactly one side (the input), so at
        // most one of these branches fires.
        address token0 = wethIsToken0 ? address(weth) : token;
        address token1 = wethIsToken0 ? token : address(weth);
        if (amount0Delta > 0) require(IERC20(token0).transfer(msg.sender, uint256(amount0Delta)), "transfer failed");
        if (amount1Delta > 0) require(IERC20(token1).transfer(msg.sender, uint256(amount1Delta)), "transfer failed");
    }

    function sweepWeth(uint256 amount, address to) external onlyOwner {
        if (to == address(0)) revert ZeroAddress();
        require(IERC20(address(weth)).transfer(to, amount), "transfer failed");
    }
    function sweepToken(address token, uint256 amount, address to) external onlyOwner {
        if (to == address(0)) revert ZeroAddress();
        require(IERC20(token).transfer(to, amount), "transfer failed");
    }
    function sweepEth(uint256 amount, address payable to) external onlyOwner {
        if (to == address(0)) revert ZeroAddress();
        (bool ok, ) = to.call{value: amount}("");
        require(ok, "eth sweep failed");
    }
}
