use crate::types::{
    CallbackSink, DetectSource, ExitMode, ExitProfile, GlobalDefaults, HopperRow, SenderConfig,
};
use alloy::primitives::{Address, B256};
use anyhow::{anyhow, ensure, Context, Result};
use chrono::{DateTime, Utc};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    Row, Sqlite, SqlitePool, Transaction,
};
use std::{collections::HashMap, str::FromStr};

const MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, Clone)]
pub struct StoredGlobals {
    pub armed: bool,
    pub killed: bool,
    pub defaults: GlobalDefaults,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletRecord {
    pub address: Address,
    pub enabled: bool,
    pub label: String,
    pub seeded: bool,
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
    pub wallet_address: Option<Address>,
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
    pub pending_exit: Option<PendingExit>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingExit {
    pub tx_hash: Option<String>,
    pub nonce: Option<u64>,
    pub requested_tokens: f64,
    pub token_balance_before_wei: String,
    pub native_balance_before_wei: String,
    pub confirmed_fill_tokens: Option<f64>,
    pub confirmed_fill_eth: Option<f64>,
    pub reason: String,
    pub requested_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewPosition {
    pub token: Address,
    pub sender: Address,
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

    pub async fn sync_wallets(&self, wallets: &[(Address, String)]) -> Result<()> {
        for (address, label) in wallets {
            sqlx::query(
                "INSERT INTO wallets (address, enabled, label) VALUES (?, 1, ?)
                 ON CONFLICT(address) DO UPDATE SET label = excluded.label",
            )
            .bind(address.to_string())
            .bind(label)
            .execute(&self.pool)
            .await
            .context("sync wallet")?;
        }
        Ok(())
    }

    pub async fn mark_wallet_seeded(&self, address: Address) -> Result<()> {
        sqlx::query("UPDATE wallets SET seeded = 1 WHERE address = ?")
            .bind(address.to_string())
            .execute(&self.pool)
            .await
            .context("mark wallet seeded")?;
        Ok(())
    }

    pub async fn list_wallets(&self) -> Result<Vec<WalletRecord>> {
        let rows =
            sqlx::query("SELECT address, enabled, label, seeded FROM wallets ORDER BY rowid")
                .fetch_all(&self.pool)
                .await
                .context("list wallets")?;
        rows.into_iter()
            .map(|row| {
                Ok(WalletRecord {
                    address: row
                        .try_get::<String, _>("address")?
                        .parse()
                        .context("parse wallet address")?,
                    enabled: row.try_get::<i64, _>("enabled")? != 0,
                    label: row.try_get("label")?,
                    seeded: row.try_get::<i64, _>("seeded")? != 0,
                })
            })
            .collect()
    }

    pub async fn set_wallet_enabled(&self, address: Address, enabled: bool) -> Result<bool> {
        let result = sqlx::query("UPDATE wallets SET enabled = ? WHERE address = ?")
            .bind(if enabled { 1 } else { 0 })
            .bind(address.to_string())
            .execute(&self.pool)
            .await
            .context("set wallet enabled")?;
        Ok(result.rows_affected() == 1)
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

    pub async fn list_senders(&self) -> Result<Vec<SenderConfig>> {
        let rows = sqlx::query(
            "SELECT address, enabled, buy_weth, gas_gwei, exit_json, mode, source, drip_from, drip_eth, last_event FROM senders ORDER BY address",
        )
        .fetch_all(&self.pool)
        .await
        .context("list senders")?;

        rows.into_iter().map(sender_from_row).collect()
    }

    pub async fn upsert_sender(&self, sender: &SenderConfig) -> Result<()> {
        upsert_sender_exec(&self.pool, sender).await?;
        Ok(())
    }

    pub async fn set_all_senders_buy_weth(&self, buy_weth: f64) -> Result<()> {
        sqlx::query("UPDATE senders SET buy_weth = ? WHERE source != 'callback'")
            .bind(buy_weth)
            .execute(&self.pool)
            .await
            .context("set all senders buy_weth")?;
        Ok(())
    }

    pub async fn delete_sender(&self, address: Address) -> Result<()> {
        sqlx::query("DELETE FROM senders WHERE address = ?")
            .bind(address.to_string())
            .execute(&self.pool)
            .await
            .context("delete sender")?;
        Ok(())
    }

    pub async fn set_sender_armed_at(
        &self,
        address: Address,
        armed_at: DateTime<Utc>,
    ) -> Result<()> {
        set_sender_armed_at_exec(&self.pool, address, armed_at).await?;
        Ok(())
    }

    pub async fn set_armed(&self, armed: bool) -> Result<()> {
        self.set_meta("armed", bool_to_sqlite(armed)).await
    }

    pub async fn set_killed(&self, killed: bool) -> Result<()> {
        self.set_meta("killed", bool_to_sqlite(killed)).await
    }

    pub async fn list_treasuries(&self) -> Result<Vec<crate::types::TreasuryConfig>> {
        let rows = sqlx::query(
            "SELECT address, enabled, label, last_out_at, last_out_eth, last_out_to FROM treasuries ORDER BY label",
        )
            .fetch_all(&self.pool)
            .await
            .context("list treasuries")?;
        rows.into_iter()
            .map(|row| {
                Ok(crate::types::TreasuryConfig {
                    address: parse_address(&row.get::<String, _>("address"), "treasuries.address")?,
                    enabled: row.get::<i64, _>("enabled") != 0,
                    label: row.get("label"),
                    last_out_at: parse_opt_rfc3339(
                        row.get::<Option<String>, _>("last_out_at"),
                        "treasuries.last_out_at",
                    )?,
                    last_out_eth: row.get("last_out_eth"),
                    last_out_to: parse_opt_address(
                        row.get::<Option<String>, _>("last_out_to"),
                        "treasuries.last_out_to",
                    )?,
                })
            })
            .collect()
    }

    pub async fn record_hub_last_out(&self, from: Address, to: Address, eth: f64) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE treasuries SET last_out_at = ?, last_out_eth = ?, last_out_to = ? WHERE address = ?",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(eth)
        .bind(to.to_string())
        .bind(from.to_string())
        .execute(&self.pool)
        .await
        .context("record treasury last out")?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn upsert_treasury(&self, t: &crate::types::TreasuryConfig) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO treasuries (address, enabled, label) VALUES (?, ?, ?)
            ON CONFLICT(address) DO UPDATE SET enabled = excluded.enabled, label = excluded.label
            "#,
        )
        .bind(t.address.to_string())
        .bind(bool_to_i64(t.enabled))
        .bind(&t.label)
        .execute(&self.pool)
        .await
        .context("upsert treasury")?;
        Ok(())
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
        self.list_events_filtered(None, limit).await
    }

    pub async fn list_events_filtered(
        &self,
        kind: Option<&str>,
        limit: i64,
    ) -> Result<Vec<(String, String, String)>> {
        let rows = if let Some(kind) = kind {
            sqlx::query(
                "SELECT at, kind, message FROM events WHERE kind = ? ORDER BY id DESC LIMIT ?",
            )
            .bind(kind)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .context("list events by kind")?
        } else {
            sqlx::query("SELECT at, kind, message FROM events ORDER BY id DESC LIMIT ?")
                .bind(limit)
                .fetch_all(&self.pool)
                .await
                .context("list events")?
        };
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

    pub async fn last_sell_fills(
        &self,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, (Option<String>, Option<String>, String)>> {
        let mut out = std::collections::HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        let list = ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT position_id, reason, tx_hash, at FROM fills WHERE side = 'sell' AND position_id IN ({list}) ORDER BY id DESC"
        );
        let rows = sqlx::query(&sql)
            .fetch_all(&self.pool)
            .await
            .context("last sell fills")?;
        for row in rows {
            let id: i64 = row.get("position_id");
            out.entry(id)
                .or_insert((row.get("reason"), row.get("tx_hash"), row.get("at")));
        }
        Ok(out)
    }

    pub async fn auto_arm_from_drips(&self) -> Result<bool> {
        Ok(self.meta_bool("auto_arm_from_drips").await?.unwrap_or(true))
    }

    pub async fn set_auto_arm_from_drips(&self, v: bool) -> Result<()> {
        self.set_meta("auto_arm_from_drips", bool_to_sqlite(v))
            .await
    }

    pub async fn copy_leftover(&self) -> Result<bool> {
        Ok(self.meta_bool("copy_leftover").await?.unwrap_or(true))
    }

    pub async fn set_copy_leftover(&self, v: bool) -> Result<()> {
        self.set_meta("copy_leftover", bool_to_sqlite(v)).await
    }

    pub async fn copy_callback(&self) -> Result<bool> {
        Ok(self.meta_bool("copy_callback").await?.unwrap_or(true))
    }

    pub async fn set_copy_callback(&self, v: bool) -> Result<()> {
        self.set_meta("copy_callback", bool_to_sqlite(v)).await
    }

    pub async fn seed_if_empty(&self) -> Result<()> {
        let tn: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM treasuries")
            .fetch_one(&self.pool)
            .await?;
        if tn == 0 {
            for (addr, label) in [
                ("0xa37e33748b54a8bf6b2cbd15f81cf6041c9e7e43", "a37e"),
                ("0xecb429d40bde67bac0f3c8806e5a0f402134eb72", "ecb429"),
                ("0x5af2f44ef5714233890efca9c350514749e2b72b", "5af2"),
                ("0x83b57a5694d28978723c08a5e8d1359f32167e93", "83b57"),
                ("0xe1ac2d5200333b9b01602726d3172832aaaaaa8a", "e1ac"),
            ] {
                self.upsert_treasury(&crate::types::TreasuryConfig {
                    address: addr.parse()?,
                    enabled: true,
                    label: label.to_string(),
                    last_out_at: None,
                    last_out_eth: None,
                    last_out_to: None,
                })
                .await?;
            }
        }
        self.seed_callback_sinks().await?;
        Ok(())
    }

    pub async fn seed_callback_sinks(&self) -> Result<()> {
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM callback_sinks")
            .fetch_one(&self.pool)
            .await?;
        if n > 0 {
            return Ok(());
        }
        for (address, label) in [
            ("0x0048236efc26147a1f1f61512495f9ad6a9161db", "0048236e"),
            ("0x519ff29f70d0709ed1525bc6bb74c368a46bc87a", "519ff29f"),
            ("0x17258d70086afccc54a6c319b6448eed9dd2f633", "17258d70"),
            ("0x323ebaf19eea93701e1930fbea2f43ca379176cd", "323ebaf1"),
        ] {
            self.upsert_callback_sink(&CallbackSink {
                address: address.parse()?,
                enabled: true,
                label: label.to_string(),
            })
            .await?;
        }
        Ok(())
    }

    pub async fn list_callback_sinks(&self) -> Result<Vec<CallbackSink>> {
        let rows = sqlx::query("SELECT address, enabled, label FROM callback_sinks ORDER BY label")
            .fetch_all(&self.pool)
            .await
            .context("list callback_sinks")?;
        rows.into_iter()
            .map(|row| {
                Ok(CallbackSink {
                    address: parse_address(
                        &row.get::<String, _>("address"),
                        "callback_sinks.address",
                    )?,
                    enabled: row.get::<i64, _>("enabled") != 0,
                    label: row.get("label"),
                })
            })
            .collect()
    }

    pub async fn upsert_callback_sink(&self, sink: &CallbackSink) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO callback_sinks (address, enabled, label) VALUES (?, ?, ?)
            ON CONFLICT(address) DO UPDATE SET enabled = excluded.enabled, label = excluded.label
            "#,
        )
        .bind(sink.address.to_string())
        .bind(bool_to_i64(sink.enabled))
        .bind(&sink.label)
        .execute(&self.pool)
        .await
        .context("upsert callback_sink")?;
        Ok(())
    }

    pub async fn disable_callback_leader(
        &self,
        address: Address,
        last_event: &str,
    ) -> Result<bool> {
        let result =
            sqlx::query("UPDATE senders SET enabled = 0, last_event = ? WHERE address = ?")
                .bind(last_event)
                .bind(address.to_string())
                .execute(&self.pool)
                .await
                .context("disable callback leader")?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn sync_desk_treasuries(&self) -> Result<()> {
        use crate::detect::{ecb429, spinner};
        self.seed_callback_sinks().await?;
        for address in crate::detect::never_arm() {
            self.delete_hopper(address).await?;
        }

        self.upsert_treasury(&crate::types::TreasuryConfig {
            address: spinner(),
            enabled: true,
            label: "spinner".to_string(),
            last_out_at: None,
            last_out_eth: None,
            last_out_to: None,
        })
        .await?;
        self.upsert_treasury(&crate::types::TreasuryConfig {
            address: ecb429(),
            enabled: true,
            label: "ecb429".to_string(),
            last_out_at: None,
            last_out_eth: None,
            last_out_to: None,
        })
        .await?;

        for label in ["a37e", "83b57", "e1ac", "5af2"] {
            sqlx::query("UPDATE treasuries SET enabled = 0 WHERE label = ?")
                .bind(label)
                .execute(&self.pool)
                .await
                .with_context(|| format!("disable treasury label {label}"))?;
        }

        for addr in [
            "0xf2081e1d5e657d63f913f2dfea597a348d4ac239",
            "0x4e75fa856209c84abf47f5afbb2d4e06dc75dad8",
        ] {
            sqlx::query("UPDATE senders SET enabled = 0 WHERE lower(address) = lower(?)")
                .bind(addr)
                .execute(&self.pool)
                .await
                .with_context(|| format!("disable operator sender {addr}"))?;
        }
        Ok(())
    }

    pub async fn upsert_hopper(
        &self,
        address: Address,
        via: &str,
        drip_eth: f64,
        inherit_mode: Option<ExitMode>,
    ) -> Result<()> {
        sqlx::query(
            r#"
            INSERT INTO hoppers (address, via, drip_eth, inherit_mode, created_at)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(address) DO UPDATE SET
              via = excluded.via,
              drip_eth = excluded.drip_eth,
              inherit_mode = excluded.inherit_mode
            "#,
        )
        .bind(address.to_string())
        .bind(via)
        .bind(drip_eth)
        .bind(inherit_mode.map(exit_mode_to_db))
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await
        .context("upsert hopper")?;
        Ok(())
    }

    pub async fn list_hoppers(&self) -> Result<Vec<HopperRow>> {
        let rows = sqlx::query(
            "SELECT address, via, drip_eth, inherit_mode, created_at FROM hoppers ORDER BY address",
        )
        .fetch_all(&self.pool)
        .await
        .context("list hoppers")?;

        rows.into_iter().map(hopper_from_row).collect()
    }

    pub async fn get_hopper(&self, address: Address) -> Result<Option<HopperRow>> {
        let row = sqlx::query(
            "SELECT address, via, drip_eth, inherit_mode, created_at FROM hoppers WHERE address = ?",
        )
        .bind(address.to_string())
        .fetch_optional(&self.pool)
        .await
        .context("get hopper")?;
        row.map(hopper_from_row).transpose()
    }

    pub async fn set_sender_enabled(&self, address: Address, enabled: bool) -> Result<bool> {
        let result = set_sender_enabled_exec(&self.pool, address, enabled).await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn reenable_drip_leader_metadata(
        &self,
        address: Address,
        from: Address,
        eth: f64,
        last_event: &str,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE senders SET enabled = 1, drip_from = ?, drip_eth = ?, last_event = ? WHERE address = ? AND source != 'callback'",
        )
        .bind(from.to_string())
        .bind(eth)
        .bind(last_event)
        .bind(address.to_string())
        .execute(&self.pool)
        .await
        .context("reenable drip leader metadata")?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn arm_sender_cutover(
        &self,
        sender: &SenderConfig,
        parent_to_disable: Option<Address>,
        armed_at: DateTime<Utc>,
    ) -> Result<()> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin arm_sender_cutover transaction")?;
        arm_sender_cutover_tx(&mut tx, sender, parent_to_disable, armed_at).await?;
        tx.commit()
            .await
            .context("commit arm_sender_cutover transaction")?;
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

    pub async fn stale_drip_leaders(&self, cutoff: DateTime<Utc>) -> Result<Vec<Address>> {
        let rows = sqlx::query(
            r#"
            SELECT s.address
            FROM senders s
            WHERE s.source = 'drip'
              AND s.enabled = 1
              AND s.armed_at IS NOT NULL
              AND s.armed_at < ?
              AND NOT EXISTS (
                SELECT 1 FROM positions p
                WHERE lower(p.sender) = lower(s.address)
                  AND p.opened_at >= s.armed_at
              )
            ORDER BY s.address
            "#,
        )
        .bind(cutoff.to_rfc3339())
        .fetch_all(&self.pool)
        .await
        .context("list stale drip leaders")?;

        rows.into_iter()
            .map(|row| parse_address(&row.get::<String, _>("address"), "senders.address"))
            .collect()
    }

    pub async fn disable_stale_drip_leaders(&self, now: DateTime<Utc>) -> Result<usize> {
        let cutoff = now - chrono::Duration::hours(48);
        let stale = self.stale_drip_leaders(cutoff).await?;
        let mut disabled = 0usize;
        for addr in stale {
            sqlx::query("UPDATE senders SET enabled = 0 WHERE address = ?")
                .bind(addr.to_string())
                .execute(&self.pool)
                .await
                .context("disable stale drip leader")?;
            self.append_event("leader", &format!("stale disabled {addr}"))
                .await?;
            disabled += 1;
        }
        Ok(disabled)
    }

    pub async fn insert_position(&self, position: &NewPosition) -> Result<i64> {
        insert_position_exec(&self.pool, position, None).await
    }

    /// Atomically insert a new position and its buy fill (+ day stats).
    pub async fn commit_buy_entry(
        &self,
        position: &NewPosition,
        fill: &NewFill,
        wallet_address: Address,
    ) -> Result<i64> {
        let mut tx = self
            .pool
            .begin()
            .await
            .context("begin commit_buy_entry transaction")?;
        let position_id = insert_position_exec(&mut *tx, position, Some(wallet_address)).await?;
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
            SELECT id, token, sender, wallet_address, pool_id, pool_key_json, detect_source, entry_tx,
                   entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
                   exit_json, legs_fired_json, opened_at, status, realized_pnl_eth,
                   manual_flat_requested, pending_exit_tx_hash, pending_exit_nonce,
                   pending_exit_requested_tokens,
                   pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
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
            SELECT id, token, sender, wallet_address, pool_id, pool_key_json, detect_source, entry_tx,
                   entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
                   exit_json, legs_fired_json, opened_at, status, realized_pnl_eth,
                   manual_flat_requested, pending_exit_tx_hash, pending_exit_nonce,
                   pending_exit_requested_tokens,
                   pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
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
            SELECT id, token, sender, wallet_address, pool_id, pool_key_json, detect_source, entry_tx,
                   entry_price, original_tokens, remaining_tokens, peak_price, last_mark_price,
                   exit_json, legs_fired_json, opened_at, status, realized_pnl_eth,
                   manual_flat_requested, pending_exit_tx_hash, pending_exit_nonce,
                   pending_exit_requested_tokens,
                   pending_exit_token_balance_before_wei, pending_exit_native_balance_before_wei,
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

    pub async fn set_pending_exit(&self, id: i64, pending: &PendingExit) -> Result<()> {
        let result = sqlx::query(
            r#"
            UPDATE positions
            SET pending_exit_tx_hash = ?, pending_exit_nonce = ?,
                pending_exit_requested_tokens = ?,
                pending_exit_token_balance_before_wei = ?,
                pending_exit_native_balance_before_wei = ?,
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

    pub async fn wallet_day_pnl(
        &self,
        day: &str,
        wallet: Address,
        marks: &HashMap<Address, f64>,
    ) -> Result<(f64, f64)> {
        let wallet_str = wallet.to_string();
        let realized: f64 = sqlx::query_scalar(
            r#"
            SELECT COALESCE(SUM(p.realized_pnl_eth), 0.0)
            FROM positions p
            WHERE lower(p.wallet_address) = lower(?)
              AND p.wallet_address IS NOT NULL
              AND EXISTS (
                SELECT 1 FROM fills f
                WHERE f.position_id = p.id
                  AND f.day_utc = ?
                  AND f.side = 'sell'
              )
            "#,
        )
        .bind(&wallet_str)
        .bind(day)
        .fetch_one(&self.pool)
        .await
        .context("wallet day realized pnl")?;

        let mut unrealized = 0.0;
        if !marks.is_empty() {
            for position in self.list_open_positions().await? {
                if position.wallet_address != Some(wallet) {
                    continue;
                }
                if let Some(&mark_price) = marks.get(&position.token) {
                    unrealized += (mark_price - position.entry_price) * position.remaining_tokens;
                }
            }
        }

        Ok((realized, unrealized))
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

fn parse_opt_address(value: Option<String>, field: &str) -> Result<Option<Address>> {
    match value {
        None => Ok(None),
        Some(value) if value.is_empty() => Ok(None),
        Some(value) => parse_address(&value, field).map(Some),
    }
}

fn parse_opt_rfc3339(value: Option<String>, field: &str) -> Result<Option<DateTime<Utc>>> {
    match value {
        None => Ok(None),
        Some(value) if value.is_empty() => Ok(None),
        Some(value) => DateTime::parse_from_rfc3339(&value)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .with_context(|| format!("invalid timestamp in {field}: {value}")),
    }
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
        ExitMode::Bank => "bank",
        ExitMode::Ride => "ride",
        ExitMode::Pulse => "pulse",
    }
}

fn exit_mode_from_db(raw: &str) -> Result<ExitMode> {
    match raw {
        "custom" => Ok(ExitMode::Custom),
        "scalp" => Ok(ExitMode::Scalp),
        "trim" => Ok(ExitMode::Trim),
        "hybrid" => Ok(ExitMode::Hybrid),
        "runner" => Ok(ExitMode::Runner),
        "bank" => Ok(ExitMode::Bank),
        "ride" => Ok(ExitMode::Ride),
        "pulse" => Ok(ExitMode::Pulse),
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

fn hopper_from_row(row: sqlx::sqlite::SqliteRow) -> Result<HopperRow> {
    Ok(HopperRow {
        address: parse_address(&row.get::<String, _>("address"), "hoppers.address")?,
        via: row.get("via"),
        drip_eth: row.get("drip_eth"),
        inherit_mode: row
            .get::<Option<String>, _>("inherit_mode")
            .as_deref()
            .map(exit_mode_from_db)
            .transpose()?,
        created_at: DateTime::parse_from_rfc3339(&row.get::<String, _>("created_at"))
            .context("parse hoppers.created_at")?
            .with_timezone(&Utc),
    })
}

fn sender_from_row(row: sqlx::sqlite::SqliteRow) -> Result<SenderConfig> {
    use crate::types::LeaderSource;
    let source = match row.get::<String, _>("source").as_str() {
        "drip" => LeaderSource::Drip,
        "manual" => LeaderSource::Manual,
        "callback" => LeaderSource::Callback,
        _ => LeaderSource::Seed,
    };
    let drip_from = row
        .get::<Option<String>, _>("drip_from")
        .map(|s| parse_address(&s, "senders.drip_from"))
        .transpose()?;
    let mode = exit_mode_from_db(&row.get::<String, _>("mode"))?;
    let exit = if mode.is_preset() {
        crate::types::exit_profile_for_mode(mode)?
    } else {
        serde_json::from_str(&row.get::<String, _>("exit_json"))
            .context("parse senders.exit_json")?
    };
    Ok(SenderConfig {
        address: parse_address(&row.get::<String, _>("address"), "senders.address")?,
        enabled: row.get::<i64, _>("enabled") != 0,
        buy_weth: row.get("buy_weth"),
        gas_gwei: row.get("gas_gwei"),
        mode,
        exit,
        source,
        drip_from,
        drip_eth: row.get("drip_eth"),
        last_event: row.get("last_event"),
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
        wallet_address: row
            .get::<Option<String>, _>("wallet_address")
            .map(|value| parse_address(&value, "positions.wallet_address"))
            .transpose()?,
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

async fn insert_position_exec<'e, E>(
    executor: E,
    position: &NewPosition,
    wallet_address: Option<Address>,
) -> Result<i64>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let result = sqlx::query(
        r#"
        INSERT INTO positions (
          token, sender, wallet_address, pool_id, pool_key_json, detect_source, entry_tx, entry_price,
          original_tokens, remaining_tokens, peak_price, last_mark_price, exit_json,
          legs_fired_json, opened_at, status, realized_pnl_eth, manual_flat_requested
        )
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(position.token.to_string())
    .bind(position.sender.to_string())
    .bind(wallet_address.map(|address| address.to_string()))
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
    .execute(executor)
    .await
    .context("insert position")?;

    Ok(result.last_insert_rowid())
}

async fn upsert_sender_exec<'e, E>(executor: E, sender: &SenderConfig) -> Result<()>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        r#"
        INSERT INTO senders (address, enabled, buy_weth, gas_gwei, exit_json, mode, source, drip_from, drip_eth, last_event)
        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(address) DO UPDATE SET
          enabled = excluded.enabled,
          buy_weth = excluded.buy_weth,
          gas_gwei = excluded.gas_gwei,
          exit_json = excluded.exit_json,
          mode = excluded.mode,
          source = excluded.source,
          drip_from = excluded.drip_from,
          drip_eth = excluded.drip_eth,
          last_event = excluded.last_event
        "#,
    )
    .bind(sender.address.to_string())
    .bind(bool_to_i64(sender.enabled))
    .bind(sender.buy_weth)
    .bind(sender.gas_gwei)
    .bind(serde_json::to_string(&sender.exit).context("serialize sender exit")?)
    .bind(exit_mode_to_db(sender.mode))
    .bind(sender.source.as_str())
    .bind(sender.drip_from.map(|a| a.to_string()))
    .bind(sender.drip_eth)
    .bind(sender.last_event.as_deref())
    .execute(executor)
    .await
    .context("upsert sender")?;
    Ok(())
}

async fn set_sender_enabled_exec<'e, E>(
    executor: E,
    address: Address,
    enabled: bool,
) -> Result<sqlx::sqlite::SqliteQueryResult>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE senders SET enabled = ? WHERE address = ?")
        .bind(bool_to_i64(enabled))
        .bind(address.to_string())
        .execute(executor)
        .await
        .context("set sender enabled")
}

async fn set_sender_armed_at_exec<'e, E>(
    executor: E,
    address: Address,
    armed_at: DateTime<Utc>,
) -> Result<()>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE senders SET armed_at = ? WHERE address = ?")
        .bind(armed_at.to_rfc3339())
        .bind(address.to_string())
        .execute(executor)
        .await
        .context("set sender armed_at")?;
    Ok(())
}

async fn arm_sender_cutover_tx(
    tx: &mut Transaction<'_, Sqlite>,
    sender: &SenderConfig,
    parent_to_disable: Option<Address>,
    armed_at: DateTime<Utc>,
) -> Result<()> {
    upsert_sender_exec(&mut **tx, sender).await?;
    if let Some(parent) = parent_to_disable.filter(|parent| *parent != sender.address) {
        set_sender_enabled_exec(&mut **tx, parent, false).await?;
    }
    set_sender_armed_at_exec(&mut **tx, sender.address, armed_at).await?;
    Ok(())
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
    use crate::types::{default_exit_profile, exit_profile_for_mode};
    use tempfile::NamedTempFile;

    #[tokio::test]
    async fn sender_round_trip_and_armed_flag_persist() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let sender = SenderConfig {
            address: "0x2222222222222222222222222222222222222222"
                .parse()
                .unwrap(),
            enabled: true,
            buy_weth: 0.25,
            gas_gwei: Some(0.15),
            mode: ExitMode::Scalp,
            exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
            source: crate::types::LeaderSource::Seed,
            drip_from: None,
            drip_eth: None,
            last_event: None,
        };

        store.upsert_sender(&sender).await.unwrap();

        let senders = store.list_senders().await.unwrap();
        assert_eq!(senders.len(), 1);
        assert_eq!(senders[0].address, sender.address);
        assert!((senders[0].buy_weth - sender.buy_weth).abs() < 1e-9);
        assert_eq!(senders[0].mode, ExitMode::Scalp);
        assert_eq!(senders[0].exit, sender.exit);

        store.set_armed(false).await.unwrap();

        let globals = store.load_globals().await.unwrap();
        assert!(!globals.armed);
        assert!(!globals.killed);
    }

    #[tokio::test]
    async fn copy_rails_default_on_and_persist() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        assert!(store.copy_leftover().await.unwrap());
        assert!(store.copy_callback().await.unwrap());
        store.set_copy_leftover(false).await.unwrap();
        store.set_copy_callback(false).await.unwrap();
        assert!(!store.copy_leftover().await.unwrap());
        assert!(!store.copy_callback().await.unwrap());
        store.set_copy_leftover(true).await.unwrap();
        assert!(store.copy_leftover().await.unwrap());
        assert!(!store.copy_callback().await.unwrap());
    }

    #[tokio::test]
    async fn bank_and_ride_mode_round_trips() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        for (addr_byte, mode) in [(0x23u8, ExitMode::Bank), (0x24u8, ExitMode::Ride)] {
            let sender = SenderConfig {
                address: Address::from([addr_byte; 20]),
                enabled: true,
                buy_weth: 0.027,
                gas_gwei: None,
                mode,
                exit: exit_profile_for_mode(mode).unwrap(),
                source: crate::types::LeaderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: None,
            };
            store.upsert_sender(&sender).await.unwrap();
            let found = store
                .list_senders()
                .await
                .unwrap()
                .into_iter()
                .find(|s| s.address == sender.address)
                .unwrap();
            assert_eq!(found.mode, mode);
            assert_eq!(found.exit, sender.exit);
            assert_eq!(found.exit.tp_quiet_secs, Some(26));
        }
    }

    #[tokio::test]
    async fn ride_load_expands_stale_tp1_timeout() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let mut stale = default_exit_profile();
        stale.tp1_timeout_secs = Some(90);
        let sender = SenderConfig {
            address: Address::from([0x25u8; 20]),
            enabled: true,
            buy_weth: 0.0054,
            gas_gwei: None,
            mode: ExitMode::Ride,
            exit: stale,
            source: crate::types::LeaderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
        };
        store.upsert_sender(&sender).await.unwrap();
        let found = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.address == sender.address)
            .unwrap();
        assert_eq!(found.mode, ExitMode::Ride);
        assert!(found.exit.tp1_timeout_secs.is_none());
        assert_eq!(found.exit, exit_profile_for_mode(ExitMode::Ride).unwrap());
    }

