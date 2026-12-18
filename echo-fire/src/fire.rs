use crate::page::Bag;
use crate::score::EXIT_BLOCKS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Send,
    Drop,
}

pub fn sell_block(buy_block: u64) -> u64 {
    buy_block + EXIT_BLOCKS
}

pub fn decide_click(quiet_broken: bool, call_ok: bool) -> Click {
    if quiet_broken || !call_ok {
        Click::Drop
    } else {
        Click::Send
    }
}

pub fn on_fire(bag: Bag, symbol: &str, call: Click) -> Result<Bag, ()> {
    if !matches!(bag, Bag::Flat) || call != Click::Send {
        return Err(());
    }
    Ok(Bag::Checking {
        symbol: symbol.into(),
    })
}

pub fn on_buy_landed(bag: Bag, buy_block: u64) -> Bag {
    match bag {
        Bag::Checking { symbol } => Bag::Open {
            symbol,
            sell_at: sell_block(buy_block),
        },
        other => other,
    }
}

pub fn on_buy_missed(bag: Bag) -> Bag {
    match bag {
        Bag::Checking { .. } => Bag::Flat,
        other => other,
    }
}

pub fn on_sell_missed(bag: Bag) -> Bag {
    match bag {
        Bag::Open { symbol, .. } => Bag::Retrying { symbol },
        other => other,
    }
}

pub fn on_sell_landed(bag: Bag) -> Bag {
    match bag {
        Bag::Open { .. } | Bag::Retrying { .. } => Bag::Flat,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::Bag;

    #[test]
    fn a_second_fire_is_refused_while_a_bag_is_open() {
        let open = Bag::Open {
            symbol: "ZPK".into(),
            sell_at: 105,
        };
        assert!(on_fire(open, "AAA", Click::Send).is_err());
    }

    #[test]
    fn missed_buy_is_flat_and_a_landed_buy_sells_at_plus_5() {
        let checking = on_fire(Bag::Flat, "ZPK", Click::Send).unwrap();
        assert!(matches!(checking, Bag::Checking { .. }));
        assert!(matches!(on_buy_missed(checking.clone()), Bag::Flat));
        match on_buy_landed(checking, 100) {
            Bag::Open { symbol, sell_at } => {
                assert_eq!(symbol, "ZPK");
                assert_eq!(sell_at, 105);
            }
            other => panic!("expected open, got {other:?}"),
        }
    }

    #[test]
    fn a_missed_sell_retries_and_blocks_the_next_fire() {
        let open = Bag::Open {
            symbol: "ZPK".into(),
            sell_at: 105,
        };
        let retry = on_sell_missed(open);
        assert!(matches!(retry, Bag::Retrying { .. }));
        assert!(on_fire(retry.clone(), "AAA", Click::Send).is_err());
        assert!(matches!(on_sell_landed(retry), Bag::Flat));
    }

    #[test]
    fn sell_block_ignores_an_early_follow() {
        assert_eq!(sell_block(100), 105);
        let follow_at = [101u64, 102, 103];
        for _delta in follow_at {
            assert_eq!(sell_block(100), 105);
        }
    }

    #[test]
    fn click_drops_when_the_call_fails_or_the_pool_prints() {
        assert_eq!(decide_click(false, false), Click::Drop);
        assert_eq!(decide_click(true, true), Click::Drop);
        assert_eq!(decide_click(false, true), Click::Send);
    }
}
