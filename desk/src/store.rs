use crate::detect::{Candidate, PointerState};
use crate::runtime::RuntimeState;
use crate::types::{
    DetectSource, ExitMode, ExitProfile, GlobalDefaults, HopperConfig, HopperSource, PointerRole,
    Venue,
};
use alloy::primitives::{Address, B256, U256};
use anyhow::{anyhow, ensure, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Row, SqlitePool,
};
use std::str::FromStr;

const MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, Clone)]
pub struct StoredGlobals {
    pub armed: bool,
    pub killed: bool,
    pub defaults: GlobalDefaults,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionStatus {
    Open,
    Closed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionRecord {
    pub id: i64,
    pub token: Address,
    pub sender: Address,
    pub venue: Venue,
    pub pool_id: String,
    pub pool_key_json: String,
    pub detect_source: DetectSource,
    pub entry_tx: Option<String>,
    pub entry_price: f64,
    pub original_tokens: f64,
    pub remaining_tokens: f64,
    pub peak_price: f64,
    pub last_mark_price: f64,
    pub exit: ExitProfile,
    pub legs_fired: Vec<bool>,
    pub opened_at: DateTime<Utc>,
    pub status: PositionStatus,
    pub realized_pnl_eth: f64,
    pub manual_flat_requested: bool,
    pub manual_flat_reason: Option<String>,
    pub added: bool,
    pub pending_exit: Option<PendingExit>,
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
    pub requested_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewPosition {
    pub token: Address,
    pub sender: Address,
    pub venue: Venue,
    pub pool_id: String,
    pub pool_key_json: String,
    pub detect_source: DetectSource,
    pub entry_tx: Option<String>,
    pub entry_price: f64,
    pub original_tokens: f64,
    pub remaining_tokens: f64,
    pub peak_price: f64,
    pub last_mark_price: f64,
    pub exit: ExitProfile,
    pub legs_fired: Vec<bool>,
    pub opened_at: DateTime<Utc>,
    pub status: PositionStatus,
    pub realized_pnl_eth: f64,
    pub manual_flat_requested: bool,
    pub added: bool,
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
    /// `None` leaves the stored flag unchanged (race-safe peak updates).
    pub manual_flat_requested: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillSide {
    Buy,
    Sell,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewFill {
    pub position_id: i64,
    pub side: FillSide,
    pub tokens: f64,
    pub eth: f64,
    pub reason: Option<String>,
    pub tx_hash: Option<String>,
    pub at: DateTime<Utc>,
    pub day_utc: String,
    pub realized_pnl_eth_delta: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayStats {
    pub day_utc: String,
    pub realized_pnl_eth: f64,
    pub buys: i64,
    pub sells: i64,
    pub wins: i64,
    pub losses: i64,
    pub detect_misses: i64,
    pub buy_fails: i64,
}

#[derive(Debug, Clone)]
pub struct Store {
    pool: SqlitePool,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SmashCandidateRow {
    addr: String,
    from: String,
    wei: String,
    at_unix: i64,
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

    pub async fn load_globals(&self) -> Result<StoredGlobals> {
        let armed = self.meta_bool("armed").await?.unwrap_or(false);
        let killed = self.meta_bool("killed").await?.unwrap_or(false);
        let defaults = match self.meta_value("defaults_json").await? {
            Some(json) => serde_json::from_str(&json).context("parse defaults_json")?,
            None => GlobalDefaults::default(),
        };

        Ok(StoredGlobals {
            armed,
            killed,
            defaults,
        })
    }

    pub async fn save_globals(&self, globals: &StoredGlobals) -> Result<()> {
        self.set_meta("armed", bool_to_sqlite(globals.armed))
            .await?;
        self.set_meta("killed", bool_to_sqlite(globals.killed))
            .await?;
        self.set_meta(
            "defaults_json",
            serde_json::to_string(&globals.defaults).context("serialize defaults")?,
        )
        .await?;
        Ok(())
    }

    pub async fn load_pointers(&self) -> Result<Option<PointerState>> {
        let rows = sqlx::query("SELECT role, address FROM pointers")
            .fetch_all(&self.pool)
            .await
            .context("load pointers")?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut treasury = None;
        let mut operator = None;
        let mut helper = None;
        for row in rows {
            let role = row.get::<String, _>("role");
            let address = parse_address(&row.get::<String, _>("address"), "pointers.address")?;
            match role.as_str() {
                "treasury" => treasury = Some(address),
                "operator" => operator = Some(address),
                "helper" => helper = Some(address),
                _ => {}
            }
        }
        let (Some(treasury), Some(operator)) = (treasury, operator) else {
            return Ok(None);
        };
        Ok(Some(PointerState {
            treasury,
            operator,
            helper,
            candidate: self.load_smash_candidate().await?,
        }))
    }

    pub async fn save_smash_candidate(&self, candidate: Option<&Candidate>) -> Result<()> {
        match candidate {
            Some(candidate) => {
                let row = SmashCandidateRow {
                    addr: candidate.addr.to_string(),
                    from: candidate.from.to_string(),
                    wei: candidate.wei.to_string(),
                    at_unix: candidate.at_unix,
                };
                self.set_meta(
                    "smash_candidate",
                    serde_json::to_string(&row).context("serialize smash_candidate")?,
                )
                .await
            }
            None => {
                sqlx::query("DELETE FROM meta WHERE key = 'smash_candidate'")
                    .execute(&self.pool)
                    .await
                    .context("clear smash_candidate meta")?;
                Ok(())
            }
        }
    }

    pub async fn load_smash_candidate(&self) -> Result<Option<Candidate>> {
        let Some(json) = self.meta_value("smash_candidate").await? else {
            return Ok(None);
        };
        if json.is_empty() {
            return Ok(None);
        }
        let row: SmashCandidateRow = match serde_json::from_str(&json) {
            Ok(row) => row,
            Err(_) => return Ok(None),
        };
        let addr = match parse_address(&row.addr, "smash_candidate.addr") {
            Ok(addr) => addr,
            Err(_) => return Ok(None),
        };
        let from = match parse_address(&row.from, "smash_candidate.from") {
            Ok(from) => from,
            Err(_) => return Ok(None),
        };
        let wei = match U256::from_str_radix(&row.wei, 10) {
            Ok(wei) => wei,
            Err(_) => return Ok(None),
        };
        Ok(Some(Candidate {
            addr,
            from,
            wei,
            at_unix: row.at_unix,
        }))
    }

    pub async fn save_pointers(&self, pointers: &PointerState) -> Result<()> {
        self.upsert_pointer(PointerRole::Treasury, pointers.treasury)
            .await?;
        self.upsert_pointer(PointerRole::Operator, pointers.operator)
            .await?;
        if let Some(helper) = pointers.helper {
            self.upsert_pointer(PointerRole::Helper, helper).await?;
        } else {
            sqlx::query("DELETE FROM pointers WHERE role = 'helper'")
                .execute(&self.pool)
                .await
                .context("clear helper pointer")?;
        }
        Ok(())
    }

    pub async fn upsert_pointer(&self, role: PointerRole, address: Address) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO pointers (role, address, updated_at)
            VALUES (?, ?, ?)
            ON CONFLICT(role) DO UPDATE SET
              address = excluded.address,
              updated_at = excluded.updated_at
            "#,
        )
        .bind(role.as_str())
        .bind(address.to_string())
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await
        .context("upsert pointer")?;
        Ok(())
    }

    pub async fn list_hoppers(&self) -> Result<Vec<HopperConfig>> {
        let rows = sqlx::query(
            "SELECT address, enabled, buy_weth, gas_gwei, exit_json, mode, source, last_seen_unix, last_launch, chain FROM hoppers ORDER BY address",
        )
        .fetch_all(&self.pool)
        .await
        .context("list hoppers")?;

        rows.into_iter().map(hopper_from_row).collect()
    }

    pub async fn upsert_hopper(&self, hopper: &HopperConfig) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO hoppers (address, enabled, buy_weth, gas_gwei, exit_json, mode, source, last_seen_unix, last_launch, chain)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(address) DO UPDATE SET
              enabled = excluded.enabled,
              buy_weth = excluded.buy_weth,
              gas_gwei = excluded.gas_gwei,
              exit_json = excluded.exit_json,
              mode = excluded.mode,
              source = excluded.source,
              last_seen_unix = excluded.last_seen_unix,
              last_launch = excluded.last_launch,
              chain = excluded.chain
            "#,
        )
        .bind(hopper.address.to_string())
        .bind(bool_to_i64(hopper.enabled))
        .bind(hopper.buy_weth)
        .bind(hopper.gas_gwei)
        .bind(serde_json::to_string(&hopper.exit).context("serialize hopper exit")?)
        .bind(exit_mode_to_db(hopper.mode))
        .bind(hopper.source.as_str())
        .bind(hopper.last_seen_unix)
        .bind(hopper.last_launch.as_deref())
        .bind("rh")
        .execute(&self.pool)
        .await
        .context("upsert hopper")?;
        Ok(())
    }

    pub async fn set_hopper_enabled(&self, address: Address, enabled: bool) -> Result<()> {
        sqlx::query("UPDATE hoppers SET enabled = ? WHERE address = ?")
            .bind(bool_to_i64(enabled))
            .bind(address.to_string())
            .execute(&self.pool)
            .await
            .context("set hopper enabled")?;
        Ok(())
    }

    pub async fn touch_hopper(&self, address: Address, unix: i64) -> Result<()> {
        sqlx::query("UPDATE hoppers SET last_seen_unix = ? WHERE address = ?")
            .bind(unix)
            .bind(address.to_string())
            .execute(&self.pool)
            .await
            .context("touch hopper")?;
        Ok(())
    }

    pub async fn set_hopper_last_launch(&self, address: Address, last_launch: &str) -> Result<()> {
        sqlx::query("UPDATE hoppers SET last_launch = ? WHERE address = ?")
            .bind(last_launch)
            .bind(address.to_string())
            .execute(&self.pool)
            .await
            .context("set hopper last_launch")?;
        Ok(())
    }

    pub async fn delete_hopper(&self, address: Address) -> Result<()> {
        sqlx::query("DELETE FROM hoppers WHERE address = ?")
            .bind(address.to_string())
            .execute(&self.pool)
            .await
            .context("delete hopper")?;
        Ok(())
    }

    pub async fn set_all_hopper_buy_weth(&self, buy_weth: f64) -> Result<()> {
        sqlx::query("UPDATE hoppers SET buy_weth = ?")
            .bind(buy_weth)
            .execute(&self.pool)
            .await
            .context("update hopper buy_weth")?;
        Ok(())
    }

    pub async fn set_armed(&self, armed: bool) -> Result<()> {
        self.set_meta("armed", bool_to_sqlite(armed)).await
    }

    pub async fn set_killed(&self, killed: bool) -> Result<()> {
        self.set_meta("killed", bool_to_sqlite(killed)).await
    }

    pub async fn append_event(&self, kind: &str, message: &str) -> Result<()> {
        sqlx::query("INSERT INTO events (at, kind, message) VALUES (?, ?, ?)")
            .bind(Utc::now().to_rfc3339())
            .bind(kind)
            .bind(message)
            .execute(&self.pool)
            .await
            .context("append event")?;
        Ok(())
    }

    pub async fn list_events(&self, limit: i64) -> Result<Vec<(String, String, String)>> {
        let rows = sqlx::query("SELECT at, kind, message FROM events ORDER BY id DESC LIMIT ?")
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .context("list events")?;
        Ok(rows
            .into_iter()
            .map(|row| {
                (
                    row.get::<String, _>("at"),
                    row.get::<String, _>("kind"),
                    row.get::<String, _>("message"),
                )
            })
            .collect())
    }

    pub async fn list_events_for_day(
        &self,
        day_utc: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let rows = sqlx::query(
            "SELECT at, kind, message FROM events WHERE substr(at, 1, 10) = ? ORDER BY id DESC",
        )
        .bind(day_utc)
        .fetch_all(&self.pool)
        .await
        .context("list events for day")?;
        Ok(rows
            .into_iter()
            .map(|row| {
                (
                    row.get::<String, _>("at"),
                    row.get::<String, _>("kind"),
                    row.get::<String, _>("message"),
                )
            })
            .collect())
    }

    pub async fn insert_position(&self, position: &NewPosition) -> Result<i64> {
        insert_position_exec(&self.pool, position).await
    }

    /// Atomically insert a new position and its buy fill (+ day stats).
    pub async fn commit_buy_entry(&self, position: &NewPosition, fill: &NewFill) -> Result<i64> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin commit_buy_entry transaction")?;
        let position_id = insert_position_exec(&mut *tx, position).await?;
        let fill = NewFill {
            position_id,
            ..fill.clone()
        };
        record_fill_tx(&mut tx, &fill).await?;
        tx.commit()
            .await
            .context("commit commit_buy_entry transaction")?;
        Ok(position_id)
    }

    pub async fn list_open_positions(&self) -> Result<Vec<PositionRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT id, token, sender, venue, pool_id, pool_key_json, detect_source, entry_tx,
                   entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
                   exit_json, legs_fired_json, opened_at, status, realized_pnl_eth,
                   manual_flat_requested, added, pending_exit_tx_hash, pending_exit_nonce,
                   pending_exit_requested_tokens,
                   pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
                   pending_exit_weth_balance_before_wei,
                   pending_exit_confirmed_fill_tokens, pending_exit_confirmed_fill_eth,
                   pending_exit_reason, pending_exit_requested_at
            FROM positions
            WHERE status = 'open'
            ORDER BY opened_at ASC, id ASC
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .context("list open positions")?;

        rows.into_iter().map(position_from_row).collect()
    }

    pub async fn list_recent_positions(&self, limit: i64) -> Result<Vec<PositionRecord>> {
        let rows = sqlx::query(
            r#"
            SELECT id, token, sender, venue, pool_id, pool_key_json, detect_source, entry_tx,
                   entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
                   exit_json, legs_fired_json, opened_at, status, realized_pnl_eth,
                   manual_flat_requested, added, pending_exit_tx_hash, pending_exit_nonce,
                   pending_exit_requested_tokens,
                   pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
                   pending_exit_weth_balance_before_wei,
                   pending_exit_confirmed_fill_tokens, pending_exit_confirmed_fill_eth,
                   pending_exit_reason, pending_exit_requested_at
            FROM positions
            WHERE status != 'open'
            ORDER BY opened_at DESC, id DESC
            LIMIT ?
            "#,
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .context("list recent positions")?;

        rows.into_iter().map(position_from_row).collect()
    }

    pub async fn get_position(&self, id: i64) -> Result<Option<PositionRecord>> {
        let row = sqlx::query(
            r#"
            SELECT id, token, sender, venue, pool_id, pool_key_json, detect_source, entry_tx,
                   entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
                   exit_json, legs_fired_json, opened_at, status, realized_pnl_eth,
                   manual_flat_requested, added, pending_exit_tx_hash, pending_exit_nonce,
                   pending_exit_requested_tokens,
                   pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
                   pending_exit_weth_balance_before_wei,
                   pending_exit_confirmed_fill_tokens, pending_exit_confirmed_fill_eth,
                   pending_exit_reason, pending_exit_requested_at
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

    pub async fn update_position(&self, update: &PositionUpdate) -> Result<()> {
        update_position_exec(&self.pool, update).await
    }

    pub async fn request_manual_flat(&self, id: i64) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE positions
            SET manual_flat_requested = 1,
                pending_exit_reason = CASE
                    WHEN pending_exit_requested_tokens IS NULL THEN NULL
                    ELSE pending_exit_reason
                END
            WHERE id = ? AND status = 'open'
            "#,
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .context("request manual flat")?;
        Ok(())
    }

    pub async fn request_fade_flat(&self, id: i64) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE positions
            SET manual_flat_requested = 1,
                pending_exit_reason = CASE
                    WHEN pending_exit_requested_tokens IS NULL THEN 'fade'
                    ELSE pending_exit_reason
                END
            WHERE id = ? AND status = 'open'
            "#,
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .context("request fade flat")?;
        Ok(())
    }

    pub async fn request_dump_flat(&self, id: i64) -> Result<()> {
        sqlx::query(
            r#"
            UPDATE positions
            SET manual_flat_requested = 1,
                pending_exit_reason = CASE
                    WHEN pending_exit_requested_tokens IS NULL THEN 'dump'
                    ELSE pending_exit_reason
                END
            WHERE id = ? AND status = 'open'
            "#,
        )
        .bind(id)
        .execute(&self.pool)
        .await
        .context("request dump flat")?;
        Ok(())
    }

    pub async fn commit_add_fill(&self, id: i64, extra_tokens: f64, fill: &NewFill) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin commit_add_fill transaction")?;
        let result = sqlx::query(
            r#"
            UPDATE positions
            SET original_tokens = original_tokens + ?,
                remaining_tokens = remaining_tokens + ?,
                added = 1
            WHERE id = ? AND status = 'open' AND added = 0
            "#,
        )
        .bind(extra_tokens)
        .bind(extra_tokens)
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("apply add to position")?;
        ensure!(
            result.rows_affected() == 1,
            "add target is not an open unaugmented position"
        );
        record_fill_tx(&mut tx, fill).await?;
        tx.commit()
            .await
            .context("commit commit_add_fill transaction")?;
        Ok(())
    }

    pub async fn set_pending_exit(&self, id: i64, pending: &PendingExit) -> Result<()> {
        let result = sqlx::query(
            r#"
            UPDATE positions
            SET pending_exit_tx_hash = ?, pending_exit_nonce = ?,
                pending_exit_requested_tokens = ?,
                pending_exit_token_balance_before_wei = ?,
                pending_exit_native_balance_before_wei = ?,
                pending_exit_weth_balance_before_wei = ?,
                pending_exit_confirmed_fill_tokens = ?,
                pending_exit_confirmed_fill_eth = ?,
                pending_exit_reason = ?, pending_exit_requested_at = ?
            WHERE id = ? AND status = 'open'
            "#,
        )
        .bind(&pending.tx_hash)
        .bind(pending.nonce.map(|nonce| nonce as i64))
        .bind(pending.requested_tokens)
        .bind(&pending.token_balance_before_wei)
        .bind(&pending.native_balance_before_wei)
        .bind(&pending.weth_balance_before_wei)
        .bind(pending.confirmed_fill_tokens)
        .bind(pending.confirmed_fill_eth)
        .bind(&pending.reason)
        .bind(pending.requested_at.to_rfc3339())
        .bind(id)
        .execute(&self.pool)
        .await
        .context("set pending exit")?;
        ensure!(
            result.rows_affected() == 1,
            "pending exit target is not an open position"
        );
        Ok(())
    }

    pub async fn set_pending_exit_tx_hash(&self, id: i64, tx_hash: B256) -> Result<()> {
        let result = sqlx::query(
            r#"
            UPDATE positions
            SET pending_exit_tx_hash = ?
            WHERE id = ? AND status = 'open'
              AND pending_exit_requested_tokens IS NOT NULL
            "#,
        )
        .bind(tx_hash.to_string())
        .bind(id)
        .execute(&self.pool)
        .await
        .context("set pending exit transaction hash")?;
        ensure!(
            result.rows_affected() == 1,
            "pending exit intent missing while recording transaction hash"
        );
        Ok(())
    }

    pub async fn clear_pending_exit(&self, id: i64) -> Result<()> {
        clear_pending_exit_exec(&self.pool, id).await
    }

    /// Atomically update position state and record the sell fill (+ day stats).
    pub async fn commit_sell_fill(&self, update: &PositionUpdate, fill: &NewFill) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin commit_sell_fill transaction")?;
        if let Some(tx_hash) = fill.tx_hash.as_deref() {
            let existing_position_id =
                sqlx::query_scalar::<_, i64>("SELECT position_id FROM fills WHERE tx_hash = ?")
                    .bind(tx_hash)
                    .fetch_optional(&mut *tx)
                    .await
                    .context("check existing sell fill transaction hash")?;
            if let Some(existing_position_id) = existing_position_id {
                ensure!(
                    existing_position_id == fill.position_id,
                    "transaction hash already recorded for another position"
                );
                clear_pending_exit_exec(&mut *tx, update.id).await?;
                tx.commit()
                    .await
                    .context("commit idempotent commit_sell_fill transaction")?;
                return Ok(());
            }
        }
        update_position_exec(&mut *tx, update).await?;
        clear_pending_exit_exec(&mut *tx, update.id).await?;
        record_fill_tx(&mut tx, fill).await?;
        tx.commit()
            .await
            .context("commit commit_sell_fill transaction")?;
        Ok(())
    }

