use crate::preset::Preset;
use crate::score::Card;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bag {
    Flat,
    Checking { symbol: String },
    Open { symbol: String, sell_at: u64 },
    Retrying { symbol: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardView {
    pub symbol: String,
    pub echo_line: String,
    pub markout_line: String,
    pub detail_line: String,
    pub state_line: String,
    pub fire: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub preset: Preset,
    pub strip: Option<String>,
    pub cards: Vec<CardView>,
    pub empty: Option<String>,
}

pub fn render(preset: Preset, cards: &[Card], bag: Bag) -> Page {
    let mut ranked = cards.to_vec();
    ranked.sort_by(|a, b| {
        let ra = a.followed as f64 / a.prints as f64;
        let rb = b.followed as f64 / b.prints as f64;
        rb.partial_cmp(&ra)
            .unwrap()
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    let fire_ok = matches!(bag, Bag::Flat);
    let checking = match &bag {
        Bag::Checking { symbol } => Some(symbol.as_str()),
        _ => None,
    };
    let views = ranked
        .into_iter()
        .map(|card| {
            let ready = card.wait_blocks == 0;
            let checking_this = checking == Some(card.symbol.as_str());
            CardView {
                echo_line: format!("{}/{} followed", card.followed, card.prints),
                markout_line: pct(card.markout),
                detail_line: format!(
                    "{} prints · {} in the pool",
                    card.prints,
                    dollars(card.liquidity_usd)
                ),
                state_line: if checking_this {
                    "Checking".into()
                } else if ready {
                    "Ready".into()
                } else {
                    format!("Wait {} blocks", card.wait_blocks)
                },
                fire: fire_ok && ready && !checking_this,
                symbol: card.symbol,
            }
        })
        .collect::<Vec<_>>();
    let empty = if views.is_empty() {
        Some("No pool has 5 quiet prints at this size.".into())
    } else {
        None
    };
    let strip = match &bag {
        Bag::Flat | Bag::Checking { .. } => None,
        Bag::Open { symbol, sell_at } => Some(format!("In {symbol} · sell at block {sell_at}")),
        Bag::Retrying { symbol } => Some(format!("Selling {symbol} · retrying")),
    };
    Page {
        preset,
        strip,
        cards: views,
        empty,
    }
}

fn pct(markout: f64) -> String {
    let rounded = (markout * 100.0).round() as i64;
    if rounded > 0 {
        format!("+{rounded}%")
    } else {
        format!("{rounded}%")
    }
}

fn dollars(usd: f64) -> String {
    if usd >= 1000.0 {
        format!("${}k", (usd / 1000.0).round() as u64)
    } else {
        format!("${}", usd.round() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preset::Preset;
    use crate::score::Card;

    fn card(symbol: &str, followed: u32, prints: u32, markout: f64, liq: f64, wait: u64) -> Card {
        Card {
            pool: symbol.into(),
            symbol: symbol.into(),
            followed,
            prints,
            markout,
            liquidity_usd: liq,
            wait_blocks: wait,
        }
    }

    #[test]
    fn ready_card_shows_fire_only_when_flat() {
        let cards = vec![card("ZPK", 8, 10, 0.124, 18_000.0, 0)];
        let page = render(Preset::Usd600, &cards, Bag::Flat);
        let view = &page.cards[0];
        assert_eq!(view.echo_line, "8/10 followed");
        assert_eq!(view.markout_line, "+12%");
        assert_eq!(view.detail_line, "10 prints · $18k in the pool");
        assert_eq!(view.state_line, "Ready");
        assert!(view.fire);
        assert!(page.strip.is_none());
    }

    #[test]
    fn open_bag_hides_fire_and_names_the_sell_block() {
        let cards = vec![card("ZPK", 8, 10, 0.12, 18_000.0, 0)];
        let page = render(
            Preset::Usd600,
            &cards,
            Bag::Open {
                symbol: "ZPK".into(),
                sell_at: 71275249,
            },
        );
        assert!(!page.cards[0].fire);
        assert_eq!(
            page.strip.as_deref(),
            Some("In ZPK · sell at block 71275249")
        );
    }

    #[test]
    fn retry_and_wait_and_empty() {
        let cards = vec![card("ZPK", 8, 10, -0.026, 800.0, 14)];
        let retry = render(
            Preset::Usd600,
            &cards,
            Bag::Retrying {
                symbol: "ZPK".into(),
            },
        );
        assert_eq!(
            retry.strip.as_deref(),
            Some("Selling ZPK · retrying")
        );
        assert_eq!(retry.cards[0].state_line, "Wait 14 blocks");
        assert_eq!(retry.cards[0].markout_line, "-3%");
        assert_eq!(retry.cards[0].detail_line, "10 prints · $800 in the pool");
        assert!(!retry.cards[0].fire);

        let empty = render(Preset::Usd300, &[], Bag::Flat);
        assert_eq!(
            empty.empty.as_deref(),
            Some("No pool has 5 quiet prints at this size.")
        );
    }

    #[test]
    fn checking_labels_that_card_and_hides_every_fire_button() {
        let cards = vec![
            card("ZPK", 8, 10, 0.12, 18_000.0, 0),
            card("AAA", 9, 10, 0.1, 18_000.0, 0),
        ];
        let page = render(
            Preset::Usd600,
            &cards,
            Bag::Checking {
                symbol: "ZPK".into(),
            },
        );
        assert!(page.strip.is_none());
        let zpk = page.cards.iter().find(|c| c.symbol == "ZPK").unwrap();
        assert_eq!(zpk.state_line, "Checking");
        assert!(page.cards.iter().all(|c| !c.fire));
    }

    #[test]
    fn higher_echo_rate_sorts_first() {
        let cards = vec![
            card("BBB", 5, 10, 0.1, 10_000.0, 0),
            card("AAA", 9, 10, 0.1, 10_000.0, 0),
        ];
        let page = render(Preset::Usd600, &cards, Bag::Flat);
        assert_eq!(page.cards[0].symbol, "AAA");
        assert_eq!(page.cards[1].symbol, "BBB");
    }
}
