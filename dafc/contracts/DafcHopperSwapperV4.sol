// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

// dafc-hopper Instant swapper. Exclusive to the dafc hot wallet.
// Never share this deployment with sniper or pump.

interface IERC20 {
    function balanceOf(address) external view returns (uint256);
    function transfer(address, uint256) external returns (bool);
}

/// Minimal hand-rolled V4 surface — deliberately NOT the full v4-core /
/// v4-periphery dependency tree. Same "small and boring" posture as
/// `RadarSwapper.sol`'s hand-rolled `IUniV3Pool`: we only need `unlock`,
/// `swap`, `sync`/`settle`/`take`, nothing PathKey/Router-level.
struct PoolKey {
    address currency0;
    address currency1;
    uint24 fee;
    int24 tickSpacing;
    address hooks;
}

struct SwapParams {
    bool zeroForOne;
    int256 amountSpecified;
    uint160 sqrtPriceLimitX96;
}

interface IPoolManager {
    function unlock(bytes calldata data) external returns (bytes memory);
    /// Returns a packed `BalanceDelta`: `int128(delta >> 128)` is amount0,
    /// `int128(delta)` is amount1 — v4-core's packing, unpacked by hand
    /// below rather than importing the `BalanceDelta` user-defined type.
    function swap(PoolKey memory key, SwapParams memory params, bytes calldata hookData)
        external
        returns (int256 delta);
    function sync(address currency) external;
    function settle() external payable returns (uint256);
    function take(address currency, address to, uint256 amount) external;
}

interface IUniV3Pool {
    function swap(
        address recipient,
        bool zeroForOne,
        int256 amountSpecified,
        uint160 sqrtPriceLimitX96,
        bytes calldata data
    ) external returns (int256 amount0, int256 amount1);
}

/// One hop of a linear route. Every observed leader V4 trade is a linear
/// chain — never a split/branching route (2026-07-26 plan §1.1, proven via
/// `research/v4_multileg_shape.py` against 51 live prod trades) — so a
/// `Hop[]` path is sufficient; there is no weighted multi-path case to
/// support. `venue` selects which swap ABI this hop uses; `tokenIn`/
/// `tokenOut` are shared across both venues and drive direction (`address
/// a < address b` decides `currency0`/`token0`, exactly like `v4-periphery`
/// `PathKeyLibrary.getPoolAndSwapDirection` — matched deliberately so this
/// contract's direction math is provably the same convention V4 itself
/// uses) — `execute`'s caller never passes a `zeroForOne` bool directly.
///
/// Every hop's `PoolKey` (currency0/currency1/fee/tickSpacing/hooks) or V3
/// pool address MUST already be resolved and verified off-chain
/// (`venues::pool_key::PoolKey::verify` — plan §4.1's anti-hardcode
/// invariant) before being passed in here. This contract trusts nothing
/// about a hop beyond what `PoolManager`/the V3 pool itself reports back
/// for it — in particular it never trusts a hook's own claims, only the
/// delta `PoolManager.swap` returns (which the hook cannot spoof: it can
/// only ask `PoolManager` to adjust the delta via `BalanceDelta`, and
/// `PoolManager` is themselves the ones returning it to us — see
/// `_swapV4`'s `outDelta <= 0` check, the same "trust the manager's own
/// accounting, not the hook" posture as V4-periphery's `V4Router`).
struct Hop {
    bool isV4;
    address tokenIn;
    address tokenOut;
    // V4-only. Ignored (any value) when `isV4 == false`.
    uint24 fee;
    int24 tickSpacing;
    address hooks;
    // V3-only. Ignored when `isV4 == true`.
    address v3Pool;
}

