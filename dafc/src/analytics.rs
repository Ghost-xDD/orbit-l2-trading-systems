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
    pub fades: i64,
    pub avg_detect_to_submit_ms: Option<f64>,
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
    let fades = events
        .iter()
        .filter(|(_, kind, _)| kind == "fade")
        .count() as i64;
    let submit_samples = events
        .iter()
        .filter_map(|(_, kind, message)| {
            if kind != "instant_buy" && kind != "pons_v1_buy" {
                return None;
            }
            parse_submit_ms(message)
        })
        .collect::<Vec<_>>();
    let avg_detect_to_submit_ms = if submit_samples.is_empty() {
        None
    } else {
        Some(submit_samples.iter().sum::<f64>() / submit_samples.len() as f64)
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
        fades,
        avg_detect_to_submit_ms,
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

fn parse_submit_ms(message: &str) -> Option<f64> {
    let (_, raw) = message.split_once("submit_ms=")?;
    raw.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use chrono::{Duration, TimeZone};
    use sqlx::sqlite::SqlitePoolOptions;
    use tempfile::NamedTempFile;

    #[test]
    fn utc_day_formats_as_yyyy_mm_dd() {
        let ts = Utc.with_ymd_and_hms(2026, 8, 12, 23, 59, 59).unwrap();
        assert_eq!(utc_day(ts), "2026-08-12");
    }

    #[tokio::test]
    async fn ensure_today_trims_day_stats_older_than_thirty_days() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();

        let stale = utc_day(Utc::now() - Duration::days(35));
        let kept = utc_day(Utc::now() - Duration::days(29));
        for day in [&stale, &kept] {
            sqlx::query("INSERT INTO day_stats (day_utc) VALUES (?)")
                .bind(day)
                .execute(&pool)
                .await
                .unwrap();
        }

        ensure_today(&store).await.unwrap();

        let stale_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM day_stats WHERE day_utc = ?")
                .bind(&stale)
                .fetch_one(&pool)
                .await
                .unwrap();
        let kept_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM day_stats WHERE day_utc = ?")
                .bind(&kept)
                .fetch_one(&pool)
                .await
                .unwrap();
        let today_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM day_stats WHERE day_utc = ?")
                .bind(utc_day(Utc::now()))
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(stale_count, 0);
        assert_eq!(kept_count, 1);
        assert_eq!(today_count, 1);
    }

    #[tokio::test]
    async fn ensure_today_deletes_exactly_thirty_day_boundary() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();

        let at_boundary = utc_day(Utc::now() - Duration::days(30));
        let inside_window = utc_day(Utc::now() - Duration::days(29));
        for day in [&at_boundary, &inside_window] {
            sqlx::query("INSERT INTO day_stats (day_utc) VALUES (?)")
                .bind(day)
                .execute(&pool)
                .await
                .unwrap();
        }

        ensure_today(&store).await.unwrap();

        let boundary_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM day_stats WHERE day_utc = ?")
                .bind(&at_boundary)
                .fetch_one(&pool)
                .await
                .unwrap();
        let inside_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM day_stats WHERE day_utc = ?")
                .bind(&inside_window)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(boundary_count, 0, "day at today-30 should be deleted");
        assert_eq!(inside_count, 1, "day at today-29 should be kept");
    }

    #[tokio::test]
    async fn summary_does_not_recreate_pruned_day_stats() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();

        let pruned_day = utc_day(Utc::now() - Duration::days(35));
        sqlx::query("INSERT INTO day_stats (day_utc, buys) VALUES (?, 3)")
            .bind(&pruned_day)
            .execute(&pool)
            .await
            .unwrap();

        ensure_today(&store).await.unwrap();

        let summary = summary(&store, &pruned_day, &HashMap::new()).await.unwrap();
        assert_eq!(summary.day_utc, pruned_day);
        assert_eq!(summary.buys, 0);
        assert_eq!(summary.realized_pnl_eth, 0.0);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM day_stats WHERE day_utc = ?")
            .bind(&pruned_day)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            count, 0,
            "summary read must not recreate pruned day_stats row"
        );
    }

    #[tokio::test]
    async fn summary_computes_win_rate_and_unrealized_from_marks() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let day = utc_day(Utc::now());

        store.increment_buy_fails(&day).await.unwrap();
        store.increment_buy_fails(&day).await.unwrap();

        let summary = summary(&store, &day, &HashMap::new()).await.unwrap();
        assert_eq!(summary.day_utc, day);
        assert_eq!(summary.buy_fails, 2);
        assert_eq!(summary.win_rate, 0.0);
        assert_eq!(summary.unrealized_pnl_eth, 0.0);
        assert!(summary.avg_hold_secs.is_none());
    }

    #[tokio::test]
    async fn summary_unrealized_is_zero_for_historical_day() {
        use crate::store::{NewPosition, PositionStatus};
        use crate::types::{default_exit_profile, DetectSource, Venue};

        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let token: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let sender: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        store
            .insert_position(&NewPosition {
                token,
                sender,
                venue: Venue::Instant,
                pool_id: "pool-1".to_string(),
                pool_key_json: "{}".to_string(),
                detect_source: DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 10.0,
                remaining_tokens: 10.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![false, false],
                opened_at: Utc::now(),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
            })
            .await
            .unwrap();

        let historical_day = utc_day(Utc::now() - Duration::days(1));
        let mut marks = HashMap::new();
        marks.insert(token, 2.0);

        let summary = summary(&store, &historical_day, &marks).await.unwrap();
        assert_eq!(summary.unrealized_pnl_eth, 0.0);
    }

    #[tokio::test]
    async fn summary_unrealized_includes_open_positions_for_today() {
        use crate::store::{NewPosition, PositionStatus};
        use crate::types::{default_exit_profile, DetectSource, Venue};

        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let token: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let sender: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        store
            .insert_position(&NewPosition {
                token,
                sender,
                venue: Venue::Instant,
                pool_id: "pool-1".to_string(),
                pool_key_json: "{}".to_string(),
                detect_source: DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 10.0,
                remaining_tokens: 10.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![false, false],
                opened_at: Utc::now(),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
            })
            .await
            .unwrap();

        let today = utc_day(Utc::now());
        let mut marks = HashMap::new();
        marks.insert(token, 2.0);

        let summary = summary(&store, &today, &marks).await.unwrap();
        assert!((summary.unrealized_pnl_eth - 10.0).abs() < 1e-9);
    }
}
