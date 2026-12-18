use crate::detect::poolkey::LaunchSnapshot;
use crate::types::ExitProfile;
use alloy::primitives::Address;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Row, SqlitePool,
};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionStatus {
    Open,
    Closed,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PositionMetroState {
    pub seatbelt_fired_at_unix: Option<i64>,
    pub metro_peels: u32,
    pub last_metro_at_unix: Option<i64>,
    pub metro_high: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingExit {
    pub tx_hash: Option<String>,
    pub nonce: Option<u64>,
    pub requested_tokens: f64,
    pub token_balance_before_wei: String,
    pub native_balance_before_wei: String,
    pub weth_balance_before_wei: String,
    pub confirmed_fill_tokens: Option<f64>,
    pub confirmed_fill_eth: Option<f64>,
    pub reason: String,
    pub requested_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionRecord {
    pub id: i64,
    pub token: Address,
    pub sender: Address,
    pub wallet_address: Option<Address>,
    pub pool_id: String,
    pub pool_key_json: String,
    pub detect_source: String,
    pub entry_tx: Option<String>,
    pub entry_price: f64,
    pub original_tokens: f64,
    pub remaining_tokens: f64,
    pub peak_price: f64,
    pub last_mark_price: f64,
    pub exit: ExitProfile,
    pub legs_fired: Vec<bool>,
    pub opened_at_unix: i64,
    pub status: PositionStatus,
    pub realized_pnl_eth: f64,
    pub manual_flat_requested: bool,
    pub metro: PositionMetroState,
    pub pending_exit: Option<PendingExit>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewPosition {
    pub token: Address,
    pub sender: Address,
    pub wallet_address: Option<Address>,
    pub pool_id: String,
    pub pool_key_json: String,
    pub detect_source: String,
    pub entry_tx: Option<String>,
    pub entry_price: f64,
    pub original_tokens: f64,
    pub remaining_tokens: f64,
    pub peak_price: f64,
    pub last_mark_price: f64,
    pub exit: ExitProfile,
    pub legs_fired: Vec<bool>,
    pub opened_at_unix: i64,
    pub status: PositionStatus,
    pub realized_pnl_eth: f64,
    pub manual_flat_requested: bool,
    pub metro: PositionMetroState,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionUpdate {
    pub id: i64,
    pub remaining_tokens: f64,
    pub peak_price: f64,
    pub last_mark_price: f64,
    pub exit: ExitProfile,
    pub legs_fired: Vec<bool>,
    pub status: PositionStatus,
    pub realized_pnl_eth: f64,
    pub manual_flat_requested: Option<bool>,
    pub metro: PositionMetroState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TodayFillStats {
    pub realized_eth: f64,
    pub buys: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletSeed {
    pub address: Address,
    pub seeded: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClosedTapeRow {
    pub id: i64,
    pub token: Address,
    pub sender: Address,
    pub pnl_eth: f64,
    pub hold_secs: i64,
    pub why: String,
    pub tx_hash: Option<String>,
    pub closed_at: String,
}

const MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

pub const LAUNCH_TTL_SECS: i64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLaunch {
    pub snap: LaunchSnapshot,
    pub launched_at: i64,
    pub seeded_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OperatorDefaults {
    pub size_eth: f64,
    pub gas_gwei: f64,
}

impl Default for OperatorDefaults {
    fn default() -> Self {
        Self {
            size_eth: crate::entry::DEFAULT_ENTRY_ETH,
            gas_gwei: crate::entry::DEFAULT_GAS_GWEI,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let options = SqliteConnectOptions::from_str(database_url)
            .with_context(|| format!("invalid sqlite url: {database_url}"))?
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .context("connect sqlite")?;
        MIGRATOR.run(&pool).await.context("run sqlite migrations")?;
        Ok(Self { pool })
    }

    pub async fn open_temp() -> Result<Self> {
        let db = tempfile::NamedTempFile::new().context("create temp db")?;
        let url = format!("sqlite://{}", db.path().display());
        std::mem::forget(db);
        Self::connect(&url).await
    }

    pub async fn load_operator_defaults(&self) -> Result<OperatorDefaults> {
        Ok(OperatorDefaults {
            size_eth: self
                .meta_positive_f64("size_eth")
                .await?
                .unwrap_or(crate::entry::DEFAULT_ENTRY_ETH),
            gas_gwei: self
                .meta_positive_f64("gas_gwei")
                .await?
                .unwrap_or(crate::entry::DEFAULT_GAS_GWEI),
        })
    }

    pub async fn save_size_eth(&self, size_eth: f64) -> Result<()> {
        self.set_meta("size_eth", format!("{size_eth}")).await
    }

    pub async fn save_gas_gwei(&self, gas_gwei: f64) -> Result<()> {
        self.set_meta("gas_gwei", format!("{gas_gwei}")).await
    }

    async fn meta_value(&self, key: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM meta WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("load meta key {key}"))?;
        Ok(row.map(|row| row.get::<String, _>("value")))
    }

    async fn meta_positive_f64(&self, key: &str) -> Result<Option<f64>> {
        let Some(raw) = self.meta_value(key).await? else {
            return Ok(None);
        };
        let parsed = raw.parse::<f64>().ok();
        Ok(parsed.filter(|value| value.is_finite() && *value > 0.0))
    }

    async fn set_meta(&self, key: &str, value: String) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO meta (key, value)
            VALUES (?, ?)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await
        .with_context(|| format!("save meta key {key}"))?;
        Ok(())
    }

    pub async fn upsert_launch(&self, snap: &LaunchSnapshot, launched_at: i64) -> Result<bool> {
        if snap.pair_token != Address::ZERO {
            return Ok(false);
        }

        sqlx::query(
            r#"
            INSERT INTO launches (token, curve, pair_token, pool_fee, tick_spacing, launched_at, seeded_at)
            VALUES (?, ?, ?, ?, ?, ?, NULL)
            ON CONFLICT(token) DO UPDATE SET
              curve = excluded.curve,
              pair_token = excluded.pair_token,
              pool_fee = excluded.pool_fee,
              tick_spacing = excluded.tick_spacing
            "#,
        )
        .bind(snap.token.to_string())
        .bind(snap.curve.to_string())
        .bind(snap.pair_token.to_string())
        .bind(snap.pool_fee as i64)
        .bind(snap.tick_spacing)
        .bind(launched_at)
        .execute(&self.pool)
        .await
        .context("upsert launch")?;

        Ok(true)
    }

    pub async fn get_launch(&self, token: Address) -> Result<Option<StoredLaunch>> {
        let row = sqlx::query(
            "SELECT token, curve, pair_token, pool_fee, tick_spacing, launched_at, seeded_at FROM launches WHERE token = ?",
        )
        .bind(token.to_string())
        .fetch_optional(&self.pool)
        .await
        .context("get launch")?;

        row.map(launch_from_row).transpose()
    }

    pub async fn purge_poison_launches(&self) -> Result<u64> {
        let rows = sqlx::query("SELECT token FROM launches")
            .fetch_all(&self.pool)
            .await
            .context("list launches for poison purge")?;
        let mut n = 0u64;
        for row in rows {
            let raw: String = row.try_get("token")?;
            let Ok(token) = raw.parse::<Address>() else {
                continue;
            };
            if crate::detect::create2::is_poison_token(token) {
                sqlx::query("DELETE FROM launches WHERE token = ?")
                    .bind(&raw)
                    .execute(&self.pool)
                    .await
                    .context("delete poison launch")?;
                n += 1;
            }
        }
        Ok(n)
    }

    pub async fn mark_seeded(&self, token: Address, seeded_at: i64) -> Result<()> {
        sqlx::query("UPDATE launches SET seeded_at = ? WHERE token = ?")
            .bind(seeded_at)
            .bind(token.to_string())
            .execute(&self.pool)
            .await
            .context("mark launch seeded")?;
        Ok(())
    }

    pub async fn load_unexpired(&self, now: i64, ttl_secs: i64) -> Result<Vec<StoredLaunch>> {
        let cutoff = now - ttl_secs;
        let rows = sqlx::query(
            r#"
            SELECT token, curve, pair_token, pool_fee, tick_spacing, launched_at, seeded_at
            FROM launches
            WHERE launched_at > ? AND seeded_at IS NULL
            ORDER BY launched_at
            "#,
        )
        .bind(cutoff)
        .fetch_all(&self.pool)
        .await
        .context("load unexpired launches")?;

        rows.into_iter().map(launch_from_row).collect()
    }

    pub async fn evict_expired(&self, now: i64, ttl_secs: i64) -> Result<u64> {
        let cutoff = now - ttl_secs;
        let result = sqlx::query("DELETE FROM launches WHERE launched_at <= ?")
            .bind(cutoff)
            .execute(&self.pool)
            .await
            .context("evict expired launches")?;
        Ok(result.rows_affected())
    }

    pub async fn insert_position(&self, position: &NewPosition) -> Result<i64> {
        let legs_json =
            serde_json::to_string(&position.legs_fired).context("serialize legs_fired")?;
        let exit_json = serde_json::to_string(&position.exit).context("serialize exit")?;
        let opened_at = unix_to_rfc3339(position.opened_at_unix);
        let result = sqlx::query(
            r#"
            INSERT INTO positions (
              token, sender, wallet_address, pool_id, pool_key_json, detect_source, entry_tx,
              entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
              exit_json, legs_fired_json, opened_at, status, realized_pnl_eth,
              manual_flat_requested, venue,
              seatbelt_fired_at_unix, metro_peels, last_metro_at_unix, metro_high
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pons_v2', ?, ?, ?, ?)
            "#,
        )
        .bind(position.token.to_string())
        .bind(position.sender.to_string())
        .bind(position.wallet_address.map(|addr| addr.to_string()))
        .bind(&position.pool_id)
        .bind(&position.pool_key_json)
        .bind(&position.detect_source)
        .bind(&position.entry_tx)
        .bind(position.entry_price)
        .bind(position.original_tokens)
        .bind(position.remaining_tokens)
        .bind(position.peak_price)
        .bind(position.last_mark_price)
        .bind(&exit_json)
        .bind(&legs_json)
        .bind(&opened_at)
        .bind(position_status_str(position.status))
        .bind(position.realized_pnl_eth)
        .bind(if position.manual_flat_requested {
            1_i64
        } else {
            0_i64
        })
        .bind(position.metro.seatbelt_fired_at_unix)
        .bind(position.metro.metro_peels as i64)
        .bind(position.metro.last_metro_at_unix)
        .bind(position.metro.metro_high)
        .execute(&self.pool)
        .await
        .context("insert position")?;
        Ok(result.last_insert_rowid())
    }

    pub async fn request_manual_flat(&self, id: i64) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE positions
            SET manual_flat_requested = 1
            WHERE id = ? AND status = 'open'
            "#,
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .context("request manual flat")?;
        Ok(())
    }

    pub async fn request_manual_flat_all_open(&self) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE positions
            SET manual_flat_requested = 1
            WHERE status = 'open'
            "#,
        )
        .execute(&self.pool)
        .await
        .context("request manual flat all open")?;
        Ok(())
    }

    pub async fn get_position(&self, id: i64) -> Result<Option<PositionRecord>> {
        let row = sqlx::query(
            r#"
            SELECT
              id, token, sender, wallet_address, pool_id, pool_key_json, detect_source, entry_tx,
              entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
              exit_json, legs_fired_json, opened_at, status, realized_pnl_eth, manual_flat_requested,
              seatbelt_fired_at_unix, metro_peels, last_metro_at_unix, metro_high,
              pending_exit_tx_hash, pending_exit_nonce, pending_exit_requested_tokens,
              pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
              pending_exit_weth_balance_before_wei, pending_exit_confirmed_fill_tokens,
              pending_exit_confirmed_fill_eth, pending_exit_reason, pending_exit_requested_at
            FROM positions
            WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .context("get position")?;
        row.map(position_from_row).transpose()
    }

    pub async fn list_open_positions(&self) -> Result<Vec<PositionRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT
              id, token, sender, wallet_address, pool_id, pool_key_json, detect_source, entry_tx,
              entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
              exit_json, legs_fired_json, opened_at, status, realized_pnl_eth, manual_flat_requested,
              seatbelt_fired_at_unix, metro_peels, last_metro_at_unix, metro_high,
              pending_exit_tx_hash, pending_exit_nonce, pending_exit_requested_tokens,
              pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
              pending_exit_weth_balance_before_wei, pending_exit_confirmed_fill_tokens,
              pending_exit_confirmed_fill_eth, pending_exit_reason, pending_exit_requested_at
            FROM positions
            WHERE status = 'open'
            ORDER BY id
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .context("list open positions")?;
        rows.into_iter().map(position_from_row).collect()
    }

    pub async fn update_position(&self, update: &PositionUpdate) -> Result<()> {
        let legs_json =
            serde_json::to_string(&update.legs_fired).context("serialize legs_fired")?;
        let exit_json = serde_json::to_string(&update.exit).context("serialize exit")?;
        let manual_flat = match update.manual_flat_requested {
            Some(value) => Some(if value { 1_i64 } else { 0_i64 }),
            None => None,
        };
        sqlx::query(
            r#"
            UPDATE positions SET
              remaining_tokens = ?,
              peak_price = ?,
              last_mark_price = ?,
              exit_json = ?,
              legs_fired_json = ?,
              status = ?,
              realized_pnl_eth = ?,
              manual_flat_requested = COALESCE(?, manual_flat_requested),
              seatbelt_fired_at_unix = ?,
              metro_peels = ?,
              last_metro_at_unix = ?,
              metro_high = ?
            WHERE id = ?
            "#,
        )
        .bind(update.remaining_tokens)
        .bind(update.peak_price)
        .bind(update.last_mark_price)
        .bind(&exit_json)
        .bind(&legs_json)
        .bind(position_status_str(update.status))
        .bind(update.realized_pnl_eth)
        .bind(manual_flat)
        .bind(update.metro.seatbelt_fired_at_unix)
        .bind(update.metro.metro_peels as i64)
        .bind(update.metro.last_metro_at_unix)
        .bind(update.metro.metro_high)
        .bind(update.id)
        .execute(&self.pool)
        .await
        .context("update position")?;
        Ok(())
    }

    pub async fn mark_attempted(
        &self,
        token: Address,
        attempted_at: i64,
        reason: &str,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO attempted (token, attempted_at, reason)
            VALUES (?, ?, ?)
            ON CONFLICT(token) DO UPDATE SET
              attempted_at = excluded.attempted_at,
              reason = excluded.reason
            "#,
        )
        .bind(token.to_string())
        .bind(attempted_at)
        .bind(reason)
        .execute(&self.pool)
        .await
        .context("mark attempted")?;
        Ok(())
    }

    pub async fn is_attempted(&self, token: Address) -> Result<bool> {
        let row = sqlx::query("SELECT 1 FROM attempted WHERE token = ?")
            .bind(token.to_string())
            .fetch_optional(&self.pool)
            .await
            .context("is attempted")?;
        Ok(row.is_some())
    }

    pub async fn load_attempted(&self) -> Result<std::collections::HashSet<Address>> {
        let rows = sqlx::query("SELECT token FROM attempted")
            .fetch_all(&self.pool)
            .await
            .context("load attempted")?;
        let mut set = std::collections::HashSet::new();
        for row in rows {
            set.insert(parse_address(
                &row.get::<String, _>("token"),
                "attempted.token",
            )?);
        }
        Ok(set)
    }

    pub async fn insert_fill(
        &self,
        position_id: i64,
        side: &str,
        tokens: f64,
        eth: f64,
        reason: Option<&str>,
        tx_hash: Option<&str>,
        at_unix: i64,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO fills (position_id, side, tokens, eth, reason, tx_hash, at, day_utc)
            VALUES (?, ?, ?, ?, ?, ?, ?, date('now'))
            "#,
        )
        .bind(position_id)
        .bind(side)
        .bind(tokens)
        .bind(eth)
        .bind(reason)
        .bind(tx_hash)
        .bind(unix_to_rfc3339(at_unix))
        .execute(&self.pool)
        .await
        .context("insert fill")?;
        Ok(())
    }

    pub async fn today_fill_stats(&self) -> Result<TodayFillStats> {
        let buys = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM fills WHERE side = 'buy' AND day_utc = date('now')",
        )
        .fetch_one(&self.pool)
        .await
        .context("today buys")?;
        let realized = sqlx::query_scalar::<_, f64>(
            "SELECT COALESCE(SUM(eth), 0.0) FROM fills WHERE side = 'sell' AND day_utc = date('now')",
        )
        .fetch_one(&self.pool)
        .await
        .context("today realized")?;
        Ok(TodayFillStats {
            realized_eth: realized,
            buys: buys as u32,
        })
    }

    pub async fn list_closed_positions(&self, limit: i64) -> Result<Vec<ClosedTapeRow>> {
        let rows = sqlx::query(
            r#"
            SELECT
              p.id,
              p.token,
              p.sender,
              p.realized_pnl_eth,
              p.opened_at,
              p.pending_exit_reason,
              p.entry_tx,
              COALESCE(
                (SELECT reason FROM fills WHERE position_id = p.id AND side = 'sell' ORDER BY id DESC LIMIT 1),
                p.pending_exit_reason,
                'manual'
              ) AS why,
              COALESCE(
                (SELECT at FROM fills WHERE position_id = p.id ORDER BY id DESC LIMIT 1),
                p.opened_at
              ) AS closed_at
            FROM positions p
            WHERE p.status = 'closed'
            ORDER BY p.id DESC
            LIMIT ?
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("list closed positions")?;
        rows.into_iter()
            .map(|row| {
                let opened_at = row.get::<String, _>("opened_at");
                let closed_at = row.get::<String, _>("closed_at");
                let opened = opened_at.parse::<i64>().unwrap_or(0);
                let closed = closed_at.parse::<i64>().unwrap_or(opened);
                Ok(ClosedTapeRow {
                    id: row.get("id"),
                    token: parse_address(&row.get::<String, _>("token"), "positions.token")?,
                    sender: parse_address(&row.get::<String, _>("sender"), "positions.sender")?,
                    pnl_eth: row.get("realized_pnl_eth"),
                    hold_secs: (closed - opened).max(0),
                    why: tape_why(&row.get::<String, _>("why")),
                    tx_hash: row.get::<Option<String>, _>("entry_tx"),
                    closed_at,
                })
            })
            .collect()
    }

    pub async fn mark_wallet_seeded(&self, address: Address) -> Result<()> {
        sqlx::query(
            "INSERT INTO wallets (address, seeded) VALUES (?, 1)
             ON CONFLICT(address) DO UPDATE SET seeded = 1",
        )
        .bind(address.to_string())
        .execute(&self.pool)
        .await
        .context("mark wallet seeded")?;
        Ok(())
    }

    pub async fn list_wallets(&self) -> Result<Vec<WalletSeed>> {
        let rows = sqlx::query("SELECT address, seeded FROM wallets")
            .fetch_all(&self.pool)
            .await
            .context("list wallets")?;
        rows.into_iter()
            .map(|row| {
                Ok(WalletSeed {
                    address: row
                        .try_get::<String, _>("address")?
                        .parse()
                        .context("parse wallet address")?,
                    seeded: row.try_get::<i64, _>("seeded")? != 0,
                })
            })
            .collect()
    }
}

fn launch_from_row(row: sqlx::sqlite::SqliteRow) -> Result<StoredLaunch> {
    let snap = LaunchSnapshot {
        token: parse_address(&row.get::<String, _>("token"), "launches.token")?,
        curve: parse_address(&row.get::<String, _>("curve"), "launches.curve")?,
        pair_token: parse_address(&row.get::<String, _>("pair_token"), "launches.pair_token")?,
        pool_fee: row.get::<i64, _>("pool_fee") as u32,
        tick_spacing: row.get("tick_spacing"),
    };
    Ok(StoredLaunch {
        snap,
        launched_at: row.get("launched_at"),
        seeded_at: row.get("seeded_at"),
    })
}

fn parse_address(value: &str, field: &str) -> Result<Address> {
    value
        .parse()
        .map_err(|_| anyhow!("invalid address in {field}: {value}"))
}

fn position_status_str(status: PositionStatus) -> &'static str {
    match status {
        PositionStatus::Open => "open",
        PositionStatus::Closed => "closed",
    }
}

fn parse_position_status(value: &str) -> Result<PositionStatus> {
    match value {
        "open" => Ok(PositionStatus::Open),
        "closed" => Ok(PositionStatus::Closed),
        other => Err(anyhow!("invalid position status: {other}")),
    }
}

fn unix_to_rfc3339(unix: i64) -> String {
    format!("{unix}")
}

pub fn tape_why(raw: &str) -> String {
    match raw {
        "tp_leg" | "seatbelt" => "seatbelt".into(),
        "hard_stop" => "stop".into(),
        "max_hold" => "max-hold".into(),
        other => other.to_owned(),
    }
}

fn rfc3339_to_unix(value: &str) -> Result<i64> {
    value.parse().context("parse opened_at unix")
}

fn position_from_row(row: sqlx::sqlite::SqliteRow) -> Result<PositionRecord> {
    let pending_requested_tokens = row.get::<Option<f64>, _>("pending_exit_requested_tokens");
    let pending_exit = pending_requested_tokens
        .map(|requested_tokens| {
            Ok::<PendingExit, anyhow::Error>(PendingExit {
                tx_hash: row.get("pending_exit_tx_hash"),
                nonce: row
                    .get::<Option<i64>, _>("pending_exit_nonce")
                    .map(|nonce| nonce as u64),
                requested_tokens,
                token_balance_before_wei: row
                    .get::<Option<String>, _>("pending_exit_token_balance_before_wei")
                    .ok_or_else(|| anyhow!("pending exit missing token balance snapshot"))?,
                native_balance_before_wei: row
                    .get::<Option<String>, _>("pending_exit_native_balance_before_wei")
                    .ok_or_else(|| anyhow!("pending exit missing native balance snapshot"))?,
                weth_balance_before_wei: row
                    .get::<Option<String>, _>("pending_exit_weth_balance_before_wei")
                    .unwrap_or_else(|| "0".to_owned()),
                confirmed_fill_tokens: row.get("pending_exit_confirmed_fill_tokens"),
                confirmed_fill_eth: row.get("pending_exit_confirmed_fill_eth"),
                reason: row
                    .get::<Option<String>, _>("pending_exit_reason")
                    .ok_or_else(|| anyhow!("pending exit missing reason"))?,
                requested_at_unix: row
                    .get::<Option<String>, _>("pending_exit_requested_at")
                    .map(|value| rfc3339_to_unix(&value).unwrap_or(0))
                    .unwrap_or(0),
            })
        })
        .transpose()?;
    Ok(PositionRecord {
        id: row.get("id"),
        token: parse_address(&row.get::<String, _>("token"), "positions.token")?,
        sender: parse_address(&row.get::<String, _>("sender"), "positions.sender")?,
        wallet_address: row
            .get::<Option<String>, _>("wallet_address")
            .map(|value| parse_address(&value, "positions.wallet_address"))
            .transpose()?,
        pool_id: row.get("pool_id"),
        pool_key_json: row.get("pool_key_json"),
        detect_source: row.get("detect_source"),
        entry_tx: row.get("entry_tx"),
        entry_price: row.get("entry_price"),
        original_tokens: row.get("original_tokens"),
        remaining_tokens: row.get("remaining_tokens"),
        peak_price: row.get("peak_price"),
        last_mark_price: row.get("last_mark_price"),
        exit: serde_json::from_str(&row.get::<String, _>("exit_json"))
            .context("parse positions.exit_json")?,
        legs_fired: serde_json::from_str(&row.get::<String, _>("legs_fired_json"))
            .context("parse positions.legs_fired_json")?,
        opened_at_unix: rfc3339_to_unix(&row.get::<String, _>("opened_at"))?,
        status: parse_position_status(&row.get::<String, _>("status"))?,
        realized_pnl_eth: row.get("realized_pnl_eth"),
        manual_flat_requested: row.get::<i64, _>("manual_flat_requested") != 0,
        metro: PositionMetroState {
            seatbelt_fired_at_unix: row.get("seatbelt_fired_at_unix"),
            metro_peels: row.get::<i64, _>("metro_peels") as u32,
            last_metro_at_unix: row.get("last_metro_at_unix"),
            metro_high: row.get("metro_high"),
        },
        pending_exit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::poolkey::LaunchSnapshot;
    use alloy::primitives::Address;

    fn token() -> Address {
        "0x1234567890123456789012345678901234567890"
            .parse()
            .unwrap()
    }

    fn eth_snapshot() -> LaunchSnapshot {
        LaunchSnapshot {
            token: token(),
            curve: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .unwrap(),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 60,
        }
    }

    fn non_zero_snapshot() -> LaunchSnapshot {
        LaunchSnapshot {
            token: token(),
            curve: "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                .parse()
                .unwrap(),
            pair_token: "0x1111111111111111111111111111111111111111"
                .parse()
                .unwrap(),
            pool_fee: 0,
            tick_spacing: 60,
        }
    }

    #[tokio::test]
    async fn upsert_eth_pair_persists_row() {
        let store = Store::open_temp().await.unwrap();
        let snap = eth_snapshot();
        let now = 1_700_000_000;
        assert!(store.upsert_launch(&snap, now).await.unwrap());
        let row = store.get_launch(snap.token).await.unwrap().unwrap();
        assert_eq!(row.snap, snap);
        assert_eq!(row.launched_at, now);
        assert!(row.seeded_at.is_none());
    }

    #[tokio::test]
    async fn second_upsert_keeps_original_launched_at() {
        let store = Store::open_temp().await.unwrap();
        let snap = eth_snapshot();
        store.upsert_launch(&snap, 1_700_000_000).await.unwrap();
        store.upsert_launch(&snap, 1_700_000_400).await.unwrap();
        let row = store.get_launch(snap.token).await.unwrap().unwrap();
        assert_eq!(row.launched_at, 1_700_000_000);
    }

    fn poison_snapshot() -> LaunchSnapshot {
        LaunchSnapshot {
            token: "0x0000000000000000000000000000000000000060"
                .parse()
                .unwrap(),
            curve: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .parse()
                .unwrap(),
            pair_token: Address::ZERO,
            pool_fee: 0,
            tick_spacing: 200,
        }
    }

    #[tokio::test]
    async fn purge_poison_deletes_abi_offset_token() {
        let store = Store::open_temp().await.unwrap();
        let poison = poison_snapshot();
        store.upsert_launch(&poison, 1_700_000_000).await.unwrap();
        store
            .upsert_launch(&eth_snapshot(), 1_700_000_000)
            .await
            .unwrap();
        assert_eq!(store.purge_poison_launches().await.unwrap(), 1);
        assert!(store.get_launch(poison.token).await.unwrap().is_none());
        assert!(store.get_launch(token()).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn non_zero_pair_not_inserted_in_store() {
        let store = Store::open_temp().await.unwrap();
        let snap = non_zero_snapshot();
        assert!(!store.upsert_launch(&snap, 1_700_000_000).await.unwrap());
        assert!(store.get_launch(snap.token).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn load_unexpired_skips_expired_row_still_in_sqlite() {
        let store = Store::open_temp().await.unwrap();
        let now = 1_700_000_000;
        let old = now - LAUNCH_TTL_SECS - 1;
        store.upsert_launch(&eth_snapshot(), old).await.unwrap();
        assert!(store.get_launch(token()).await.unwrap().is_some());
        assert!(store
            .load_unexpired(now, LAUNCH_TTL_SECS)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn expired_rows_evicted_and_not_loaded() {
        let store = Store::open_temp().await.unwrap();
        let now = 1_700_000_000;
        let old = now - LAUNCH_TTL_SECS - 1;
        store.upsert_launch(&eth_snapshot(), old).await.unwrap();
        assert_eq!(store.evict_expired(now, LAUNCH_TTL_SECS).await.unwrap(), 1);
        assert!(store.get_launch(token()).await.unwrap().is_none());
        assert!(store
            .load_unexpired(now, LAUNCH_TTL_SECS)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn attempted_persists_across_reconnect_helper() {
        let store = Store::open_temp().await.unwrap();
        store
            .mark_attempted(token(), 1_700_000_000, "buy_fail")
            .await
            .unwrap();
        assert!(store.is_attempted(token()).await.unwrap());
        let loaded = store.load_attempted().await.unwrap();
        assert!(loaded.contains(&token()));
    }

    async fn insert_open_fixture(store: &Store) -> i64 {
        use crate::types::{exit_profile_for_mode, ExitMode};
        store
            .insert_position(&NewPosition {
                token: token(),
                sender: token(),
                wallet_address: None,
                pool_id: "0xpool".into(),
                pool_key_json: "{}".into(),
                detect_source: "feed".into(),
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 100.0,
                remaining_tokens: 100.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: exit_profile_for_mode(ExitMode::Metronome).unwrap(),
                legs_fired: vec![false],
                opened_at_unix: 1_700_000_000,
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
                metro: PositionMetroState::default(),
            })
            .await
            .unwrap()
    }

    async fn close_with_sell(store: &Store, id: i64, why: &str) {
        let tx_hash = format!("0xccc{id}");
        store
            .insert_fill(
                id,
                "sell",
                100.0,
                0.001,
                Some(why),
                Some(&tx_hash),
                1_700_000_030,
            )
            .await
            .unwrap();
        let pos = store.get_position(id).await.unwrap().unwrap();
        store
            .update_position(&PositionUpdate {
                id,
                remaining_tokens: 0.0,
                peak_price: pos.peak_price,
                last_mark_price: pos.last_mark_price,
                exit: pos.exit,
                legs_fired: pos.legs_fired,
                status: PositionStatus::Closed,
                realized_pnl_eth: 0.001,
                manual_flat_requested: None,
                metro: pos.metro,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn today_fill_stats_empty_store() {
        let store = Store::open_temp().await.unwrap();
        let today = store.today_fill_stats().await.unwrap();
        assert_eq!(today.buys, 0);
        assert_eq!(today.realized_eth, 0.0);
    }

    #[tokio::test]
    async fn today_fill_stats_buy_only() {
        let store = Store::open_temp().await.unwrap();
        let pos = insert_open_fixture(&store).await;
        store
            .insert_fill(
                pos,
                "buy",
                100.0,
                0.003,
                Some("entry"),
                Some("0xaaa"),
                1_700_000_000,
            )
            .await
            .unwrap();
        let today = store.today_fill_stats().await.unwrap();
        assert_eq!(today.buys, 1);
        assert_eq!(today.realized_eth, 0.0);
    }

    #[tokio::test]
    async fn today_fill_stats_count_buys_and_sum_sells() {
        let store = Store::open_temp().await.unwrap();
        let pos = insert_open_fixture(&store).await;
        store
            .insert_fill(
                pos,
                "buy",
                100.0,
                0.003,
                Some("entry"),
                Some("0xaaa"),
                1_700_000_000,
            )
            .await
            .unwrap();
        store
            .insert_fill(
                pos,
                "sell",
                30.0,
                0.0012,
                Some("seatbelt"),
                Some("0xbbb"),
                1_700_000_010,
            )
            .await
            .unwrap();
        let today = store.today_fill_stats().await.unwrap();
        assert_eq!(today.buys, 1);
        assert!((today.realized_eth - 0.0012).abs() < 1e-12);
    }

    #[tokio::test]
    async fn list_closed_positions_newest_first_with_why() {
        let store = Store::open_temp().await.unwrap();
        let a = insert_open_fixture(&store).await;
        let b = insert_open_fixture(&store).await;
        close_with_sell(&store, a, "seatbelt").await;
        close_with_sell(&store, b, "metro").await;
        let rows = store.list_closed_positions(50).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, b);
        assert_eq!(rows[0].why, "metro");
        assert_eq!(rows[0].hold_secs, 30);
    }

    #[tokio::test]
    async fn mark_seeded_persists_and_never_clears() {
        let db = tempfile::NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let addr: alloy::primitives::Address = "0x00000000000000000000000000000000000000aa"
            .parse()
            .unwrap();

        let store = Store::connect(&url).await.unwrap();
        store.mark_wallet_seeded(addr).await.unwrap();
        let rows = store.list_wallets().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].address, addr);
        assert!(rows[0].seeded);
        drop(store);

        let store = Store::connect(&url).await.unwrap();
        let rows = store.list_wallets().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].seeded);

        store.mark_wallet_seeded(addr).await.unwrap();
        assert!(store.list_wallets().await.unwrap()[0].seeded);
    }

    #[tokio::test]
    async fn unknown_wallet_is_unseeded() {
        let store = Store::open_temp().await.unwrap();
        assert!(store.list_wallets().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn operator_defaults_persist_across_reconnect() {
        let db = tempfile::NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let empty = store.load_operator_defaults().await.unwrap();
        assert!((empty.size_eth - crate::entry::DEFAULT_ENTRY_ETH).abs() < 1e-12);
        assert!((empty.gas_gwei - crate::entry::DEFAULT_GAS_GWEI).abs() < 1e-12);

        store.save_size_eth(0.007).await.unwrap();
        store.save_gas_gwei(0.25).await.unwrap();
        drop(store);

        let store = Store::connect(&url).await.unwrap();
        let loaded = store.load_operator_defaults().await.unwrap();
        assert!((loaded.size_eth - 0.007).abs() < 1e-12);
        assert!((loaded.gas_gwei - 0.25).abs() < 1e-12);
    }
}
