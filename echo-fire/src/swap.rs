#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Clone, Debug)]
pub struct Swap {
    pub pool: String,
    pub symbol: String,
    pub block: u64,
    pub trader: String,
    pub side: Side,
    pub quote_usd: f64,
    pub price: f64,
    pub liquidity_usd: f64,
    pub hook_is_pons: bool,
    /// False means the dollar size is unknown. It must not be treated as $0.
    pub sized: bool,
}
