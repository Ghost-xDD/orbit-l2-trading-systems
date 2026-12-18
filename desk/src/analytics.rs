use crate::store::{DayStats, Store};
use alloy::primitives::Address;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaySummary {
    pub day_utc: String,
    pub realized_pnl_eth: f64,
    pub unrealized_pnl_eth: f64,
    pub buys: i64,
    pub sells: i64,
    pub wins: i64,
    pub losses: i64,
    pub win_rate: f64,
    pub detect_misses: i64,
    pub buy_fails: i64,
    pub adds: i64,
    pub dumps: i64,
    pub avg_detect_to_submit_ms: Option<f64>,
    pub avg_entry_delta_blocks: Option<f64>,
    pub avg_hold_secs: Option<f64>,
}

pub fn utc_day(now: DateTime<Utc>) -> String {
    now.date_naive().format("%F").to_string()
}

pub async fn ensure_today(store: &Store) -> Result<()> {
    store.roll_day_if_needed().await
}

pub async fn summary(
    store: &Store,
    day: &str,
    marks: &HashMap<Address, f64>,
) -> Result<DaySummary> {
    let stats = store
        .get_day_stats_optional(day)
        .await?
        .unwrap_or(DayStats {
            day_utc: day.to_string(),
            realized_pnl_eth: 0.0,
            buys: 0,
            sells: 0,
            wins: 0,
            losses: 0,
            detect_misses: 0,
            buy_fails: 0,
        });
    let unrealized_pnl_eth = if day == utc_day(Utc::now()) {
        unrealized_from_marks(store, marks).await?
    } else {
        0.0
    };
    let avg_hold_secs = store.avg_hold_secs_for_day(day).await?;
    let win_rate = win_rate(stats.wins, stats.losses);
    let events = store.list_events_for_day(day).await?;
    let adds = events.iter().filter(|(_, kind, _)| kind == "add").count() as i64;
    let dumps = events.iter().filter(|(_, kind, _)| kind == "dump").count() as i64;
    let submit_samples = events
        .iter()
        .filter_map(|(_, kind, message)| {
            if kind != "instant_buy" && kind != "pons_v1_buy" {
                return None;
            }
            parse_labeled_f64(message, "submit_ms=")
        })
        .collect::<Vec<_>>();
    let avg_detect_to_submit_ms = if submit_samples.is_empty() {
        None
    } else {
        Some(submit_samples.iter().sum::<f64>() / submit_samples.len() as f64)
    };
    let entry_delta_samples = events
        .iter()
        .filter_map(|(_, kind, message)| {
            if kind != "instant_buy" {
                return None;
            }
            parse_labeled_f64(message, "entry_delta=")
        })
        .collect::<Vec<_>>();
    let avg_entry_delta_blocks = if entry_delta_samples.is_empty() {
        None
    } else {
        Some(entry_delta_samples.iter().sum::<f64>() / entry_delta_samples.len() as f64)
    };

    Ok(DaySummary {
        day_utc: stats.day_utc,
        realized_pnl_eth: stats.realized_pnl_eth,
        unrealized_pnl_eth,
        buys: stats.buys,
        sells: stats.sells,
        wins: stats.wins,
        losses: stats.losses,
        win_rate,
        detect_misses: stats.detect_misses,
        buy_fails: stats.buy_fails,
        adds,
        dumps,
        avg_detect_to_submit_ms,
        avg_entry_delta_blocks,
        avg_hold_secs,
    })
}

async fn unrealized_from_marks(store: &Store, marks: &HashMap<Address, f64>) -> Result<f64> {
    if marks.is_empty() {
        return Ok(0.0);
    }

    let mut unrealized = 0.0;
    for position in store.list_open_positions().await? {
        if let Some(&mark_price) = marks.get(&position.token) {
            unrealized += (mark_price - position.entry_price) * position.remaining_tokens;
        }
    }
    Ok(unrealized)
}

fn win_rate(wins: i64, losses: i64) -> f64 {
    let closed = wins + losses;
    if closed == 0 {
        0.0
    } else {
        wins as f64 / closed as f64
    }
}

fn parse_labeled_f64(message: &str, label: &str) -> Option<f64> {
    let (_, raw) = message.split_once(label)?;
    raw.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use chrono::TimeZone;

    #[test]
    fn utc_day_formats_as_yyyy_mm_dd() {
        let ts = Utc.with_ymd_and_hms(2026, 8, 12, 23, 59, 59).unwrap();
        assert_eq!(utc_day(ts), "2026-08-12");
    }

    #[tokio::test]
    async fn summary_counts_adds_and_dumps_from_events() {
        let store = Store::open_temp().await.unwrap();
        let day = utc_day(Utc::now());
        store
            .append_event("add", "shooter=0x1 token=0x2")
            .await
            .unwrap();
        store
            .append_event("add", "shooter=0x3 token=0x2")
            .await
            .unwrap();
        store
            .append_event("dump", "token=0x2 froms=3")
            .await
            .unwrap();
        store
            .append_event(
                "instant_buy",
                "hopper=0x1 token=0x2 venue=instant submit_ms=42 decode=calldata entry_delta=1",
            )
            .await
            .unwrap();

        let summary = summary(&store, &day, &HashMap::new()).await.unwrap();
        assert_eq!(summary.adds, 2);
        assert_eq!(summary.dumps, 1);
        assert_eq!(summary.avg_detect_to_submit_ms, Some(42.0));
        assert_eq!(summary.avg_entry_delta_blocks, Some(1.0));
    }
}
