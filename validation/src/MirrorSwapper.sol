// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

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

interface IWETH {
    function deposit() external payable;
    function withdraw(uint256) external;
}

interface IUniV2Pair {
    function getReserves() external view returns (uint112 reserve0, uint112 reserve1, uint32 blockTimestampLast);
    function swap(uint256 amount0Out, uint256 amount1Out, address to, bytes calldata data) external;
    function token0() external view returns (address);
}

interface IPonsToken {
    function curve() external view returns (address);
}

interface IPonsCurve {
    function token() external view returns (address);
    function pairToken() external view returns (address);
    function factory() external view returns (address);
    function graduated() external view returns (bool);
    function buy(uint256 quoteIn, uint256 minTokensOut, address recipient) external payable returns (uint256);
    function sell(uint256 tokensIn, uint256 minQuoteOut, address recipient) external returns (uint256);
}

/// `approve` is expected to return a bool: a USDT-style quote token that
/// returns nothing makes the decode revert — fail-closed, by design.
interface IERC20Approve {
    function approve(address, uint256) external returns (bool);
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
    uint8 kind; // 0 = constant-product, 1 = V3, 2 = V4, 3 = Pons bonding curve (pool/fee/tick/hooks unused)
    address tokenIn;
    address tokenOut;
    // V3/V4 only; ignored when kind == 0.
    uint24 fee;
    int24 tickSpacing; // V4 only
    address hooks; // V4 only
    // V3 pool or V2 pair; unused when kind == 2.
    address pool;
}

