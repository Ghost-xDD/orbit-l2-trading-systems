// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

interface IERC20 {
    function balanceOf(address) external view returns (uint256);
    function transfer(address, uint256) external returns (bool);
}
interface IWETH is IERC20 {
    function deposit() external payable;
}
interface IUniV2Pair {
    function getReserves() external view returns (uint112 reserve0, uint112 reserve1, uint32 blockTimestampLast);
    function swap(uint256 amount0Out, uint256 amount1Out, address to, bytes calldata data) external;
}

/// Production swapper for Uniswap V2 (and fee-variant forks). Owner-only, holds
/// working-capital WETH, trades any V2 pair passed per call, enforces a
/// caller-supplied min-out. Balance-delta accounting on both legs so
/// fee-on-transfer tokens cannot silently under-fill.
///
/// V2 has no callback: we transfer input to the pair first, then call `swap`.
/// `feeBps` is the pair's trading fee in basis points (Uniswap V2 = 30);
/// callers must pass the fee recorded in `venue_registry` (default 30).
contract RadarSwapperV2 {
    address public immutable owner;
    IWETH public immutable weth;

    error NotOwner();
    error Slippage();
    error ZeroAddress();
    error BadFee();
    error ZeroAmount();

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

    /// Buy `token` from V2 `pool` with `wethIn` WETH; revert unless the
    /// balance delta of `token` is at least `minTokensOut`.
    function buy(
        address pool,
        address token,
        bool wethIsToken0,
        uint256 wethIn,
        uint256 minTokensOut,
        uint256 feeBps
    ) external onlyOwner returns (uint256 tokensOut) {
        if (wethIn == 0) revert ZeroAmount();
        if (feeBps >= 10000) revert BadFee();

        uint256 tokenBefore = IERC20(token).balanceOf(address(this));

        require(IERC20(address(weth)).transfer(pool, wethIn), "weth transfer failed");

        (uint112 r0, uint112 r1,) = IUniV2Pair(pool).getReserves();
        (uint256 reserveIn, uint256 reserveOut) = wethIsToken0
            ? (uint256(r0), uint256(r1))
            : (uint256(r1), uint256(r0));
        uint256 amountOut = getAmountOut(wethIn, reserveIn, reserveOut, feeBps);

        if (wethIsToken0) {
            IUniV2Pair(pool).swap(0, amountOut, address(this), "");
        } else {
            IUniV2Pair(pool).swap(amountOut, 0, address(this), "");
        }

        tokensOut = IERC20(token).balanceOf(address(this)) - tokenBefore;
        if (tokensOut < minTokensOut) revert Slippage();
    }

    /// Sell `tokenIn` of `token` into V2 `pool`; revert unless the WETH
    /// balance delta is at least `minWethOut`. Uses the pair's *actual*
    /// received amount (post transfer-tax) for amountOut — fee-on-transfer
    /// tokens cannot under-size the swap silently.
    function sell(
        address pool,
        address token,
        bool wethIsToken0,
        uint256 tokenIn,
        uint256 minWethOut,
        uint256 feeBps
    ) external onlyOwner returns (uint256 wethOut) {
        if (tokenIn == 0) revert ZeroAmount();
        if (feeBps >= 10000) revert BadFee();

        uint256 wethBefore = IERC20(address(weth)).balanceOf(address(this));
        uint256 poolTokenBefore = IERC20(token).balanceOf(pool);

        require(IERC20(token).transfer(pool, tokenIn), "token transfer failed");

        // Actual amount the pair received (may be < tokenIn under FoT tax).
        uint256 amountIn = IERC20(token).balanceOf(pool) - poolTokenBefore;
        if (amountIn == 0) revert ZeroAmount();

        (uint112 r0, uint112 r1,) = IUniV2Pair(pool).getReserves();
        (uint256 reserveIn, uint256 reserveOut) = wethIsToken0
            ? (uint256(r1), uint256(r0))
            : (uint256(r0), uint256(r1));
        uint256 amountOut = getAmountOut(amountIn, reserveIn, reserveOut, feeBps);

        if (wethIsToken0) {
            IUniV2Pair(pool).swap(amountOut, 0, address(this), "");
        } else {
            IUniV2Pair(pool).swap(0, amountOut, address(this), "");
        }

        wethOut = IERC20(address(weth)).balanceOf(address(this)) - wethBefore;
        if (wethOut < minWethOut) revert Slippage();
    }

    /// Constant-product amountOut with `feeBps` trading fee
    /// (Uniswap V2 canonical = 30 → feeFactor 9970 / 10000).
    function getAmountOut(
        uint256 amountIn,
        uint256 reserveIn,
        uint256 reserveOut,
        uint256 feeBps
    ) public pure returns (uint256 amountOut) {
        if (amountIn == 0 || reserveIn == 0 || reserveOut == 0) revert ZeroAmount();
        uint256 amountInWithFee = amountIn * (10000 - feeBps);
        uint256 numerator = amountInWithFee * reserveOut;
        uint256 denominator = reserveIn * 10000 + amountInWithFee;
        amountOut = numerator / denominator;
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
        (bool ok,) = to.call{value: amount}("");
        require(ok, "eth sweep failed");
    }
}