    pub async fn record_fill(&self, fill: &NewFill) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin record_fill transaction")?;
        record_fill_tx(&mut tx, fill).await?;
        tx.commit()
            .await
            .context("commit record_fill transaction")?;
        Ok(())
    }

    pub async fn increment_buy_fails(&self, day_utc: &str) -> Result<()> {
        self.ensure_day(day_utc).await?;
        sqlx::query(
            r#"
            UPDATE day_stats
            SET buy_fails = buy_fails + 1
            WHERE day_utc = ?
            "#,
        )
        .bind(day_utc)
        .execute(&self.pool)
        .await
        .context("increment buy_fails")?;
        Ok(())
    }

    pub async fn increment_detect_misses(&self, day_utc: &str) -> Result<()> {
        self.ensure_day(day_utc).await?;
        sqlx::query(
            r#"
            UPDATE day_stats
            SET detect_misses = detect_misses + 1
            WHERE day_utc = ?
            "#,
        )
        .bind(day_utc)
        .execute(&self.pool)
        .await
        .context("increment detect_misses")?;
        Ok(())
    }

    pub async fn get_day_stats_optional(&self, day_utc: &str) -> Result<Option<DayStats>> {
        let row = sqlx::query(
            r#"
            SELECT day_utc, realized_pnl_eth, buys, sells, wins, losses, detect_misses, buy_fails
            FROM day_stats
            WHERE day_utc = ?
            "#,
        )
        .bind(day_utc)
        .fetch_optional(&self.pool)
        .await
        .context("load day stats")?;

        row.map(day_stats_from_row).transpose()
    }

    pub async fn roll_day_if_needed(&self) -> Result<()> {
        let today = today_utc();
        self.ensure_day(&today).await?;

        let cutoff = (Utc::now().date_naive() - chrono::Duration::days(29))
            .format("%F")
            .to_string();
        sqlx::query("DELETE FROM day_stats WHERE day_utc < ?")
            .bind(cutoff)
            .execute(&self.pool)
            .await
            .context("trim old day_stats rows")?;
        Ok(())
    }

    pub async fn avg_hold_secs_for_day(&self, day_utc: &str) -> Result<Option<f64>> {
        let row = sqlx::query(
            r#"
            SELECT AVG(
              CAST(
                (strftime('%s', close_fill.at) - strftime('%s', p.opened_at))
                AS REAL
              )
            ) AS avg_hold
            FROM positions p
            INNER JOIN fills close_fill ON close_fill.position_id = p.id
            WHERE p.status = 'closed'
              AND close_fill.side = 'sell'
              AND close_fill.day_utc = ?
              AND close_fill.at = (
                SELECT MAX(f2.at) FROM fills f2
                WHERE f2.position_id = p.id AND f2.side = 'sell'
              )
            "#,
        )
        .bind(day_utc)
        .fetch_optional(&self.pool)
        .await
        .context("avg hold secs for day")?;

        Ok(row.and_then(|row| row.get::<Option<f64>, _>("avg_hold")))
    }

    async fn ensure_day(&self, day_utc: &str) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO day_stats (day_utc)
            VALUES (?)
            ON CONFLICT(day_utc) DO NOTHING
            "#,
        )
        .bind(day_utc)
        .execute(&self.pool)
        .await
        .with_context(|| format!("ensure day_stats row for {day_utc}"))?;
        Ok(())
    }

    pub async fn smash_watermark(&self) -> Result<Option<i64>> {
        match self.meta_value("smash_watermark").await? {
            Some(value) => value.parse().map(Some).context("parse smash_watermark"),
            None => Ok(None),
        }
    }

    pub async fn set_smash_watermark(&self, unix: i64) -> Result<()> {
        self.set_meta("smash_watermark", unix.to_string()).await
    }

    async fn meta_value(&self, key: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM meta WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .with_context(|| format!("load meta key {key}"))?;
        Ok(row.map(|row| row.get::<String, _>("value")))
    }

    async fn meta_bool(&self, key: &str) -> Result<Option<bool>> {
        self.meta_value(key)
            .await?
            .map(|value| parse_sqlite_bool(&value))
            .transpose()
    }

    pub(crate) async fn set_meta(&self, key: &str, value: String) -> Result<()> {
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
}