/// Owner-only multi-venue swapper for the mirror copytrade path.
/// File-copied from RadarSwapperV4 then given `uint8 kind`, an implicit
/// WETH/native bridge between hops and for the hop-0 float, and
/// constant-product hops. Executes an ordered `Hop[]` path in a single
/// `PoolManager.unlock`, mixing V4, V3, and V2 legs freely — V4's lock
/// only requires *its own* currency deltas to net to zero by the time
/// `unlockCallback` returns.
contract MirrorSwapper {
    uint160 constant MIN_SQRT = 4295128740;
    uint160 constant MAX_SQRT = 1461446703485210103287273052203988822378723970341;
    address constant WETH = 0x0Bd7D308f8E1639FAb988df18A8011f41EAcAD73;
    address constant USDG = 0x5fc5360D0400a0Fd4f2af552ADD042D716F1d168;
    uint256 constant CP_FEE_BPS = 30;
    address constant PONS_FACTORY = 0x7eD598BcEf8bd9Edd8C97A195C6d13f40801EC7e;
    address constant V3_FACTORY = 0x1f7d7550B1b028f7571E69A784071F0205FD2EfA;
    address constant V3_FACTORY_E519 = 0xE51960f1B45f1C9FB6D166E6a884F866fC70433B;
    address constant V3_FACTORY_C062 = 0x1ac9dB4a2608ba45D6127B1737949b51Bb54B7F3;
    address constant V2_FACTORY = 0x8bcEaA40B9AcdfAedF85AdF4FF01F5Ad6517937f;
    bytes32 constant V3_INIT_CODE_HASH = 0xe34f199b19b2b4f47f68442619d555527d244f78a3297ea89325f843f87b8b54;
    bytes32 constant V2_INIT_CODE_HASH = 0x96e8ac4277198ff8b6f785478aa9a39f403cb768dd02cbee326c3e7da348845f;
    bytes32 constant V3_CLONE_INIT_C062 = 0x2a16e4a055eca1bf027a534adf1626e905f61a8fd28055bbcc8787c573c76e33;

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
    error ZeroAmount();
    error NotPonsCurve();
    error ForbiddenTarget();
    error NoBalance();
    error NoRoute();

    modifier onlyOwner() {
        if (msg.sender != owner) revert NotOwner();
        _;
    }

    constructor(address _poolManager) {
        owner = msg.sender;
        poolManager = IPoolManager(_poolManager);
    }

    receive() external payable {}

    /// Spends `amountIn` of `hops[0].tokenIn` along `hops` in order,
    /// reverting unless the final hop yields at least `minAmountOut`.
    /// Funding hop 0 (ETH, WETH, USDG) spends the contract float. A
    /// non-funding hop 0 pulls any shortfall from `owner` first. A
    /// non-funding final token is transferred to `owner` after the
    /// min-out check.
    /// Works identically for `hops.length == 1` (the common case today,
    /// per plan §1.1) and longer linear chains.
    ///
    /// `amountIn == type(uint256).max` on a *non-funding* hop 0 (not
    /// native/WETH/USDG) spends this contract's hop-0 ERC20 balance at
    /// execute time. Packed sells are signed before the buy fills, so the
    /// token amount is unknown off-chain. Funding assets never resolve —
    /// a MAX buy must not dump the desk float.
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
        (Hop[] memory hops, uint256 amountIn, uint256 minAmountOut) = abi.decode(data, (Hop[], uint256, uint256));

        // Hop 0 is funded from this contract's own balance. WETH and native
        // ETH are one float in two forms: cover a shortfall in the form hop 0
        // wants from the other one, shortfall only. Done before the final
        // balance snapshot so a route that ends where it started still
        // measures its own output. (spec 2026-09-05 §3.2)
        address first = hops[0].tokenIn;
        if (!_isFunding(first) && first != address(0) && amountIn == type(uint256).max) {
            amountIn = _balanceOf(first);
        }
        if (amountIn == 0) revert ZeroAmount();
        if (first == address(0)) {
            uint256 have = address(this).balance;
            if (have < amountIn) IWETH(WETH).withdraw(amountIn - have);
        } else if (first == WETH) {
            uint256 have = IERC20(WETH).balanceOf(address(this));
            if (have < amountIn) IWETH(WETH).deposit{value: amountIn - have}();
        }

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
            if (hop.tokenIn != currentToken) {
                if (currentToken == WETH && hop.tokenIn == address(0)) {
                    if (isV4Credit) {
                        poolManager.take(WETH, address(this), amount);
                        isV4Credit = false;
                    }
                    IWETH(WETH).withdraw(amount);
                    currentToken = address(0);
                } else if (currentToken == address(0) && hop.tokenIn == WETH) {
                    if (isV4Credit) {
                        poolManager.take(address(0), address(this), amount);
                        isV4Credit = false;
                    }
                    IWETH(WETH).deposit{value: amount}();
                    currentToken = WETH;
                } else {
                    revert BrokenPath();
                }
            }

            if (isV4Credit && hop.kind != 2) {
                poolManager.take(currentToken, address(this), amount);
                isV4Credit = false;
            }

            if (hop.kind == 2) {
                if (!isV4Credit) {
                    _payV4(hop.tokenIn, amount);
                }
                amount = _swapV4(hop, amount);
                isV4Credit = true;
            } else if (hop.kind == 1) {
                amount = _swapV3(hop, amount);
            } else if (hop.kind == 0) {
                amount = _swapCp(hop, amount);
            } else if (hop.kind == 3) {
                amount = _swapCurve(hop, amount);
            } else {
                revert BrokenPath();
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

    function _isFunding(address token) private pure returns (bool) {
        return token == address(0) || token == WETH || token == USDG;
    }

    function _balanceOf(address token) private view returns (uint256) {
        if (token == address(0)) return address(this).balance;
        // Non-tokens (the BrokenPath fixture uses 0xCAFE) must not revert
        // before the hop loop can reject an unrelated discontinuity.
        if (token.code.length == 0) return 0;
        return IERC20(token).balanceOf(address(this));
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
        activeV3Pool = hop.pool;
        (int256 a0, int256 a1) = IUniV3Pool(hop.pool).swap(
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

    /// Quotes with what the pair actually received (fee-on-transfer safe,
    /// same as the router's `SupportingFeeOnTransferTokens` path). Untaxed
    /// tokens deliver `received == amountIn`, so the quote is unchanged.
    function _swapCp(Hop memory hop, uint256 amountIn) private returns (uint256 amountOut) {
        uint256 before = IERC20(hop.tokenOut).balanceOf(address(this));
        IUniV2Pair pair = IUniV2Pair(hop.pool);
        (uint112 r0, uint112 r1,) = pair.getReserves();
        bool zeroForOne = hop.tokenIn == pair.token0();
        (uint256 reserveIn, uint256 reserveOut) = zeroForOne ? (uint256(r0), uint256(r1)) : (uint256(r1), uint256(r0));
        require(IERC20(hop.tokenIn).transfer(hop.pool, amountIn), "transfer failed");
        // What the pair really got (a taxed tokenIn delivers less than amountIn).
        // A token that *debits* the pool on transfer underflows here and panics —
        // fail-closed rather than quoting against a pool we can't reason about.
        uint256 received = IERC20(hop.tokenIn).balanceOf(hop.pool) - reserveIn;
        uint256 quotedOut = getAmountOut(received, reserveIn, reserveOut, CP_FEE_BPS);
        pair.swap(zeroForOne ? 0 : quotedOut, zeroForOne ? quotedOut : 0, address(this), "");
        amountOut = IERC20(hop.tokenOut).balanceOf(address(this)) - before;
    }

    /// Pons bonding curve. Resolves the curve exactly the way Sigma does on-chain
    /// (`token.curve()`), then requires the curve to be a PONS_FACTORY child for
    /// this token and this quote. Output is the balance delta of `tokenOut`.
    ///
    /// `minTokensOut` / `minQuoteOut` are 0 on purpose: slippage is enforced
    /// once, route-level, by `minAmountOut` in `unlockCallback` — the same
    /// posture as the V3/V4 hops' MIN_SQRT/MAX_SQRT price limits.
    function _swapCurve(Hop memory hop, uint256 amountIn) private returns (uint256 amountOut) {
        (address meme, address curve) = _memeOf(hop);
        bool isBuy = meme == hop.tokenOut;
        address quote = isBuy ? hop.tokenIn : hop.tokenOut;
        uint256 before = _balanceOf(hop.tokenOut);
        if (isBuy) {
            if (quote == address(0)) {
                IPonsCurve(curve).buy{value: amountIn}(amountIn, 0, address(this));
            } else {
                require(IERC20Approve(quote).approve(curve, amountIn), "approve failed");
                IPonsCurve(curve).buy(amountIn, 0, address(this));
                require(IERC20Approve(quote).approve(curve, 0), "approve reset failed");
            }
        } else {
            require(IERC20Approve(meme).approve(curve, amountIn), "approve failed");
            IPonsCurve(curve).sell(amountIn, 0, address(this));
            require(IERC20Approve(meme).approve(curve, 0), "approve reset failed");
        }
        amountOut = _balanceOf(hop.tokenOut) - before;
    }

    /// Which side of a curve hop is the meme, and its curve. A side is the meme
    /// only if its `curve()` is a PONS_FACTORY child for that token whose
    /// `pairToken()` is the OTHER side: `tokenOut` is tried first (buy), then
    /// `tokenIn` (sell). Direction-aware on purpose — a Pons meme quoted in
    /// another Pons meme has BOTH sides answering `curve()`, so "whichever side
    /// has a curve" would mistake that sell for a buy. Neither side matching
    /// reverts `NotPonsCurve()`; native quote is address(0) and never matches
    /// as a meme (no code).
    function _memeOf(Hop memory hop) private view returns (address meme, address curve) {
        curve = _resolveCurve(hop.tokenOut, hop.tokenIn);
        if (curve != address(0)) return (hop.tokenOut, curve);
        curve = _resolveCurve(hop.tokenIn, hop.tokenOut);
        if (curve != address(0)) return (hop.tokenIn, curve);
        revert NotPonsCurve();
    }

    /// The PONS_FACTORY curve of `meme` quoted in `quote`, or address(0) if
    /// `meme` is not a Pons token for that quote. Every probe is a gas-capped
    /// staticcall with strict decoding; a failing probe means "not a Pons
    /// curve" and is never bubbled, so a crafted token cannot hand our
    /// off-chain revert gate a spoofed selector (e.g. `Slippage()`).
    function _resolveCurve(address meme, address quote) private view returns (address curve) {
        (bool ok, address c) = _probe(meme, IPonsToken.curve.selector);
        if (!ok) return address(0);
        (bool okF, address factory) = _probe(c, IPonsCurve.factory.selector);
        if (!okF || factory != PONS_FACTORY) return address(0);
        (bool okT, address token) = _probe(c, IPonsCurve.token.selector);
        if (!okT || token != meme) return address(0);
        (bool okQ, address pair) = _probe(c, IPonsCurve.pairToken.selector);
        if (!okQ || pair != quote) return address(0);
        return c;
    }

    /// `staticcall{gas: 50_000}` of a no-arg `address` getter. `ok` only when
    /// the target has code, the call succeeded, returned exactly one word, and
    /// that word is a clean address (upper 96 bits zero).
    function _probe(address target, bytes4 selector) private view returns (bool ok, address value) {
        if (target.code.length == 0) return (false, address(0));
        (bool success, bytes memory ret) = target.staticcall{gas: 50_000}(abi.encodeWithSelector(selector));
        if (!success || ret.length != 32) return (false, address(0));
        uint256 word = abi.decode(ret, (uint256));
        if (word >> 160 != 0) return (false, address(0));
        return (true, address(uint160(word)));
    }

    /// Constant-product amountOut with `feeBps` trading fee
    /// (Uniswap V2 canonical = 30 → feeFactor 9970 / 10000).
    function getAmountOut(uint256 amountIn, uint256 reserveIn, uint256 reserveOut, uint256 feeBps)
        public
        pure
        returns (uint256 amountOut)
    {
        if (amountIn == 0 || reserveIn == 0 || reserveOut == 0) revert ZeroAmount();
        uint256 amountInWithFee = amountIn * (10000 - feeBps);
        uint256 numerator = amountInWithFee * reserveOut;
        uint256 denominator = reserveIn * 10000 + amountInWithFee;
        amountOut = numerator / denominator;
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

    function _forward(address to, uint256 value, bytes calldata data) private returns (bytes memory) {
        if (to == address(this) || to == address(poolManager) || to == WETH || to == USDG) {
            revert ForbiddenTarget();
        }
        if (to == address(0)) revert ZeroAddress();
        (bool ok, bytes memory ret) = to.call{value: value}(data);
        if (!ok) {
            assembly {
                revert(add(ret, 32), mload(ret))
            }
        }
        return ret;
    }

    /// Forward a rewritten leader buy to `to`. Tokens the callee sends to
    /// `msg.sender` land on this contract. No token accounting.
    function forward(address to, uint256 value, bytes calldata data)
        external
        onlyOwner
        returns (bytes memory)
    {
        return _forward(to, value, data);
    }

    /// `tokens` is ignored. The ABI stays so `encode.rs` `forwardCall` still matches.
    /// Callee payments stay on this contract.
    function forward(address to, uint256 value, bytes calldata data, address[] calldata)
        external
        onlyOwner
        returns (bytes memory)
    {
        return _forward(to, value, data);
    }

    /// Sell `amountIn` of the first candidate this contract holds.
    /// `type(uint256).max` sells this contract's balance. Quote stays here.
    function executeResolve(
        address[] calldata candidates,
        address quote,
        uint256 amountIn,
        uint256 minAmountOut
    ) external onlyOwner returns (address token, uint256 amountOut) {
        return _executeResolve(candidates, quote, amountIn, minAmountOut);
    }

    /// `amountIn = type(uint256).max`: sell this contract's balance.
    function executeResolve(address[] calldata candidates, address quote, uint256 minAmountOut)
        external
        onlyOwner
        returns (address token, uint256 amountOut)
    {
        return _executeResolve(candidates, quote, type(uint256).max, minAmountOut);
    }

    function _executeResolve(
        address[] calldata candidates,
        address quote,
        uint256 amountIn,
        uint256 minAmountOut
    ) private returns (address token, uint256 amountOut) {
        token = _firstHeld(candidates);
        if (token == address(0)) revert NoBalance();
        uint256 want = amountIn == type(uint256).max ? _balanceOf(token) : amountIn;
        if (want == 0) revert NoBalance();
        Hop memory hop = _resolveHop(token, quote);
        Hop[] memory hops = new Hop[](1);
        hops[0] = hop;
        bytes memory result = poolManager.unlock(abi.encode(hops, want, minAmountOut));
        amountOut = abi.decode(result, (uint256));
    }

    function _firstHeld(address[] calldata candidates) private view returns (address) {
        for (uint256 i = 0; i < candidates.length; i++) {
            address c = candidates[i];
            if (_isFunding(c)) continue;
            if (_erc20Bal(c, address(this)) > 0) return c;
        }
        return address(0);
    }

    function _resolveHop(address token, address quote) private view returns (Hop memory hop) {
        address curve = _resolveCurve(token, quote);
        if (curve != address(0) && !_graduated(curve)) {
            hop.kind = 3;
            hop.tokenIn = token;
            hop.tokenOut = quote;
            return hop;
        }
        address q = quote == address(0) ? WETH : quote;
        if (q != token) {
            address pool = _bestV3(token, q);
            if (pool != address(0)) {
                hop.kind = 1;
                hop.tokenIn = token;
                hop.tokenOut = q;
                hop.pool = pool;
                return hop;
            }
            address pair = _v2Pair(token, q);
            if (pair.code.length > 0 && _erc20Bal(q, pair) > 0) {
                hop.kind = 0;
                hop.tokenIn = token;
                hop.tokenOut = q;
                hop.pool = pair;
                return hop;
            }
        }
        revert NoRoute();
    }

    function _graduated(address curve) private view returns (bool) {
        if (curve.code.length == 0) return false;
        (bool success, bytes memory ret) =
            curve.staticcall{gas: 50_000}(abi.encodeWithSelector(IPonsCurve.graduated.selector));
        if (!success || ret.length != 32) return false;
        return abi.decode(ret, (uint256)) == 1;
    }

    function _erc20Bal(address token, address who) private view returns (uint256) {
        if (token == address(0) || token.code.length == 0) return 0;
        (bool ok, bytes memory ret) =
            token.staticcall{gas: 50_000}(abi.encodeWithSelector(IERC20.balanceOf.selector, who));
        if (!ok || ret.length != 32) return 0;
        return abi.decode(ret, (uint256));
    }

    function _bestV3(address token, address quote) private view returns (address best) {
        uint256 bestBal;
        uint24[4] memory fees = [uint24(100), uint24(500), uint24(3000), uint24(10000)];
        address[2] memory factories = [V3_FACTORY, V3_FACTORY_E519];
        for (uint256 f = 0; f < 2; f++) {
            for (uint256 i = 0; i < 4; i++) {
                address pool = _v3Pool(factories[f], token, quote, fees[i]);
                if (pool.code.length == 0) continue;
                uint256 bal = _erc20Bal(quote, pool);
                if (bal > bestBal) {
                    bestBal = bal;
                    best = pool;
                }
            }
        }
        uint256[4] memory ticks = [uint256(10), uint256(60), uint256(200), uint256(2000)];
        for (uint256 i = 0; i < 4; i++) {
            address pool = _c062Pool(token, quote, ticks[i]);
            if (pool.code.length == 0) continue;
            uint256 bal = _erc20Bal(quote, pool);
            if (bal > bestBal) {
                bestBal = bal;
                best = pool;
            }
        }
    }

    function _sorted(address a, address b) private pure returns (address t0, address t1) {
        (t0, t1) = a < b ? (a, b) : (b, a);
    }

    function _create2(address factory, bytes32 salt, bytes32 init) private pure returns (address) {
        return address(uint160(uint256(keccak256(abi.encodePacked(bytes1(0xff), factory, salt, init)))));
    }

    function _v3Pool(address factory, address a, address b, uint24 fee) private pure returns (address) {
        (address t0, address t1) = _sorted(a, b);
        return _create2(factory, keccak256(abi.encode(t0, t1, fee)), V3_INIT_CODE_HASH);
    }

    function _c062Pool(address a, address b, uint256 tick) private pure returns (address) {
        (address t0, address t1) = _sorted(a, b);
        return _create2(V3_FACTORY_C062, keccak256(abi.encode(t0, t1, tick)), V3_CLONE_INIT_C062);
    }

    function _v2Pair(address a, address b) private pure returns (address) {
        (address t0, address t1) = _sorted(a, b);
        return _create2(V2_FACTORY, keccak256(abi.encodePacked(t0, t1)), V2_INIT_CODE_HASH);
    }
}
