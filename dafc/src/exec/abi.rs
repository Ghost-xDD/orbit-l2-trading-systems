use alloy::sol;

sol! {
    struct Hop {
        bool isV4;
        address tokenIn;
        address tokenOut;
        uint24 fee;
        int24 tickSpacing;
        address hooks;
        address v3Pool;
    }

    #[sol(rpc)]
    contract RadarSwapperV4 {
        function execute(Hop[] hops, uint256 amountIn, uint256 minAmountOut) external returns (uint256 amountOut);
    }
}