pub async fn persist_smash_event(store: &Store, candidate: &Candidate) -> Result<()> {
    store.save_smash_candidate(Some(candidate)).await?;
    let watermark = candidate.at_unix.max(Utc::now().timestamp());
    store.set_smash_watermark(watermark).await?;
    Ok(())
}

pub async fn persist_candidate_after_promote(store: &Store, runtime: &RuntimeState) -> Result<()> {
    store
        .save_smash_candidate(runtime.snapshot().pointers.candidate.as_ref())
        .await?;
    Ok(())
}

impl PositionStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

impl FillSide {
    fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
        }
    }
}

fn bool_to_i64(value: bool) -> i64 {
    if value {
        1
    } else {
        0
    }
}

fn bool_to_sqlite(value: bool) -> String {
    bool_to_i64(value).to_string()
}

fn parse_sqlite_bool(value: &str) -> Result<bool> {
    match value {
        "1" | "true" | "TRUE" => Ok(true),
        "0" | "false" | "FALSE" => Ok(false),
        other => Err(anyhow!("invalid sqlite bool: {other}")),
    }
}

fn parse_address(value: &str, field: &str) -> Result<Address> {
    value
        .parse()
        .with_context(|| format!("invalid address in {field}: {value}"))
}

fn parse_detect_source(value: &str) -> Result<DetectSource> {
    match value {
        "feed" => Ok(DetectSource::Feed),
        "rpc" => Ok(DetectSource::Rpc),
        other => Err(anyhow!("invalid detect_source: {other}")),
    }
}

