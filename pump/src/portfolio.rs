use crate::store::{PositionRecord, PositionStatus};
use alloy::primitives::U256;
use serde::Deserialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const SPOT_TTL: Duration = Duration::from_secs(60);

pub fn bag_mark(remaining_tokens: f64, last_mark_price: f64, entry_price: f64) -> Option<f64> {
    if !remaining_tokens.is_finite() || remaining_tokens <= 0.0 {
        return None;
    }
    let mark = if last_mark_price.is_finite() && last_mark_price > 0.0 {
        last_mark_price
    } else if entry_price.is_finite() && entry_price > 0.0 {
        entry_price
    } else {
        return None;
    };
    Some(remaining_tokens * mark)
}

pub fn bags_eth(positions: &[PositionRecord]) -> f64 {
    positions
        .iter()
        .filter(|row| row.status == PositionStatus::Open)
        .filter_map(|row| bag_mark(row.remaining_tokens, row.last_mark_price, row.entry_price))
        .sum()
}

pub fn cash_eth(balances: impl IntoIterator<Item = Option<U256>>) -> f64 {
    balances
        .into_iter()
        .map(|wei| {
            wei.and_then(|value| value.to_string().parse::<f64>().ok())
                .unwrap_or(0.0)
                / 1e18
        })
        .sum()
}

#[derive(Debug, Deserialize)]
struct CoinbaseSpot {
    data: CoinbaseSpotData,
}

#[derive(Debug, Deserialize)]
struct CoinbaseSpotData {
    amount: String,
}

pub fn parse_coinbase_spot(body: &str) -> Option<f64> {
    let parsed: CoinbaseSpot = serde_json::from_str(body).ok()?;
    let spot: f64 = parsed.data.amount.parse().ok()?;
    (spot.is_finite() && spot > 0.0).then_some(spot)
}

pub async fn fetch_eth_usd() -> Option<f64> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .ok()?;
    let body = client
        .get("https://api.coinbase.com/v2/prices/ETH-USD/spot")
        .header("User-Agent", "dormant-pump")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;
    parse_coinbase_spot(&body)
}

pub struct EthUsdCache {
    inner: Mutex<Option<(Instant, f64)>>,
}

impl EthUsdCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    pub fn resolve(&self, now: Instant, fetched: Option<f64>) -> Option<f64> {
        let good = fetched.filter(|spot| spot.is_finite() && *spot > 0.0);
        let mut guard = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(spot) = good {
            *guard = Some((now, spot));
            return Some(spot);
        }
        match *guard {
            Some((at, spot)) if now.duration_since(at) <= SPOT_TTL => Some(spot),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{PositionRecord, PositionStatus};
    use crate::types::{default_exit_profile, DetectSource};
    use alloy::primitives::{Address, U256};
    use chrono::{TimeZone, Utc};
    use std::time::{Duration, Instant};

    fn pos(remaining: f64, mark: f64, entry: f64, open: bool) -> PositionRecord {
        PositionRecord {
            id: 1,
            token: Address::from([1u8; 20]),
            sender: Address::from([2u8; 20]),
            wallet_address: None,
            pool_id: "p".into(),
            pool_key_json: "{}".into(),
            detect_source: DetectSource::Feed,
            entry_tx: None,
            entry_price: entry,
            original_tokens: remaining,
            remaining_tokens: remaining,
            peak_price: mark,
            last_mark_price: mark,
            exit: default_exit_profile(),
            legs_fired: vec![],
            opened_at: Utc.with_ymd_and_hms(2026, 8, 15, 0, 0, 0).unwrap(),
            status: if open {
                PositionStatus::Open
            } else {
                PositionStatus::Closed
            },
            realized_pnl_eth: 0.0,
            manual_flat_requested: false,
            pending_exit: None,
        }
    }

    fn wei(eth: f64) -> U256 {
        U256::from((eth * 1e18) as u128)
    }

    #[test]
    fn cash_sums_three_wallets() {
        let cash = cash_eth([Some(wei(1.0)), Some(wei(0.5)), Some(wei(0.25))]);
        assert!((cash - 1.75).abs() < 1e-9);
    }

    #[test]
    fn cash_includes_none_as_zero() {
        assert!((cash_eth([Some(wei(1.0)), None]) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn bags_use_mark_then_entry_and_skip_closed() {
        let open_mark = pos(10.0, 0.02, 0.01, true);
        let open_entry = pos(10.0, 0.0, 0.015, true);
        let closed = pos(10.0, 0.02, 0.01, false);
        assert!((bags_eth(&[open_mark.clone()]) - 0.2).abs() < 1e-12);
        assert!((bags_eth(&[open_entry]) - 0.15).abs() < 1e-12);
        assert!((bags_eth(&[closed]) - 0.0).abs() < 1e-12);
        let port = cash_eth([Some(wei(1.0))]) + bags_eth(&[open_mark]);
        let unrealized = (0.02 - 0.01) * 10.0;
        assert!((port - 1.2).abs() < 1e-12);
        assert!((port - (1.0 + unrealized)).abs() > 1e-9);
    }

    #[test]
    fn parse_coinbase_spot_reads_amount() {
        let body = r#"{"data":{"amount":"1882.265","base":"ETH","currency":"USD"}}"#;
        assert!((parse_coinbase_spot(body).unwrap() - 1882.265).abs() < 1e-9);
        assert!(parse_coinbase_spot("not-json").is_none());
        assert!(parse_coinbase_spot(r#"{"data":{"amount":"0"}}"#).is_none());
    }

    #[test]
    fn eth_usd_cache_reuses_good_spot_for_sixty_seconds() {
        let cache = EthUsdCache::new();
        let t0 = Instant::now();
        assert_eq!(cache.resolve(t0, None), None);
        assert!((cache.resolve(t0, Some(2000.0)).unwrap() - 2000.0).abs() < 1e-9);
        assert!((cache.resolve(t0 + Duration::from_secs(59), None).unwrap() - 2000.0).abs() < 1e-9);
        assert_eq!(cache.resolve(t0 + Duration::from_secs(61), None), None);
    }
}