/// Owner-only multi-venue swapper for the memecoin radar's V4 copytrade
/// path (2026-07-26 plan, Phase 2). Executes an ordered `Hop[]` path in a
/// single `PoolManager.unlock`, mixing V4 and V3 legs freely — V4's lock
/// only requires *its own* currency deltas to net to zero by the time
/// `unlockCallback` returns, so a plain V3 pool call in the middle (its
/// own separate callback, exactly like `RadarSwapper.sol`) is legal and
/// costs nothing extra; this mirrors how `UniversalRouter` composes mixed
/// V3+V4 routes (plan §1.1 open question 8).
///
/// Native-ETH-first (plan §1.1): 16 of the 17 single-hop-copyable leader
/// trades observed in prod are native-quoted, so this contract is designed
/// to hold a native ETH float directly (via `receive()`), not to
/// wrap/unwrap WETH per trade. It can hold a WETH float too (any ERC20
/// `tokenIn`/`tokenOut` works identically) — the two floats simply
/// recycle themselves (a V4 buy spends native, the matching sell returns
/// native) rather than needing conversion on the hot path.
contract DafcHopperSwapperV4 {
    string public constant NAME = "dafc-hopper";

    uint160 constant MIN_SQRT = 4295128740;
    uint160 constant MAX_SQRT = 1461446703485210103287273052203988822378723970341;

    address public immutable owner;
    IPoolManager public immutable poolManager;

    // Set for the duration of a single V3 leg so its callback can verify
    // its caller is the pool WE just invoked — identical posture to
    // `RadarSwapper.activePool`. V4 legs need no equivalent guard: an
    // arbitrary contract calling `unlockCallback` directly is already
    // rejected by the `msg.sender == poolManager` check below, and
    // `PoolManager`'s own `Lock` singleton rejects a nested/re-entrant
    // `unlock` before we ever get a second callback to defend against.
    address private activeV3Pool;

    error NotOwner();
    error BadCallback();
    error Slippage();
    error ZeroAddress();
    error EmptyPath();
    error BadDeltaSign();
    error BrokenPath();

    modifier onlyOwner() {
        if (msg.sender != owner) revert NotOwner();
        _;
    }

    constructor(address _poolManager) {
        owner = msg.sender;
        poolManager = IPoolManager(_poolManager);
    }

    receive() external payable {}

    /// Spends `amountIn` of `hops[0].tokenIn` (already held by this
    /// contract's own balance — native ETH or an ERC20 float, same
    /// "funds live here" posture as `RadarSwapper`, never pulled from the
    /// caller) along `hops` in order, reverting unless the final hop
    /// yields at least `minAmountOut` of `hops[hops.length-1].tokenOut`.
    /// Works identically for `hops.length == 1` (the common case today,
    /// per plan §1.1) and longer linear chains.
    function execute(Hop[] calldata hops, uint256 amountIn, uint256 minAmountOut)
        external
        onlyOwner
        returns (uint256 amountOut)
    {
        if (hops.length == 0) revert EmptyPath();
        bytes memory result = poolManager.unlock(abi.encode(hops, amountIn, minAmountOut));
        amountOut = abi.decode(result, (uint256));
    }

    function unlockCallback(bytes calldata data) external returns (bytes memory) {
        if (msg.sender != address(poolManager)) revert BadCallback();
        (Hop[] memory hops, uint256 amountIn, uint256 minAmountOut) =
            abi.decode(data, (Hop[], uint256, uint256));

        address finalToken = hops[hops.length - 1].tokenOut;
        // Authoritative for the *final* leg only (see `_settleFinal`'s
        // doc) — a fee-on-transfer output on the last hop must not let us
        // over-report `amountOut` to the caller's min-out check.
        uint256 finalBalanceBefore = _balanceOf(finalToken);

        uint256 amount = amountIn;
        address currentToken = hops[0].tokenIn;
        // True while `amount` of `currentToken` is a V4 delta *credit*
        // (PoolManager owes it to us, not yet a real transferable
        // balance) rather than physical balance. A V4->V3 or V3->V4
        // boundary must materialize/consume it via take()/settle(),
        // because a V3 pool's callback needs a real balance to pull from,
        // and a fresh V4 segment needs to pay in a real balance before its
        // first swap. Consecutive V4 hops chain purely on deltas with no
        // take/settle between them — the same no-op-between-hops shape as
        // `v4-periphery`'s `V4Router._swapExactInput`.
        bool isV4Credit = false;

        for (uint256 i = 0; i < hops.length; i++) {
            Hop memory hop = hops[i];
            if (hop.tokenIn != currentToken) revert BrokenPath();

            if (hop.isV4) {
                if (!isV4Credit) {
                    _payV4(hop.tokenIn, amount);
                }
                amount = _swapV4(hop, amount);
                isV4Credit = true;
            } else {
                if (isV4Credit) {
                    poolManager.take(currentToken, address(this), amount);
                    isV4Credit = false;
                }
                amount = _swapV3(hop, amount);
            }
            currentToken = hop.tokenOut;
        }

        if (isV4Credit) {
            poolManager.take(currentToken, address(this), amount);
        }

        // Ground truth is the contract's own balance delta (`finalBalanceBefore`
        // above), not the accumulated per-hop accounting — a
        // fee-on-transfer `finalToken` (Phase 2 checklist item) would
        // otherwise let a swap report more than we actually hold. A
        // fee-on-transfer token *mid*-chain still fails closed: the next
        // hop's swap call reverts for insufficient balance rather than
        // silently mispricing, since only the final leg's amount is
        // corrected here.
        uint256 received = _balanceOf(finalToken) - finalBalanceBefore;
        if (received < minAmountOut) revert Slippage();
        return abi.encode(received);
    }

    function _balanceOf(address token) private view returns (uint256) {
        return token == address(0) ? address(this).balance : IERC20(token).balanceOf(address(this));
    }

    /// Pays PoolManager `amount` of `currency` from this contract's own
    /// balance, ahead of a V4 swap that needs it. `sync` must precede the
    /// payment (both for ERC20 balance snapshotting and, per V4-core's own
    /// guidance, for native ETH too — avoids a DoS vector on the reserves
    /// accounting even though native settling doesn't use the snapshot).
    function _payV4(address currency, uint256 amount) private {
        poolManager.sync(currency);
        if (currency == address(0)) {
            poolManager.settle{value: amount}();
        } else {
            require(IERC20(currency).transfer(address(poolManager), amount), "transfer failed");
            poolManager.settle();
        }
    }

    function _swapV4(Hop memory hop, uint256 amountIn) private returns (uint256 amountOut) {
        (address currency0, address currency1) =
            hop.tokenIn < hop.tokenOut ? (hop.tokenIn, hop.tokenOut) : (hop.tokenOut, hop.tokenIn);
        bool zeroForOne = hop.tokenIn == currency0;
        PoolKey memory key = PoolKey(currency0, currency1, hop.fee, hop.tickSpacing, hop.hooks);
        SwapParams memory params = SwapParams({
            zeroForOne: zeroForOne,
            amountSpecified: -int256(amountIn),
            sqrtPriceLimitX96: zeroForOne ? MIN_SQRT : MAX_SQRT
        });
        int256 delta = poolManager.swap(key, params, "");
        int128 amount0 = int128(delta >> 128);
        int128 amount1 = int128(delta);
        int256 outDelta = zeroForOne ? int256(amount1) : int256(amount0);
        if (outDelta <= 0) revert BadDeltaSign();
        amountOut = uint256(outDelta);
    }

    function _swapV3(Hop memory hop, uint256 amountIn) private returns (uint256 amountOut) {
        bool zeroForOne = hop.tokenIn < hop.tokenOut;
        activeV3Pool = hop.v3Pool;
        (int256 a0, int256 a1) = IUniV3Pool(hop.v3Pool).swap(
            address(this),
            zeroForOne,
            int256(amountIn),
            zeroForOne ? MIN_SQRT : MAX_SQRT,
            abi.encode(hop.tokenIn, hop.tokenOut)
        );
        activeV3Pool = address(0);
        int256 outDelta = zeroForOne ? a1 : a0;
        if (outDelta > 0) revert BadDeltaSign();
        amountOut = uint256(-outDelta);
    }

    function uniswapV3SwapCallback(int256 amount0Delta, int256 amount1Delta, bytes calldata data) external {
        // Read-and-clear before any check/transfer — single-fire per V3 leg,
        // same reasoning as `RadarSwapper.uniswapV3SwapCallback`.
        address pool_ = activeV3Pool;
        activeV3Pool = address(0);
        if (msg.sender != pool_) revert BadCallback();
        (address tokenIn, address tokenOut) = abi.decode(data, (address, address));
        (address token0, address token1) = tokenIn < tokenOut ? (tokenIn, tokenOut) : (tokenOut, tokenIn);
        // A single swap only ever owes exactly one side; at most one of
        // these fires.
        if (amount0Delta > 0) require(IERC20(token0).transfer(msg.sender, uint256(amount0Delta)), "transfer failed");
        if (amount1Delta > 0) require(IERC20(token1).transfer(msg.sender, uint256(amount1Delta)), "transfer failed");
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