fn exit_mode_to_db(mode: ExitMode) -> &'static str {
    match mode {
        ExitMode::Custom => "custom",
        ExitMode::Scalp => "scalp",
        ExitMode::Trim => "trim",
        ExitMode::Hybrid => "hybrid",
        ExitMode::Runner => "runner",
    }
}

fn exit_mode_from_db(raw: &str) -> Result<ExitMode> {
    match raw {
        "custom" => Ok(ExitMode::Custom),
        "scalp" => Ok(ExitMode::Scalp),
        "trim" => Ok(ExitMode::Trim),
        "hybrid" => Ok(ExitMode::Hybrid),
        "runner" => Ok(ExitMode::Runner),
        other => anyhow::bail!("invalid senders.mode: {other}"),
    }
}

fn parse_position_status(value: &str) -> Result<PositionStatus> {
    match value {
        "open" => Ok(PositionStatus::Open),
        "closed" => Ok(PositionStatus::Closed),
        other => Err(anyhow!("invalid position status: {other}")),
    }
}

fn hopper_source_from_db(raw: &str) -> HopperSource {
    match raw {
        "native" => HopperSource::Native,
        "leftover" => HopperSource::Leftover,
        "lifi" => HopperSource::Lifi,
        "relay" => HopperSource::Relay,
        "manual" => HopperSource::Manual,
        _ => HopperSource::Manual,
    }
}

