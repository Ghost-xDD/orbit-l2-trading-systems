use crate::preset::Preset;
use crate::swap::{Side, Swap};

pub const QUIET_BLOCKS: u64 = 20;
pub const ECHO_BLOCKS: u64 = 3;
pub const SIZE_BAND: f64 = 0.25;
pub const MIN_PRINTS: usize = 5;
pub const LIQ_MULT: f64 = 5.0;
pub const EXIT_BLOCKS: u64 = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub pool: String,
    pub symbol: String,
    pub followed: u32,
    pub prints: u32,
    pub markout: f64,
    pub liquidity_usd: f64,
    pub wait_blocks: u64,
}

pub fn within_band(quote_usd: f64, preset: Preset) -> bool {
    let mid = preset.usd() as f64;
    let lo = mid * (1.0 - SIZE_BAND);
    let hi = mid * (1.0 + SIZE_BAND);
    quote_usd >= lo && quote_usd <= hi
}

pub fn is_isolated(swaps: &[Swap], index: usize, preset: Preset) -> bool {
    let swap = &swaps[index];
    if swap.side != Side::Buy || !swap.sized || !within_band(swap.quote_usd, preset) {
        return false;
    }
    if index == 0 {
        return true;
    }
    swap.block.saturating_sub(swaps[index - 1].block) >= QUIET_BLOCKS
}

pub fn is_echo(swaps: &[Swap], index: usize) -> bool {
    let print = &swaps[index];
    swaps.iter().skip(index + 1).any(|later| {
        later.side == Side::Buy
            && later.trader != print.trader
            && later.block > print.block
            && later.block - print.block <= ECHO_BLOCKS
    })
}

pub fn score_pool(swaps: &[Swap], preset: Preset, head: u64) -> Option<Card> {
    if swaps.is_empty() || swaps.iter().any(|s| !s.hook_is_pons) {
        return None;
    }
    if !swaps.iter().any(|s| s.side == Side::Sell) {
        return None;
    }
    let liq_floor = preset.usd() as f64 * LIQ_MULT;
    let liquidity = swaps.last().unwrap().liquidity_usd;
    if liquidity < liq_floor {
        return None;
    }
    let mut prints = 0u32;
    let mut followed = 0u32;
    let mut markouts = Vec::new();
    for i in 0..swaps.len() {
        if !is_isolated(swaps, i, preset) {
            continue;
        }
        prints += 1;
        if is_echo(swaps, i) {
            followed += 1;
        }
        markouts.push(markout_at(swaps, i));
    }
    if prints < MIN_PRINTS as u32 {
        return None;
    }
    let last = swaps.last().unwrap().block;
    let wait_blocks = QUIET_BLOCKS.saturating_sub(head.saturating_sub(last));
    Some(Card {
        pool: swaps[0].pool.clone(),
        symbol: swaps[0].symbol.clone(),
        followed,
        prints,
        markout: median(&mut markouts),
        liquidity_usd: liquidity,
        wait_blocks,
    })
}

fn markout_at(swaps: &[Swap], index: usize) -> f64 {
    let entry = swaps[index].price;
    let exit_block = swaps[index].block + EXIT_BLOCKS;
    let exit = swaps
        .iter()
        .take_while(|s| s.block <= exit_block)
        .last()
        .map(|s| s.price)
        .unwrap_or(entry);
    if entry == 0.0 {
        0.0
    } else {
        exit / entry - 1.0
    }
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mid = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::Preset;
    use crate::swap::{Side, Swap};

    fn buy(block: u64, trader: &str, quote: f64) -> Swap {
        Swap {
            pool: "pool".into(),
            symbol: "ZPK".into(),
            block,
            trader: trader.into(),
            side: Side::Buy,
            quote_usd: quote,
            price: 1.0,
            liquidity_usd: 18_000.0,
            hook_is_pons: true,
            sized: true,
        }
    }

    #[test]
    fn isolated_when_quiet_and_inside_the_band() {
        let swaps = vec![buy(100, "a", 600.0), buy(130, "b", 600.0)];
        assert!(is_isolated(&swaps, 1, Preset::Usd600));
    }

    #[test]
    fn not_isolated_when_the_gap_is_under_20_blocks() {
        let swaps = vec![buy(100, "a", 600.0), buy(119, "b", 600.0)];
        assert!(!is_isolated(&swaps, 1, Preset::Usd600));
    }

    #[test]
    fn not_isolated_when_size_is_outside_25_percent() {
        let swaps = vec![buy(100, "a", 100.0)];
        assert!(!is_isolated(&swaps, 0, Preset::Usd600));
    }

    #[test]
    fn echo_is_another_wallets_buy_within_3_blocks() {
        let swaps = vec![buy(100, "a", 600.0), buy(103, "b", 50.0)];
        assert!(is_echo(&swaps, 0));
    }

    #[test]
    fn same_wallet_or_block_4_is_not_an_echo() {
        let same = vec![buy(100, "a", 600.0), buy(102, "a", 50.0)];
        let late = vec![buy(100, "a", 600.0), buy(104, "b", 50.0)];
        assert!(!is_echo(&same, 0));
        assert!(!is_echo(&late, 0));
    }

    fn sell(block: u64) -> Swap {
        let mut s = buy(block, "s", 10.0);
        s.side = Side::Sell;
        s
    }

    #[test]
    fn five_quiet_followed_prints_rank() {
        let mut swaps = Vec::new();
        for i in 0..5 {
            let b = i * 40;
            swaps.push(buy(b, "a", 600.0));
            swaps.push(buy(b + 2, "b", 400.0));
        }
        swaps.push(sell(200));
        let card = score_pool(&swaps, Preset::Usd600, 220).unwrap();
        assert_eq!(card.prints, 5);
        assert_eq!(card.followed, 5);
        assert_eq!(card.wait_blocks, 0);
    }

    #[test]
    fn four_prints_do_not_rank() {
        let mut swaps = Vec::new();
        for i in 0..4 {
            let b = i * 40;
            swaps.push(buy(b, "a", 600.0));
            swaps.push(buy(b + 2, "b", 400.0));
        }
        swaps.push(sell(160));
        assert!(score_pool(&swaps, Preset::Usd600, 180).is_none());
    }

    #[test]
    fn thin_pool_and_buys_only_do_not_rank() {
        let mut thin = Vec::new();
        for i in 0..5 {
            let b = i * 40;
            let mut row = buy(b, "a", 600.0);
            row.liquidity_usd = 1_000.0;
            thin.push(row);
            thin.push(buy(b + 2, "b", 400.0));
        }
        let mut tail = sell(200);
        tail.liquidity_usd = 1_000.0;
        thin.push(tail);
        assert!(score_pool(&thin, Preset::Usd600, 220).is_none());

        let mut buys = Vec::new();
        for i in 0..5 {
            let b = i * 40;
            buys.push(buy(b, "a", 600.0));
            buys.push(buy(b + 2, "b", 400.0));
        }
        assert!(score_pool(&buys, Preset::Usd600, 220).is_none());
    }

    #[test]
    fn a_busy_pool_stays_ranked_and_waits() {
        let mut swaps = Vec::new();
        for i in 0..5 {
            let b = i * 40;
            swaps.push(buy(b, "a", 600.0));
            swaps.push(buy(b + 2, "b", 400.0));
        }
        swaps.push(sell(200));
        let card = score_pool(&swaps, Preset::Usd600, 210).unwrap();
        assert_eq!(card.wait_blocks, 10);
    }
}