    #[tokio::test]
    async fn pulse_mode_round_trips() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let sender = SenderConfig {
            address: "0x2222222222222222222222222222222222222223"
                .parse()
                .unwrap(),
            enabled: true,
            buy_weth: 0.016,
            gas_gwei: None,
            mode: ExitMode::Pulse,
            exit: exit_profile_for_mode(ExitMode::Pulse).unwrap(),
            source: crate::types::LeaderSource::Manual,
            drip_from: None,
            drip_eth: None,
            last_event: None,
        };
        store.upsert_sender(&sender).await.unwrap();
        let senders = store.list_senders().await.unwrap();
        assert_eq!(senders[0].mode, ExitMode::Pulse);
        assert_eq!(senders[0].exit, sender.exit);
        assert_eq!(senders[0].exit.dead_open_secs, Some(12));
        assert_eq!(senders[0].exit.max_hold_secs, Some(480));
    }

    #[tokio::test]
    async fn seed_if_empty_inserts_leaders_and_treasuries_once() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        store.seed_if_empty().await.unwrap();
        store.seed_if_empty().await.unwrap();

        let senders = store.list_senders().await.unwrap();
        assert!(senders.is_empty());

        store.sync_desk_treasuries().await.unwrap();
        let treasuries = store.list_treasuries().await.unwrap();
        assert_eq!(treasuries.len(), 6);
        let enabled: Vec<_> = treasuries.iter().filter(|t| t.enabled).collect();
        assert_eq!(enabled.len(), 2);
        assert!(enabled
            .iter()
            .any(|t| t.address == crate::detect::spinner()));
        assert!(enabled.iter().any(|t| t.address == crate::detect::ecb429()));

        let globals = store.load_globals().await.unwrap();
        assert!(!globals.armed);

        let sinks = store.list_callback_sinks().await.unwrap();
        assert_eq!(sinks.len(), 4);
        assert!(sinks.iter().all(|sink| sink.enabled));
    }

    #[tokio::test]
    async fn reenable_drip_metadata_skips_callback_rows() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let address = crate::detect::addr("0x1f944eeb6ec3ec869959f389cecb69301e20f7ed");
        store
            .upsert_sender(&SenderConfig {
                address,
                enabled: false,
                buy_weth: 0.0054,
                gas_gwei: None,
                mode: crate::types::ExitMode::Hybrid,
                exit: crate::types::exit_profile_for_mode(crate::types::ExitMode::Hybrid).unwrap(),
                source: crate::types::LeaderSource::Callback,
                drip_from: Some(crate::detect::sink_323ebaf1()),
                drip_eth: Some(9.0),
                last_event: Some("callback drain · 21.00".to_owned()),
            })
            .await
            .unwrap();
        assert!(!store
            .reenable_drip_leader_metadata(
                address,
                crate::detect::spinner(),
                5.0,
                "drip · 5.00 ETH"
            )
            .await
            .unwrap());
        let sender = store
            .list_senders()
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.address == address)
            .unwrap();
        assert!(!sender.enabled);
        assert_eq!(sender.source, crate::types::LeaderSource::Callback);
    }

    #[tokio::test]
    async fn set_all_senders_buy_weth_skips_callback() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let callback = crate::detect::addr("0x258c7a333a4c780c98c52073a890ca07a314874d");
        let drip = crate::detect::addr("0x1111111111111111111111111111111111111111");
        store
            .upsert_sender(&SenderConfig {
                address: callback,
                enabled: true,
                buy_weth: 0.0054,
                gas_gwei: None,
                mode: crate::types::ExitMode::Hybrid,
                exit: crate::types::exit_profile_for_mode(crate::types::ExitMode::Hybrid).unwrap(),
                source: crate::types::LeaderSource::Callback,
                drip_from: None,
                drip_eth: None,
                last_event: None,
            })
            .await
            .unwrap();
        store
            .upsert_sender(&SenderConfig {
                address: drip,
                enabled: true,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: crate::types::ExitMode::Hybrid,
                exit: crate::types::exit_profile_for_mode(crate::types::ExitMode::Hybrid).unwrap(),
                source: crate::types::LeaderSource::Drip,
                drip_from: None,
                drip_eth: None,
                last_event: None,
            })
            .await
            .unwrap();
        store.set_all_senders_buy_weth(0.4).await.unwrap();
        let senders = store.list_senders().await.unwrap();
        let callback_row = senders.iter().find(|row| row.address == callback).unwrap();
        let drip_row = senders.iter().find(|row| row.address == drip).unwrap();
        assert!((callback_row.buy_weth - 0.0054).abs() < 1e-12);
        assert!((drip_row.buy_weth - 0.4).abs() < 1e-12);
    }

    #[tokio::test]
    async fn sync_desk_treasuries_deletes_never_arm_hoppers() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        let sink = crate::detect::sink_323ebaf1();
        store.upsert_hopper(sink, "drip", 8.2, None).await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        assert!(store.get_hopper(sink).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn sync_desk_treasuries_enables_spinner_on_nonempty_db() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        store.seed_if_empty().await.unwrap();
        store.sync_desk_treasuries().await.unwrap();
        let t = store.list_treasuries().await.unwrap();
        let spinner = t
            .iter()
            .find(|x| x.address == crate::detect::spinner())
            .unwrap();
        assert!(spinner.enabled);
        let a37e = t.iter().find(|x| x.label == "a37e").unwrap();
        assert!(!a37e.enabled);
    }

    #[tokio::test]
    async fn seed_if_empty_does_not_insert_f208() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        store.seed_if_empty().await.unwrap();
        let senders = store.list_senders().await.unwrap();
        assert!(senders.is_empty());
    }

    #[tokio::test]
    async fn existing_senders_migrate_to_custom_mode() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        sqlx::query(
            "INSERT INTO senders (address, enabled, buy_weth, gas_gwei, exit_json) VALUES (?, 1, 0.01, NULL, ?)",
        )
        .bind("0x3333333333333333333333333333333333333333")
        .bind(serde_json::to_string(&default_exit_profile()).unwrap())
        .execute(&store.pool)
        .await
        .unwrap();

        let senders = store.list_senders().await.unwrap();
        let row = senders
            .iter()
            .find(|s| {
                s.address
                    .to_string()
                    .eq_ignore_ascii_case("0x3333333333333333333333333333333333333333")
            })
            .unwrap();
        assert_eq!(row.mode, crate::types::ExitMode::Custom);
    }

    #[tokio::test]
    async fn peak_update_does_not_clear_manual_flat_request() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let position_id = store
            .insert_position(&NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: "0x2222222222222222222222222222222222222222"
                    .parse()
                    .unwrap(),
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
    async fn request_manual_flat_all_open_marks_every_open_row() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let open_a = store
            .insert_position(&NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: "0x2222222222222222222222222222222222222222"
                    .parse()
                    .unwrap(),
                pool_id: "pool-a".to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: crate::types::DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 10.0,
                remaining_tokens: 10.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![false],
                opened_at: Utc::now(),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
            })
            .await
            .unwrap();
        let open_b = store
            .insert_position(&NewPosition {
                token: "0x3333333333333333333333333333333333333333"
                    .parse()
                    .unwrap(),
                sender: "0x4444444444444444444444444444444444444444"
                    .parse()
                    .unwrap(),
                pool_id: "pool-b".to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: crate::types::DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 4.0,
                remaining_tokens: 4.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![false],
                opened_at: Utc::now(),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
            })
            .await
            .unwrap();
        let closed = store
            .insert_position(&NewPosition {
                token: "0x5555555555555555555555555555555555555555"
                    .parse()
                    .unwrap(),
                sender: "0x6666666666666666666666666666666666666666"
                    .parse()
                    .unwrap(),
                pool_id: "pool-c".to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: crate::types::DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 2.0,
                remaining_tokens: 0.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![true],
                opened_at: Utc::now(),
                status: PositionStatus::Closed,
                realized_pnl_eth: 0.1,
                manual_flat_requested: false,
            })
            .await
            .unwrap();

        store.request_manual_flat_all_open().await.unwrap();
        assert!(
            store
                .get_position(open_a)
                .await
                .unwrap()
                .unwrap()
                .manual_flat_requested
        );
        assert!(
            store
                .get_position(open_b)
                .await
                .unwrap()
                .unwrap()
                .manual_flat_requested
        );
        assert!(
            !store
                .get_position(closed)
                .await
                .unwrap()
                .unwrap()
                .manual_flat_requested
        );
    }

    #[tokio::test]
    async fn pending_exit_round_trips_and_can_be_cleared() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let position_id = store
            .insert_position(&NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: "0x2222222222222222222222222222222222222222"
                    .parse()
                    .unwrap(),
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
            })
            .await
            .unwrap();
        let pending = PendingExit {
            tx_hash: Some(format!("0x{:064x}", 9)),
            nonce: Some(7),
            requested_tokens: 5.0,
            token_balance_before_wei: "10000000000000000000".to_owned(),
            native_balance_before_wei: "1000000000000000000".to_owned(),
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
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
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
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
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
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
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

    fn test_leader(address: &str, source: crate::types::LeaderSource) -> SenderConfig {
        SenderConfig {
            address: address.parse().unwrap(),
            enabled: true,
            buy_weth: 0.01,
            gas_gwei: None,
            mode: ExitMode::Scalp,
            exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
            source,
            drip_from: None,
            drip_eth: None,
            last_event: None,
        }
    }

    #[tokio::test]
    async fn disable_stale_drip_leaders_disables_stale_no_position() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        let now = Utc::now();
        let armed_at = now - chrono::Duration::hours(49);
        let addr: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();

        store
            .upsert_sender(&test_leader(
                "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                crate::types::LeaderSource::Drip,
            ))
            .await
            .unwrap();
        store.set_sender_armed_at(addr, armed_at).await.unwrap();

        let disabled = store.disable_stale_drip_leaders(now).await.unwrap();
        assert_eq!(disabled, 1);

        let senders = store.list_senders().await.unwrap();
        let leader = senders.iter().find(|s| s.address == addr).unwrap();
        assert!(!leader.enabled);

        let events = store.list_events(10).await.unwrap();
        assert!(events
            .iter()
            .any(|(_, _, msg)| msg == &format!("stale disabled {addr}")));
    }

    #[tokio::test]
    async fn disable_stale_drip_leaders_keeps_drip_with_position_after_arm() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        let now = Utc::now();
        let armed_at = now - chrono::Duration::hours(49);
        let addr: Address = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();

        store
            .upsert_sender(&test_leader(
                "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                crate::types::LeaderSource::Drip,
            ))
            .await
            .unwrap();
        store.set_sender_armed_at(addr, armed_at).await.unwrap();
        store
            .insert_position(&NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: addr,
                pool_id: "pool-stale-keep".to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 10.0,
                remaining_tokens: 10.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![false, false],
                opened_at: armed_at + chrono::Duration::hours(1),
                status: PositionStatus::Open,
                realized_pnl_eth: 0.0,
                manual_flat_requested: false,
            })
            .await
            .unwrap();

        let disabled = store.disable_stale_drip_leaders(now).await.unwrap();
        assert_eq!(disabled, 0);

        let senders = store.list_senders().await.unwrap();
        let leader = senders.iter().find(|s| s.address == addr).unwrap();
        assert!(leader.enabled);
    }

    #[tokio::test]
    async fn wallet_day_pnl_splits_two_lanes_and_ignores_null_wallet() {
        use crate::types::DetectSource;

        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();

        let wallet_a: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let wallet_b: Address = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();
        let day = "2026-08-14";

        async fn sell_closed(
            store: &Store,
            wallet: Option<Address>,
            pool_id: &str,
            realized: f64,
            day: &str,
            seed: u64,
        ) -> i64 {
            let position = NewPosition {
                token: "0x1111111111111111111111111111111111111111"
                    .parse()
                    .unwrap(),
                sender: "0x2222222222222222222222222222222222222222"
                    .parse()
                    .unwrap(),
                pool_id: pool_id.to_owned(),
                pool_key_json: "{}".to_owned(),
                detect_source: DetectSource::Feed,
                entry_tx: None,
                entry_price: 1.0,
                original_tokens: 10.0,
                remaining_tokens: 0.0,
                peak_price: 1.0,
                last_mark_price: 1.0,
                exit: default_exit_profile(),
                legs_fired: vec![true],
                opened_at: Utc::now(),
                status: PositionStatus::Closed,
                realized_pnl_eth: realized,
                manual_flat_requested: false,
            };
            let position_id = if let Some(wallet) = wallet {
                let buy = NewFill {
                    position_id: 0,
                    side: FillSide::Buy,
                    tokens: 10.0,
                    eth: 1.0,
                    reason: None,
                    tx_hash: Some(format!("0x{:064x}", seed)),
                    at: Utc::now(),
                    day_utc: day.to_owned(),
                    realized_pnl_eth_delta: 0.0,
                };
                store
                    .commit_buy_entry(&position, &buy, wallet)
                    .await
                    .unwrap()
            } else {
                store.insert_position(&position).await.unwrap()
            };
            store
                .commit_sell_fill(
                    &PositionUpdate {
                        id: position_id,
                        remaining_tokens: 0.0,
                        peak_price: 1.0,
                        last_mark_price: 1.0,
                        exit: default_exit_profile(),
                        legs_fired: vec![true],
                        status: PositionStatus::Closed,
                        realized_pnl_eth: realized,
                        manual_flat_requested: None,
                    },
                    &NewFill {
                        position_id,
                        side: FillSide::Sell,
                        tokens: 10.0,
                        eth: 1.0,
                        reason: Some("flat".to_owned()),
                        tx_hash: Some(format!("0x{:064x}", seed + 1_000)),
                        at: Utc::now(),
                        day_utc: day.to_owned(),
                        realized_pnl_eth_delta: realized,
                    },
                )
                .await
                .unwrap();
            position_id
        }

        sell_closed(&store, Some(wallet_a), "pool-a", 1.5, day, 1).await;
        sell_closed(&store, Some(wallet_b), "pool-b", 2.0, day, 2).await;
        sell_closed(&store, None, "pool-null", 3.0, day, 3).await;

        let marks = HashMap::new();
        let (a_real, a_unr) = store.wallet_day_pnl(day, wallet_a, &marks).await.unwrap();
        assert!((a_real - 1.5).abs() < 1e-9);
        assert_eq!(a_unr, 0.0);

        let (b_real, b_unr) = store.wallet_day_pnl(day, wallet_b, &marks).await.unwrap();
        assert!((b_real - 2.0).abs() < 1e-9);
        assert_eq!(b_unr, 0.0);

        let open_token: Address = "0x3333333333333333333333333333333333333333"
            .parse()
            .unwrap();
        let buy = NewFill {
            position_id: 0,
            side: FillSide::Buy,
            tokens: 10.0,
            eth: 1.0,
            reason: None,
            tx_hash: Some(
                "0x00000000000000000000000000000000000000000000000000000000000000aa".to_owned(),
            ),
            at: Utc::now(),
            day_utc: day.to_owned(),
            realized_pnl_eth_delta: 0.0,
        };
        store
            .commit_buy_entry(
                &NewPosition {
                    token: open_token,
                    sender: "0x2222222222222222222222222222222222222222"
                        .parse()
                        .unwrap(),
                    pool_id: "pool-open-a".to_owned(),
                    pool_key_json: "{}".to_owned(),
                    detect_source: DetectSource::Feed,
                    entry_tx: None,
                    entry_price: 1.0,
                    original_tokens: 10.0,
                    remaining_tokens: 10.0,
                    peak_price: 1.0,
                    last_mark_price: 1.0,
                    exit: default_exit_profile(),
                    legs_fired: vec![false],
                    opened_at: Utc::now(),
                    status: PositionStatus::Open,
                    realized_pnl_eth: 0.0,
                    manual_flat_requested: false,
                },
                &buy,
                wallet_a,
            )
            .await
            .unwrap();

        let mut marks = HashMap::new();
        marks.insert(open_token, 2.0);
        let (a_real, a_unr) = store.wallet_day_pnl(day, wallet_a, &marks).await.unwrap();
        assert!((a_real - 1.5).abs() < 1e-9);
        assert!((a_unr - 10.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn disable_stale_drip_leaders_skips_manual() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        let now = Utc::now();
        let armed_at = now - chrono::Duration::hours(49);
        let addr: Address = "0xcccccccccccccccccccccccccccccccccccccccc"
            .parse()
            .unwrap();

        store
            .upsert_sender(&test_leader(
                "0xcccccccccccccccccccccccccccccccccccccccc",
                crate::types::LeaderSource::Manual,
            ))
            .await
            .unwrap();
        store.set_sender_armed_at(addr, armed_at).await.unwrap();

        let disabled = store.disable_stale_drip_leaders(now).await.unwrap();
        assert_eq!(disabled, 0);

        let senders = store.list_senders().await.unwrap();
        let leader = senders.iter().find(|s| s.address == addr).unwrap();
        assert!(leader.enabled);
    }

    #[tokio::test]
    async fn seeded_persists_and_sync_does_not_clear() {
        let db = NamedTempFile::new().unwrap();
        let store = Store::connect(&format!("sqlite://{}", db.path().display()))
            .await
            .unwrap();
        let a = Address::from([0x11; 20]);
        store.sync_wallets(&[(a, "w1".to_owned())]).await.unwrap();
        assert!(!store.list_wallets().await.unwrap()[0].seeded);
        store.mark_wallet_seeded(a).await.unwrap();
        assert!(store.list_wallets().await.unwrap()[0].seeded);
        store
            .sync_wallets(&[(a, "w1-renamed".to_owned())])
            .await
            .unwrap();
        let row = store.list_wallets().await.unwrap();
        assert_eq!(row[0].label, "w1-renamed");
        assert!(row[0].seeded);
    }

    #[tokio::test]
    async fn arm_sender_cutover_rolls_back_child_when_parent_disable_fails() {
        let db = NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", db.path().display());
        let store = Store::connect(&url).await.unwrap();
        let parent: Address = "0xabababababababababababababababababababab"
            .parse()
            .unwrap();
        let child: Address = "0xcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"
            .parse()
            .unwrap();
        store
            .upsert_sender(&SenderConfig {
                address: parent,
                enabled: true,
                buy_weth: 0.01,
                gas_gwei: None,
                mode: ExitMode::Scalp,
                exit: exit_profile_for_mode(ExitMode::Scalp).unwrap(),
                source: crate::types::LeaderSource::Manual,
                drip_from: None,
                drip_eth: None,
                last_event: None,
            })
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER fail_parent_disable BEFORE UPDATE OF enabled ON senders \
             WHEN lower(old.address) = lower('0xabababababababababababababababababababab') AND NEW.enabled = 0 \
             BEGIN SELECT RAISE(FAIL, 'disable failpoint'); END",
        )
        .execute(&store.pool)
        .await
        .unwrap();

        let result = store
            .arm_sender_cutover(
                &SenderConfig {
                    address: child,
                    enabled: true,
                    buy_weth: 0.01,
                    gas_gwei: None,
                    mode: ExitMode::Hybrid,
                    exit: exit_profile_for_mode(ExitMode::Hybrid).unwrap(),
                    source: crate::types::LeaderSource::Drip,
                    drip_from: Some(parent),
                    drip_eth: Some(4.0),
                    last_event: Some("drip · 4.00 ETH".to_owned()),
                },
                Some(parent),
                Utc::now(),
            )
            .await;

        assert!(result.is_err());
        let senders = store.list_senders().await.unwrap();
        assert!(senders
            .iter()
            .any(|sender| sender.address == parent && sender.enabled));
        assert!(!senders.iter().any(|sender| sender.address == child));
    }
}