fn hopper_from_row(row: sqlx::sqlite::SqliteRow) -> Result<HopperConfig> {
    Ok(HopperConfig {
        address: parse_address(&row.get::<String, _>("address"), "hoppers.address")?,
        enabled: row.get::<i64, _>("enabled") != 0,
        buy_weth: row.get("buy_weth"),
        gas_gwei: row.get("gas_gwei"),
        mode: exit_mode_from_db(&row.get::<String, _>("mode"))?,
        exit: serde_json::from_str(&row.get::<String, _>("exit_json"))
            .context("parse hoppers.exit_json")?,
        source: hopper_source_from_db(&row.get::<String, _>("source")),
        last_seen_unix: row.get("last_seen_unix"),
        last_launch: row.get("last_launch"),
    })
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
                requested_at: DateTime::parse_from_rfc3339(
                    &row.get::<Option<String>, _>("pending_exit_requested_at")
                        .ok_or_else(|| anyhow!("pending exit missing requested_at"))?,
                )
                .context("parse pending exit requested_at")?
                .with_timezone(&Utc),
            })
        })
        .transpose()?;
    Ok(PositionRecord {
        id: row.get("id"),
        token: parse_address(&row.get::<String, _>("token"), "positions.token")?,
        sender: parse_address(&row.get::<String, _>("sender"), "positions.sender")?,
        venue: Venue::from_db(&row.get::<String, _>("venue")).context("parse positions.venue")?,
        pool_id: row.get("pool_id"),
        pool_key_json: row.get("pool_key_json"),
        detect_source: parse_detect_source(&row.get::<String, _>("detect_source"))?,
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
        opened_at: DateTime::parse_from_rfc3339(&row.get::<String, _>("opened_at"))
            .context("parse positions.opened_at")?
            .with_timezone(&Utc),
        status: parse_position_status(&row.get::<String, _>("status"))?,
        realized_pnl_eth: row.get("realized_pnl_eth"),
        manual_flat_requested: row.get::<i64, _>("manual_flat_requested") != 0,
        manual_flat_reason: row.get("pending_exit_reason"),
        added: row.get::<i64, _>("added") != 0,
        pending_exit,
    })
}

fn day_stats_from_row(row: sqlx::sqlite::SqliteRow) -> Result<DayStats> {
    Ok(DayStats {
        day_utc: row.get("day_utc"),
        realized_pnl_eth: row.get("realized_pnl_eth"),
        buys: row.get("buys"),
        sells: row.get("sells"),
        wins: row.get("wins"),
        losses: row.get("losses"),
        detect_misses: row.get("detect_misses"),
        buy_fails: row.get("buy_fails"),
    })
}

fn today_utc() -> String {
    Utc::now().date_naive().format("%F").to_string()
}

async fn insert_position_exec<'e, E>(executor: E, position: &NewPosition) -> Result<i64>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let result = sqlx::query(
        r#"
        INSERT INTO positions (
          token, sender, venue, pool_id, pool_key_json, detect_source, entry_tx, entry_price,
          original_tokens, remaining_tokens, peak_price, last_mark_price, exit_json,
          legs_fired_json, opened_at, status, realized_pnl_eth, manual_flat_requested, added
        )
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(position.token.to_string())
    .bind(position.sender.to_string())
    .bind(position.venue.as_str())
    .bind(&position.pool_id)
    .bind(&position.pool_key_json)
    .bind(position.detect_source.as_str())
    .bind(&position.entry_tx)
    .bind(position.entry_price)
    .bind(position.original_tokens)
    .bind(position.remaining_tokens)
    .bind(position.peak_price)
    .bind(position.last_mark_price)
    .bind(serde_json::to_string(&position.exit).context("serialize position exit")?)
    .bind(serde_json::to_string(&position.legs_fired).context("serialize legs_fired")?)
    .bind(position.opened_at.to_rfc3339())
    .bind(position.status.as_str())
    .bind(position.realized_pnl_eth)
    .bind(bool_to_i64(position.manual_flat_requested))
    .bind(bool_to_i64(position.added))
    .execute(executor)
    .await
    .context("insert position")?;

    Ok(result.last_insert_rowid())
}

async fn update_position_exec<'e, E>(executor: E, update: &PositionUpdate) -> Result<()>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query(
        r#"
        UPDATE positions
        SET remaining_tokens = ?, peak_price = ?, last_mark_price = ?, exit_json = ?,
            legs_fired_json = ?, status = ?, realized_pnl_eth = ?,
            manual_flat_requested = COALESCE(?, manual_flat_requested)
        WHERE id = ?
        "#,
    )
    .bind(update.remaining_tokens)
    .bind(update.peak_price)
    .bind(update.last_mark_price)
    .bind(serde_json::to_string(&update.exit).context("serialize updated exit")?)
    .bind(serde_json::to_string(&update.legs_fired).context("serialize updated legs")?)
    .bind(update.status.as_str())
    .bind(update.realized_pnl_eth)
    .bind(update.manual_flat_requested.map(bool_to_i64))
    .bind(update.id)
    .execute(executor)
    .await
    .context("update position")?;
    Ok(())
}

async fn clear_pending_exit_exec<'e, E>(executor: E, id: i64) -> Result<()>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query(
        r#"
        UPDATE positions
        SET pending_exit_tx_hash = NULL, pending_exit_nonce = NULL,
            pending_exit_requested_tokens = NULL,
            pending_exit_token_balance_before_wei = NULL,
            pending_exit_native_balance_before_wei = NULL,
            pending_exit_weth_balance_before_wei = NULL,
            pending_exit_confirmed_fill_tokens = NULL,
            pending_exit_confirmed_fill_eth = NULL,
            pending_exit_reason = NULL, pending_exit_requested_at = NULL
        WHERE id = ?
        "#,
    )
    .bind(id)
    .execute(executor)
    .await
    .context("clear pending exit")?;
    Ok(())
}

async fn record_fill_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    fill: &NewFill,
) -> Result<()> {
    ensure_day_tx(tx, &fill.day_utc).await?;

    sqlx::query(
        r#"
        INSERT INTO fills (position_id, side, tokens, eth, reason, tx_hash, at, day_utc)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(fill.position_id)
    .bind(fill.side.as_str())
    .bind(fill.tokens)
    .bind(fill.eth)
    .bind(&fill.reason)
    .bind(&fill.tx_hash)
    .bind(fill.at.to_rfc3339())
    .bind(&fill.day_utc)
    .execute(&mut **tx)
    .await
    .context("insert fill")?;

    let buys = matches!(fill.side, FillSide::Buy) as i64;
    let sells = matches!(fill.side, FillSide::Sell) as i64;
    let wins = (matches!(fill.side, FillSide::Sell) && fill.realized_pnl_eth_delta > 0.0) as i64;
    let losses = (matches!(fill.side, FillSide::Sell) && fill.realized_pnl_eth_delta < 0.0) as i64;

    sqlx::query(
        r#"
        UPDATE day_stats
        SET realized_pnl_eth = realized_pnl_eth + ?,
            buys = buys + ?,
            sells = sells + ?,
            wins = wins + ?,
            losses = losses + ?
        WHERE day_utc = ?
        "#,
    )
    .bind(fill.realized_pnl_eth_delta)
    .bind(buys)
    .bind(sells)
    .bind(wins)
    .bind(losses)
    .bind(&fill.day_utc)
    .execute(&mut **tx)
    .await
    .context("update day stats for fill")?;
    Ok(())
}

async fn ensure_day_tx(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>, day_utc: &str) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO day_stats (day_utc)
        VALUES (?)
        ON CONFLICT(day_utc) DO NOTHING
        "#,
    )
    .bind(day_utc)
    .execute(&mut **tx)
    .await
    .with_context(|| format!("ensure day_stats row for {day_utc}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Candidate;
    use crate::runtime::RuntimeState;
    use crate::types::{
        default_exit_profile, exit_profile_for_mode, ExitMode, HopperConfig, HopperSource, Venue,
    };
    use alloy::primitives::{Address, U256};

    fn hoodie_candidate() -> Candidate {
        Candidate {
            addr: "0x03cf7fe0e59eba1e095c82acaa20d209521e4873"
                .parse()
                .unwrap(),
            from: "0x5131fa52e4021872cda908d251af4f17cfd46fbf"
                .parse()
                .unwrap(),
            wei: U256::from(43_999_998_886_160_000_000u128),
            at_unix: 1_787_210_621,
        }
    }

    fn seed_c715_pointers() -> PointerState {
        PointerState {
            treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
                .parse()
                .unwrap(),
            operator: "0xb3905acfca9b3ec3ca0b9745b75e1e11fe4b65bc"
                .parse()
                .unwrap(),
            helper: Some(
                "0x7b513d9f4f876b6292c3a6d6eede21af31192dd1"
                    .parse()
                    .unwrap(),
            ),
            candidate: None,
        }
    }

    #[tokio::test]
    async fn smash_candidate_round_trips_through_meta() {
        let store = Store::open_temp().await.unwrap();
        store.save_pointers(&seed_c715_pointers()).await.unwrap();
        let saved = hoodie_candidate();
        store.save_smash_candidate(Some(&saved)).await.unwrap();
        let loaded = store.load_pointers().await.unwrap().expect("pointers");
        assert_eq!(loaded.candidate.as_ref(), Some(&saved));
        store.save_smash_candidate(None).await.unwrap();
        let loaded = store.load_pointers().await.unwrap().expect("pointers");
        assert!(loaded.candidate.is_none());
    }

    #[tokio::test]
    async fn save_pointers_does_not_wipe_smash_candidate() {
        let store = Store::open_temp().await.unwrap();
        let mut pointers = seed_c715_pointers();
        store.save_pointers(&pointers).await.unwrap();
        store
            .save_smash_candidate(Some(&hoodie_candidate()))
            .await
            .unwrap();
        pointers.candidate = None;
        store.save_pointers(&pointers).await.unwrap();
        let loaded = store.load_pointers().await.unwrap().expect("pointers");
        assert_eq!(loaded.candidate.as_ref(), Some(&hoodie_candidate()));
    }

    #[tokio::test]
    async fn persist_smash_event_writes_meta() {
        let store = Store::open_temp().await.unwrap();
        store.save_pointers(&seed_c715_pointers()).await.unwrap();
        persist_smash_event(&store, &hoodie_candidate())
            .await
            .unwrap();
        assert_eq!(
            store.load_smash_candidate().await.unwrap().as_ref(),
            Some(&hoodie_candidate())
        );
    }

    #[tokio::test]
    async fn persist_candidate_after_promote_clears_meta() {
        let store = Store::open_temp().await.unwrap();
        store.save_pointers(&seed_c715_pointers()).await.unwrap();
        let runtime = RuntimeState::with_pointers(seed_c715_pointers());
        runtime.set_candidate(hoodie_candidate());
        persist_smash_event(&store, &hoodie_candidate())
            .await
            .unwrap();
        runtime.promote_pointer(
            PointerRole::Treasury,
            hoodie_candidate().addr,
        );
        persist_candidate_after_promote(&store, &runtime)
            .await
            .unwrap();
        assert!(store.load_smash_candidate().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn corrupt_smash_candidate_meta_is_none() {
        let store = Store::open_temp().await.unwrap();
        store.save_pointers(&seed_c715_pointers()).await.unwrap();
        store
            .set_meta("smash_candidate", "not-json".to_string())
            .await
            .unwrap();
        let loaded = store.load_pointers().await.unwrap().expect("pointers");
        assert!(loaded.candidate.is_none());
    }

    #[tokio::test]
    async fn pointer_round_trip_persists_treasury_operator_helper() {
        let store = Store::open_temp().await.unwrap();
        let pointers = PointerState {
            treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
                .parse()
                .unwrap(),
            operator: "0x62A89722B96991a8cE3cF98d877aBbCcc24208E7"
                .parse()
                .unwrap(),
            helper: Some(
                "0xAC166bAf1c8b6370bcfC236778F5796B72cb7968"
                    .parse()
                    .unwrap(),
            ),
            candidate: None,
        };
        store.save_pointers(&pointers).await.unwrap();
        let loaded = store.load_pointers().await.unwrap().expect("pointers");
        assert_eq!(loaded.treasury, pointers.treasury);
        assert_eq!(loaded.operator, pointers.operator);
        assert_eq!(loaded.helper, pointers.helper);

        let mut without_helper = pointers.clone();
        without_helper.helper = None;
        store.save_pointers(&without_helper).await.unwrap();
        let loaded = store.load_pointers().await.unwrap().expect("pointers");
        assert!(loaded.helper.is_none());
    }

    #[tokio::test]
    async fn dump_flat_sets_reason_on_open_position() {
        let store = Store::open_temp().await.unwrap();
        let id = insert_test_position(&store, "pool-dump").await;
        store.request_dump_flat(id).await.unwrap();
        let position = store.get_position(id).await.unwrap().unwrap();
        assert!(position.manual_flat_requested);
        assert_eq!(position.manual_flat_reason.as_deref(), Some("dump"));
    }

    #[tokio::test]
    async fn paste_hopper_lands_in_runtime_hot_set() {
        let store = Store::open_temp().await.unwrap();
        let runtime = RuntimeState::load_from_store(&store).await.unwrap();
        let addr: Address = "0x9d09d20b9a0a2e3110f49c28baaf7cf7efe6c6ac"
            .parse()
            .unwrap();
        store
            .upsert_hopper(&HopperConfig {
                address: addr,
                enabled: true,
                buy_weth: 0.003,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: HopperSource::Manual,
                last_seen_unix: chrono::Utc::now().timestamp(),
                last_launch: None,
            })
            .await
            .unwrap();
        runtime.reload_from_store(&store).await.unwrap();
        let snap = runtime.snapshot();
        assert!(snap
            .hot_set
            .is_hot(addr, chrono::Utc::now().timestamp(), snap.defaults.ttl_secs));
    }

    #[tokio::test]
    async fn boot_armed_is_false_and_defaults_buy_weth_is_0_003() {
        let store = Store::open_temp().await.unwrap();
        let globals = store.load_globals().await.unwrap();
        assert!(!globals.armed);
        assert!((globals.defaults.buy_weth - 0.003).abs() < 1e-12);
    }

    #[tokio::test]
    async fn hopper_round_trip_and_armed_flag_persist() {
        let store = Store::open_temp().await.unwrap();

        let hopper = HopperConfig {
            address: "0x2222222222222222222222222222222222222222"
                .parse()
                .unwrap(),
            enabled: true,
            buy_weth: 0.25,
            gas_gwei: Some(0.15),
            mode: ExitMode::Scalp,
            exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
            source: HopperSource::Manual,
            last_seen_unix: chrono::Utc::now().timestamp(),
            last_launch: None,
        };

        store.upsert_hopper(&hopper).await.unwrap();

        let hoppers = store.list_hoppers().await.unwrap();
        assert_eq!(hoppers.len(), 1);
        assert_eq!(hoppers[0].address, hopper.address);
        assert!((hoppers[0].buy_weth - hopper.buy_weth).abs() < 1e-9);
        assert_eq!(hoppers[0].mode, ExitMode::Scalp);
        assert_eq!(hoppers[0].exit, hopper.exit);

        store.set_armed(false).await.unwrap();

        let globals = store.load_globals().await.unwrap();
        assert!(!globals.armed);
        assert!(!globals.killed);
    }

    #[tokio::test]
    async fn peak_update_does_not_clear_manual_flat_request() {
        let store = Store::open_temp().await.unwrap();

        let position_id = store
            .insert_position(&NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: "0x2222222222222222222222222222222222222222"
                    .parse()
                    .unwrap(),
                venue: Venue::Instant,
                pool_id: "pool-1".to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: crate::types::DetectSource::Feed,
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
                added: false,
            })
            .await
            .unwrap();

        store.request_manual_flat(position_id).await.unwrap();
        store
            .update_position(&PositionUpdate {
                id: position_id,
                remaining_tokens: 10.0,
                peak_price: 1.25,
                last_mark_price: 1.1,
                exit: default_exit_profile(),
                legs_fired: vec![false, false],
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: None,
            })
            .await
            .unwrap();

        let position = store.get_position(position_id).await.unwrap().unwrap();
        assert!(position.manual_flat_requested);
    }

    #[tokio::test]
    async fn pending_exit_round_trips_and_can_be_cleared() {
        let store = Store::open_temp().await.unwrap();
        let position_id = store
            .insert_position(&NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: "0x2222222222222222222222222222222222222222"
                    .parse()
                    .unwrap(),
                venue: Venue::Instant,
                pool_id: "pool-pending".to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: crate::types::DetectSource::Feed,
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
                added: false,
            })
            .await
            .unwrap();
        let pending = PendingExit {
            tx_hash: Some(format!("0x{:064x}", 9)),
            nonce: Some(7),
            requested_tokens: 5.0,
            token_balance_before_wei: "10000000000000000000".to_owned(),
            native_balance_before_wei: "1000000000000000000".to_owned(),
            weth_balance_before_wei: "0".to_owned(),
            confirmed_fill_tokens: None,
            confirmed_fill_eth: None,
            reason: "tp_leg:0".to_owned(),
            requested_at: Utc::now(),
        };

        store.set_pending_exit(position_id, &pending).await.unwrap();
        assert_eq!(
            store
                .get_position(position_id)
                .await
                .unwrap()
                .unwrap()
                .pending_exit,
            Some(pending)
        );

        store.clear_pending_exit(position_id).await.unwrap();
        assert!(store
            .get_position(position_id)
            .await
            .unwrap()
            .unwrap()
            .pending_exit
            .is_none());
    }

    #[tokio::test]
    async fn failed_sell_commit_preserves_confirmed_pending_exit() {
        let store = Store::open_temp().await.unwrap();
        let position_id = insert_test_position(&store, "pool-failed-sell").await;
        let pending = test_confirmed_pending_exit();
        store.set_pending_exit(position_id, &pending).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER fail_sell_fill BEFORE INSERT ON fills \
             WHEN NEW.side = 'sell' BEGIN SELECT RAISE(FAIL, 'sell failpoint'); END",
        )
        .execute(&store.pool)
        .await
        .unwrap();

        let result = store
            .commit_sell_fill(
                &test_partial_sell_update(position_id),
                &test_partial_sell_fill(position_id),
            )
            .await;

        assert!(result.is_err());
        let position = store.get_position(position_id).await.unwrap().unwrap();
        assert_eq!(position.remaining_tokens, 10.0);
        assert_eq!(position.pending_exit, Some(pending));
    }

    #[tokio::test]
    async fn commit_sell_fill_is_idempotent_by_transaction_hash() {
        let store = Store::open_temp().await.unwrap();
        let position_id = insert_test_position(&store, "pool-idempotent-sell").await;
        let update = test_partial_sell_update(position_id);
        let fill = test_partial_sell_fill(position_id);

        store
            .set_pending_exit(position_id, &test_confirmed_pending_exit())
            .await
            .unwrap();
        store.commit_sell_fill(&update, &fill).await.unwrap();
        store
            .set_pending_exit(position_id, &test_confirmed_pending_exit())
            .await
            .unwrap();
        store.commit_sell_fill(&update, &fill).await.unwrap();

        let position = store.get_position(position_id).await.unwrap().unwrap();
        assert_eq!(position.remaining_tokens, 5.0);
        assert!(position.pending_exit.is_none());
        let stats = store
            .get_day_stats_optional("2026-08-12")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stats.sells, 1);
        assert_eq!(stats.realized_pnl_eth, 1.0);
    }

    #[tokio::test]
    async fn increment_detect_misses_updates_day_stats() {
        let store = Store::open_temp().await.unwrap();
        store.increment_detect_misses("2026-08-12").await.unwrap();

        let stats = store
            .get_day_stats_optional("2026-08-12")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stats.detect_misses, 1);
    }

    async fn insert_test_position(store: &Store, pool_id: &str) -> i64 {
        store
            .insert_position(&NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: "0x2222222222222222222222222222222222222222"
                    .parse()
                    .unwrap(),
                venue: Venue::Instant,
                pool_id: pool_id.to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: crate::types::DetectSource::Feed,
                entry_tx: None,
                entry_price: 0.2,
                original_tokens: 10.0,
                remaining_tokens: 10.0,
                peak_price: 0.3,
                last_mark_price: 0.25,
                exit: default_exit_profile(),
                legs_fired: vec![false, false],
                opened_at: Utc::now(),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
                added: false,
            })
            .await
            .unwrap()
    }

    fn test_confirmed_pending_exit() -> PendingExit {
        PendingExit {
            tx_hash: Some(format!("0x{:064x}", 11)),
            nonce: Some(7),
            requested_tokens: 5.0,
            token_balance_before_wei: "10000000000000000000".to_owned(),
            native_balance_before_wei: "1000000000000000000".to_owned(),
            weth_balance_before_wei: "0".to_owned(),
            confirmed_fill_tokens: Some(5.0),
            confirmed_fill_eth: Some(2.0),
            reason: "tp_leg:0".to_owned(),
            requested_at: Utc::now(),
        }
    }

    fn test_partial_sell_update(position_id: i64) -> PositionUpdate {
        PositionUpdate {
            id: position_id,
            remaining_tokens: 5.0,
            peak_price: 0.3,
            last_mark_price: 0.25,
            exit: default_exit_profile(),
            legs_fired: vec![true, false],
            status: PositionStatus::Open,
            realized_pnl_eth: 1.0,
            manual_flat_requested: None,
        }
    }

    fn test_partial_sell_fill(position_id: i64) -> NewFill {
        NewFill {
            position_id,
            side: FillSide::Sell,
            tokens: 5.0,
            eth: 2.0,
            reason: Some("tp_leg".to_owned()),
            tx_hash: Some(format!("0x{:064x}", 11)),
            at: Utc::now(),
            day_utc: "2026-08-12".to_owned(),
            realized_pnl_eth_delta: 1.0,
        }
    }
}
