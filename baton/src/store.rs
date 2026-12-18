use crate::detect::packs::Pack;
use crate::detect::{ArmedMint, OpenerPair, PackId, PackRoster};
use crate::follow::{FollowState, HotRole, HotWallet};
use crate::position::decide::PositionMarks;
use crate::types::ExitProfile;
use anyhow::{anyhow, Context};
use solana_sdk::pubkey::Pubkey;
use sqlx::row::Row;
use sqlx_sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow};
use std::collections::HashSet;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

const MIGRATOR: sqlx::migrate::Migrator = sqlx_macros::migrate!("./migrations");
const META_LAST_YS_SLOT: &str = "last_ys_slot";
const META_LAST_YS_UNIX: &str = "last_ys_unix";
pub const DEFAULT_LANE: &str = "leftover_early";

#[derive(Debug, Clone)]
pub struct Store {
    pool: SqlitePool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenPosition {
    pub mint: Pubkey,
    pub pool: Pubkey,
    pub exit: ExitProfile,
    pub token_decimals: u8,
    pub marks: PositionMarks,
    /// Buy lane that owns this bag. SQL / missing rows default to leftover_early.
    pub lane: String,
}

fn default_lane() -> String {
    DEFAULT_LANE.to_string()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Globals {
    pub buy_sol: f64,
    pub jito_tip_sol: f64,
    pub exit: ExitProfile,
    #[serde(default)]
    pub cap_sol: Option<f64>,
    #[serde(default)]
    pub jito_tip_routine_sol: Option<f64>,
    #[serde(default)]
    pub leftover_sol: Option<f64>,
    #[serde(default)]
    pub pack_a_sol: Option<f64>,
    #[serde(default)]
    pub pack_b_sol: Option<f64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct MarksPersist {
    #[serde(flatten)]
    marks: PositionMarks,
    #[serde(default = "default_token_decimals")]
    token_decimals: u8,
}

fn default_token_decimals() -> u8 {
    6
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapeRow {
    pub kind: String,
    pub reason: String,
    pub mint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateRow {
    pub mint: Pubkey,
    pub owner_lane: String,
    pub corroboration: String,
    pub pool: Option<Pubkey>,
    pub dev: Option<Pubkey>,
    pub state: String,
}

impl Store {
    pub async fn open(url: &str) -> anyhow::Result<Self> {
        let options = SqliteConnectOptions::from_str(url)
            .with_context(|| format!("invalid sqlite url: {url}"))?
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .context("connect sqlite")?;
        MIGRATOR.run(&pool).await.context("run sqlite migrations")?;
        let store = Self { pool };
        store.seed_packs_if_empty().await?;
        Ok(store)
    }

    async fn seed_packs_if_empty(&self) -> anyhow::Result<()> {
        let row = sqlx::query::query("SELECT COUNT(*) AS n FROM packs")
            .fetch_one(&self.pool)
            .await
            .context("count packs")?;
        let n: i64 = row.try_get("n")?;
        if n == 0 {
            self.save_roster(&PackRoster::seeded())
                .await
                .context("seed pack roster")?;
        }
        Ok(())
    }

    pub async fn load_roster(&self) -> anyhow::Result<PackRoster> {
        let pack_rows = sqlx::query::query("SELECT id, label, enabled FROM packs ORDER BY id")
            .fetch_all(&self.pool)
            .await
            .context("load packs")?;
        let pair_rows =
            sqlx::query::query("SELECT pack_id, a, b FROM pack_pairs ORDER BY pack_id, a")
                .fetch_all(&self.pool)
                .await
                .context("load pack_pairs")?;
        let wallet_rows = sqlx::query::query(
            "SELECT pack_id, pubkey, role FROM pack_wallets ORDER BY pack_id, pubkey",
        )
        .fetch_all(&self.pool)
        .await
        .context("load pack_wallets")?;

        let mut packs = Vec::with_capacity(pack_rows.len());
        for row in pack_rows {
            let id_s: String = row.try_get("id")?;
            let id = parse_pack_id(&id_s)?;
            let enabled: i64 = row.try_get("enabled")?;
            let mut opener_pairs = Vec::new();
            for pair in &pair_rows {
                let pid: String = pair.try_get("pack_id")?;
                if pid != id_s {
                    continue;
                }
                opener_pairs.push(OpenerPair {
                    a: parse_pubkey(&pair.try_get::<String, _>("a")?, "pack_pairs.a")?,
                    b: parse_pubkey(&pair.try_get::<String, _>("b")?, "pack_pairs.b")?,
                });
            }
            let mut grind_wallets = Vec::new();
            for wallet in &wallet_rows {
                let pid: String = wallet.try_get("pack_id")?;
                if pid != id_s {
                    continue;
                }
                let role: String = wallet.try_get("role")?;
                if role != "grind" {
                    continue;
                }
                grind_wallets.push(parse_pubkey(
                    &wallet.try_get::<String, _>("pubkey")?,
                    "pack_wallets.pubkey",
                )?);
            }
            packs.push(Pack {
                id,
                enabled: enabled != 0,
                opener_pairs,
                grind_wallets,
            });
        }
        Ok(PackRoster { packs })
    }

    pub async fn save_roster(&self, roster: &PackRoster) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await.context("begin roster")?;
        sqlx::query::query("DELETE FROM pack_pairs")
            .execute(&mut *tx)
            .await
            .context("clear pack_pairs")?;
        sqlx::query::query("DELETE FROM pack_wallets")
            .execute(&mut *tx)
            .await
            .context("clear pack_wallets")?;
        sqlx::query::query("DELETE FROM packs")
            .execute(&mut *tx)
            .await
            .context("clear packs")?;
        for pack in &roster.packs {
            let id = pack_id_key(pack.id);
            sqlx::query::query("INSERT INTO packs (id, label, enabled) VALUES (?, ?, ?)")
                .bind(id)
                .bind(pack_label(pack.id))
                .bind(if pack.enabled { 1i64 } else { 0i64 })
                .execute(&mut *tx)
                .await
                .context("insert pack")?;
            for pair in &pack.opener_pairs {
                sqlx::query::query("INSERT INTO pack_pairs (pack_id, a, b) VALUES (?, ?, ?)")
                    .bind(id)
                    .bind(pair.a.to_string())
                    .bind(pair.b.to_string())
                    .execute(&mut *tx)
                    .await
                    .context("insert pack pair")?;
                for opener in [pair.a, pair.b] {
                    sqlx::query::query(
                        "INSERT OR IGNORE INTO pack_wallets (pack_id, pubkey, role) VALUES (?, ?, ?)",
                    )
                    .bind(id)
                    .bind(opener.to_string())
                    .bind("opener")
                    .execute(&mut *tx)
                    .await
                    .context("insert pack opener")?;
                }
            }
            for grind in &pack.grind_wallets {
                sqlx::query::query(
                    "INSERT INTO pack_wallets (pack_id, pubkey, role) VALUES (?, ?, ?)",
                )
                .bind(id)
                .bind(grind.to_string())
                .bind("grind")
                .execute(&mut *tx)
                .await
                .context("insert pack grind")?;
            }
        }
        tx.commit().await.context("commit roster")?;
        Ok(())
    }

    /// Insert first-buy rows for `(pack, mint)` and each wallet. Returns false if
    /// `(pack, mint)` already exists, or any `(wallet, mint)` already exists.
    /// Unique constraints plus a single transaction: no overwrite, fail closed.
    pub async fn try_insert_first_buy(
        &self,
        pack: PackId,
        mint: &Pubkey,
        wallets: &[Pubkey],
    ) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await.context("begin first_buy")?;
        let mint_s = mint.to_string();
        let pack_inserted =
            sqlx::query::query("INSERT OR IGNORE INTO first_buy (pack_id, mint) VALUES (?, ?)")
                .bind(pack_id_key(pack))
                .bind(&mint_s)
                .execute(&mut *tx)
                .await
                .context("insert first_buy")?;
        if pack_inserted.rows_affected() == 0 {
            tx.rollback()
                .await
                .context("rollback duplicate first_buy")?;
            return Ok(false);
        }
        let mut seen = HashSet::new();
        for wallet in wallets {
            if !seen.insert(*wallet) {
                continue;
            }
            let wallet_inserted = sqlx::query::query(
                "INSERT OR IGNORE INTO first_buy_wallet (wallet, mint) VALUES (?, ?)",
            )
            .bind(wallet.to_string())
            .bind(&mint_s)
            .execute(&mut *tx)
            .await
            .context("insert first_buy_wallet")?;
            if wallet_inserted.rows_affected() == 0 {
                tx.rollback()
                    .await
                    .context("rollback duplicate first_buy_wallet")?;
                return Ok(false);
            }
        }
        tx.commit().await.context("commit first_buy")?;
        Ok(true)
    }

    pub async fn save_last_ys_slot(&self, slot: u64) -> anyhow::Result<()> {
        let updated = sqlx::query::query(
            r#"
            INSERT INTO meta (key, value) VALUES (?, ?)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            WHERE CAST(excluded.value AS INTEGER) > CAST(meta.value AS INTEGER)
            "#,
        )
        .bind(META_LAST_YS_SLOT)
        .bind(slot.to_string())
        .execute(&self.pool)
        .await
        .context("save last_ys_slot")?;
        if updated.rows_affected() == 0 {
            return Ok(());
        }
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        sqlx::query::query(
            r#"
            INSERT INTO meta (key, value)
            VALUES (?, ?)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
        )
        .bind(META_LAST_YS_UNIX)
        .bind(unix.to_string())
        .execute(&self.pool)
        .await
        .context("save last_ys_unix")?;
        Ok(())
    }

    pub async fn load_last_ys_slot(&self) -> anyhow::Result<Option<u64>> {
        let row = sqlx::query::query("SELECT value FROM meta WHERE key = ?")
            .bind(META_LAST_YS_SLOT)
            .fetch_optional(&self.pool)
            .await
            .context("load last_ys_slot")?;
        match row {
            Some(row) => {
                let value: String = row.try_get("value")?;
                let slot = value
                    .parse::<u64>()
                    .with_context(|| format!("invalid last_ys_slot: {value}"))?;
                Ok(Some(slot))
            }
            None => Ok(None),
        }
    }

    pub async fn load_last_ys_unix(&self) -> anyhow::Result<Option<i64>> {
        let row = sqlx::query::query("SELECT value FROM meta WHERE key = ?")
            .bind(META_LAST_YS_UNIX)
            .fetch_optional(&self.pool)
            .await
            .context("load last_ys_unix")?;
        match row {
            Some(row) => {
                let value: String = row.try_get("value")?;
                let ts = value
                    .parse::<i64>()
                    .with_context(|| format!("invalid last_ys_unix: {value}"))?;
                Ok(Some(ts))
            }
            None => Ok(None),
        }
    }

    /// First writer owns the mint. Conflict does not change `owner_lane`.
    pub async fn try_claim_candidate(
        &self,
        mint: &Pubkey,
        owner_lane: &str,
        corroboration: &str,
        pool: Option<Pubkey>,
    ) -> anyhow::Result<bool> {
        let inserted = sqlx::query::query(
            r#"
            INSERT OR IGNORE INTO candidates (mint, owner_lane, corroboration, pool, dev, state)
            VALUES (?, ?, ?, ?, NULL, 'open')
            "#,
        )
        .bind(mint.to_string())
        .bind(owner_lane)
        .bind(corroboration)
        .bind(pool.map(|p| p.to_string()))
        .execute(&self.pool)
        .await
        .context("claim candidate")?;
        Ok(inserted.rows_affected() == 1)
    }

    pub async fn save_candidate(&self, c: &CandidateRow) -> anyhow::Result<()> {
        sqlx::query::query(
            r#"
            INSERT INTO candidates (mint, owner_lane, corroboration, pool, dev, state)
            VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT(mint) DO UPDATE SET
              corroboration = excluded.corroboration,
              pool = COALESCE(excluded.pool, candidates.pool),
              dev = COALESCE(excluded.dev, candidates.dev),
              state = excluded.state
            "#,
        )
        .bind(c.mint.to_string())
        .bind(&c.owner_lane)
        .bind(&c.corroboration)
        .bind(c.pool.map(|p| p.to_string()))
        .bind(c.dev.map(|d| d.to_string()))
        .bind(&c.state)
        .execute(&self.pool)
        .await
        .context("save candidate")?;
        Ok(())
    }

    pub async fn load_candidates(&self) -> anyhow::Result<Vec<CandidateRow>> {
        let rows = sqlx::query::query(
            "SELECT mint, owner_lane, corroboration, pool, dev, state FROM candidates ORDER BY mint",
        )
        .fetch_all(&self.pool)
        .await
        .context("load candidates")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(CandidateRow {
                mint: parse_pubkey(&row.try_get::<String, _>("mint")?, "candidates.mint")?,
                owner_lane: row.try_get("owner_lane")?,
                corroboration: row.try_get("corroboration")?,
                pool: row
                    .try_get::<Option<String>, _>("pool")?
                    .map(|p| parse_pubkey(&p, "candidates.pool"))
                    .transpose()?,
                dev: row
                    .try_get::<Option<String>, _>("dev")?
                    .map(|d| parse_pubkey(&d, "candidates.dev"))
                    .transpose()?,
                state: row.try_get("state")?,
            });
        }
        Ok(out)
    }

    pub async fn load_follow(&self) -> anyhow::Result<(FollowState, Option<Pubkey>)> {
        let rows = sqlx::query::query(
            "SELECT pubkey, role, hop_amount, started_at FROM hot_wallets ORDER BY started_at, pubkey",
        )
        .fetch_all(&self.pool)
        .await
        .context("load hot_wallets")?;
        let mut hot = Vec::with_capacity(rows.len());
        for row in rows {
            hot.push(HotWallet {
                pubkey: parse_pubkey(&row.try_get::<String, _>("pubkey")?, "hot_wallets.pubkey")?,
                role: parse_role(&row.try_get::<String, _>("role")?)?,
                hop_amount_lamports: row
                    .try_get::<Option<i64>, _>("hop_amount")?
                    .map(i64_to_u64)
                    .transpose()?,
                started_at_unix: row.try_get("started_at")?,
            });
        }
        let pin = self.load_pin().await?;
        Ok((FollowState { hot, pin }, pin))
    }

    pub async fn save_follow(&self, s: &FollowState) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await.context("begin follow")?;
        sqlx::query::query("DELETE FROM hot_wallets")
            .execute(&mut *tx)
            .await
            .context("clear hot_wallets")?;
        for w in &s.hot {
            sqlx::query::query(
                "INSERT INTO hot_wallets (pubkey, role, hop_amount, started_at) VALUES (?, ?, ?, ?)",
            )
            .bind(w.pubkey.to_string())
            .bind(role_str(w.role))
            .bind(w.hop_amount_lamports.map(u64_to_i64).transpose()?)
            .bind(w.started_at_unix)
            .execute(&mut *tx)
            .await
            .context("insert hot_wallet")?;
        }
        match s.pin {
            Some(pk) => {
                sqlx::query::query(
                    r#"
                    INSERT INTO meta (key, value)
                    VALUES ('pin', ?)
                    ON CONFLICT(key) DO UPDATE SET value = excluded.value
                    "#,
                )
                .bind(pk.to_string())
                .execute(&mut *tx)
                .await
                .context("save pin")?;
            }
            None => {
                sqlx::query::query("DELETE FROM meta WHERE key = 'pin'")
                    .execute(&mut *tx)
                    .await
                    .context("clear pin")?;
            }
        }
        tx.commit().await.context("commit follow")?;
        Ok(())
    }

    pub async fn upsert_armed(&self, a: &ArmedMint) -> anyhow::Result<()> {
        sqlx::query::query(
            r#"
            INSERT INTO armed_mints (mint, curve, launcher, ts, already_bought, already_attempted)
            VALUES (?, ?, ?, ?, 0, 0)
            ON CONFLICT(mint) DO UPDATE SET
              curve = excluded.curve,
              launcher = excluded.launcher,
              ts = excluded.ts
            "#,
        )
        .bind(a.mint.to_string())
        .bind(a.curve.map(|c| c.to_string()))
        .bind(a.launcher.to_string())
        .bind(a.ts_unix)
        .execute(&self.pool)
        .await
        .context("upsert armed mint")?;
        Ok(())
    }

    pub async fn mark_bought(&self, mint: &Pubkey) -> anyhow::Result<()> {
        sqlx::query::query("UPDATE armed_mints SET already_bought = 1 WHERE mint = ?")
            .bind(mint.to_string())
            .execute(&self.pool)
            .await
            .context("mark bought")?;
        Ok(())
    }

    pub async fn mark_attempted(&self, mint: &Pubkey) -> anyhow::Result<()> {
        sqlx::query::query("UPDATE armed_mints SET already_attempted = 1 WHERE mint = ?")
            .bind(mint.to_string())
            .execute(&self.pool)
            .await
            .context("mark attempted")?;
        Ok(())
    }

    pub async fn clear_attempted(&self, mint: &Pubkey) -> anyhow::Result<()> {
        sqlx::query::query("UPDATE armed_mints SET already_attempted = 0 WHERE mint = ?")
            .bind(mint.to_string())
            .execute(&self.pool)
            .await
            .context("clear attempted")?;
        Ok(())
    }

    pub async fn is_bought(&self, mint: &Pubkey) -> anyhow::Result<bool> {
        let row = sqlx::query::query("SELECT already_bought FROM armed_mints WHERE mint = ?")
            .bind(mint.to_string())
            .fetch_optional(&self.pool)
            .await
            .context("is bought")?;
        Ok(row
            .map(|row| row.get::<i64, _>("already_bought") != 0)
            .unwrap_or(false))
    }

    pub async fn is_attempted(&self, mint: &Pubkey) -> anyhow::Result<bool> {
        let row = sqlx::query::query("SELECT already_attempted FROM armed_mints WHERE mint = ?")
            .bind(mint.to_string())
            .fetch_optional(&self.pool)
            .await
            .context("is attempted")?;
        Ok(row
            .map(|row| row.get::<i64, _>("already_attempted") != 0)
            .unwrap_or(false))
    }

    pub async fn load_armed(&self) -> anyhow::Result<Vec<ArmedMint>> {
        let rows = sqlx::query::query(
            "SELECT mint, curve, launcher, ts FROM armed_mints ORDER BY ts, mint",
        )
        .fetch_all(&self.pool)
        .await
        .context("load armed_mints")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(ArmedMint {
                mint: parse_pubkey(&row.try_get::<String, _>("mint")?, "armed_mints.mint")?,
                curve: row
                    .try_get::<Option<String>, _>("curve")?
                    .map(|c| parse_pubkey(&c, "armed_mints.curve"))
                    .transpose()?,
                launcher: parse_pubkey(
                    &row.try_get::<String, _>("launcher")?,
                    "armed_mints.launcher",
                )?,
                ts_unix: row.try_get("ts")?,
            });
        }
        Ok(out)
    }

    pub async fn save_globals(&self, g: &Globals) -> anyhow::Result<()> {
        let value = serde_json::to_string(g).context("serialize globals")?;
        sqlx::query::query(
            r#"
            INSERT INTO meta (key, value)
            VALUES ('globals', ?)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            "#,
        )
        .bind(value)
        .execute(&self.pool)
        .await
        .context("save globals")?;
        Ok(())
    }

    pub async fn load_globals(&self) -> anyhow::Result<Option<Globals>> {
        let row = sqlx::query::query("SELECT value FROM meta WHERE key = 'globals'")
            .fetch_optional(&self.pool)
            .await
            .context("load globals")?;
        match row {
            Some(row) => {
                let value: String = row.try_get("value")?;
                Ok(Some(
                    serde_json::from_str(&value).context("parse meta.globals")?,
                ))
            }
            None => Ok(None),
        }
    }

    pub async fn save_position(&self, pos: &OpenPosition) -> anyhow::Result<()> {
        let exit_json = serde_json::to_string(&pos.exit).context("serialize exit")?;
        let marks_json = serde_json::to_string(&MarksPersist {
            marks: pos.marks.clone(),
            token_decimals: pos.token_decimals,
        })
        .context("serialize marks")?;
        let mint = pos.mint.to_string();
        let pool = pos.pool.to_string();
        let lane = if pos.lane.is_empty() {
            default_lane()
        } else {
            pos.lane.clone()
        };
        let updated = sqlx::query::query(
            r#"
            UPDATE positions
            SET pool = ?, status = 'open', exit_json = ?, marks_json = ?, lane = ?
            WHERE mint = ? AND status = 'open'
            "#,
        )
        .bind(&pool)
        .bind(&exit_json)
        .bind(&marks_json)
        .bind(&lane)
        .bind(&mint)
        .execute(&self.pool)
        .await
        .context("update open position")?;
        if updated.rows_affected() == 0 {
            sqlx::query::query(
                r#"
                INSERT INTO positions (mint, pool, status, exit_json, marks_json, lane)
                VALUES (?, ?, 'open', ?, ?, ?)
                "#,
            )
            .bind(&mint)
            .bind(&pool)
            .bind(&exit_json)
            .bind(&marks_json)
            .bind(&lane)
            .execute(&self.pool)
            .await
            .context("insert open position")?;
        }
        Ok(())
    }

    pub async fn load_open_positions(&self) -> anyhow::Result<Vec<OpenPosition>> {
        let rows = sqlx::query::query(
            r#"
            SELECT mint, pool, exit_json, marks_json, lane
            FROM positions
            WHERE status = 'open'
            ORDER BY id
            "#,
        )
        .fetch_all(&self.pool)
        .await
        .context("load open positions")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(open_position_from_row(&row)?);
        }
        Ok(out)
    }

    pub async fn load_open_position(&self) -> anyhow::Result<Option<OpenPosition>> {
        Ok(self.load_open_positions().await?.into_iter().next())
    }

    pub async fn close_position(&self, mint: &Pubkey) -> anyhow::Result<()> {
        sqlx::query::query(
            "UPDATE positions SET status = 'closed' WHERE mint = ? AND status = 'open'",
        )
        .bind(mint.to_string())
        .execute(&self.pool)
        .await
        .context("close position")?;
        Ok(())
    }

    pub async fn load_tape(&self) -> anyhow::Result<Vec<TapeRow>> {
        let rows = sqlx::query::query("SELECT kind, reason, mint FROM tape ORDER BY id")
            .fetch_all(&self.pool)
            .await
            .context("load tape")?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(TapeRow {
                kind: row.try_get("kind")?,
                reason: row.try_get("reason")?,
                mint: row.try_get("mint")?,
            });
        }
        Ok(out)
    }

    pub async fn insert_tape(
        &self,
        kind: &str,
        reason: &str,
        mint: Option<&Pubkey>,
    ) -> anyhow::Result<()> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        sqlx::query::query(
            "INSERT INTO tape (ts, kind, reason, mint, payload) VALUES (?, ?, ?, ?, NULL)",
        )
        .bind(ts)
        .bind(kind)
        .bind(reason)
        .bind(mint.map(|m| m.to_string()))
        .execute(&self.pool)
        .await
        .context("insert tape")?;
        Ok(())
    }

    async fn load_pin(&self) -> anyhow::Result<Option<Pubkey>> {
        let row = sqlx::query::query("SELECT value FROM meta WHERE key = 'pin'")
            .fetch_optional(&self.pool)
            .await
            .context("load pin")?;
        match row {
            Some(row) => {
                let value: String = row.try_get("value")?;
                if value.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(parse_pubkey(&value, "meta.pin")?))
                }
            }
            None => Ok(None),
        }
    }

    pub async fn save_pin(&self, pin: Option<Pubkey>) -> anyhow::Result<()> {
        match pin {
            Some(pk) => {
                sqlx::query::query(
                    r#"
                    INSERT INTO meta (key, value)
                    VALUES ('pin', ?)
                    ON CONFLICT(key) DO UPDATE SET value = excluded.value
                    "#,
                )
                .bind(pk.to_string())
                .execute(&self.pool)
                .await
                .context("save pin")?;
            }
            None => {
                sqlx::query::query("DELETE FROM meta WHERE key = 'pin'")
                    .execute(&self.pool)
                    .await
                    .context("clear pin")?;
            }
        }
        Ok(())
    }
}

fn open_position_from_row(row: &SqliteRow) -> anyhow::Result<OpenPosition> {
    let persisted: MarksPersist = serde_json::from_str(&row.try_get::<String, _>("marks_json")?)
        .context("parse positions.marks_json")?;
    let lane: String = row.try_get("lane").unwrap_or_else(|_| default_lane());
    let lane = if lane.is_empty() {
        default_lane()
    } else {
        lane
    };
    Ok(OpenPosition {
        mint: parse_pubkey(&row.try_get::<String, _>("mint")?, "positions.mint")?,
        pool: parse_pubkey(&row.try_get::<String, _>("pool")?, "positions.pool")?,
        exit: serde_json::from_str(&row.try_get::<String, _>("exit_json")?)
            .context("parse positions.exit_json")?,
        token_decimals: persisted.token_decimals,
        marks: persisted.marks,
        lane,
    })
}

fn pack_id_key(id: PackId) -> &'static str {
    match id {
        PackId::A => "pack_a",
        PackId::B => "pack_b",
    }
}

fn parse_pack_id(value: &str) -> anyhow::Result<PackId> {
    match value {
        "pack_a" => Ok(PackId::A),
        "pack_b" => Ok(PackId::B),
        other => Err(anyhow!("unknown pack id: {other}")),
    }
}

fn pack_label(id: PackId) -> &'static str {
    match id {
        PackId::A => "Pack A",
        PackId::B => "Pack B",
    }
}

fn parse_pubkey(value: &str, field: &str) -> anyhow::Result<Pubkey> {
    value
        .parse()
        .map_err(|_| anyhow!("invalid pubkey in {field}: {value}"))
}

fn role_str(role: HotRole) -> &'static str {
    match role {
        HotRole::Launcher => "launcher",
        HotRole::Pending => "pending",
    }
}

fn parse_role(value: &str) -> anyhow::Result<HotRole> {
    match value {
        "launcher" => Ok(HotRole::Launcher),
        "pending" => Ok(HotRole::Pending),
        other => Err(anyhow!("invalid hot role: {other}")),
    }
}

fn u64_to_i64(n: u64) -> anyhow::Result<i64> {
    i64::try_from(n).context("hop_amount does not fit i64")
}

fn i64_to_u64(n: i64) -> anyhow::Result<u64> {
    u64::try_from(n).context("hop_amount is negative")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::follow::{seed_launcher, set_pin};
    use crate::types::{exit_profile_for_mode, ExitMode};

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn temp_sqlite() -> (tempfile::NamedTempFile, String) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let url = format!("sqlite://{}", file.path().display());
        (file, url)
    }

    #[tokio::test]
    async fn restart_does_not_double_buy() {
        let (_file, url) = temp_sqlite();
        let mint = pk(9);
        let armed = ArmedMint {
            mint,
            curve: Some(pk(8)),
            launcher: pk(1),
            ts_unix: 1_700_000_000,
        };

        let s = Store::open(&url).await.unwrap();
        s.upsert_armed(&armed).await.unwrap();
        s.mark_bought(&mint).await.unwrap();
        drop(s);

        let s = Store::open(&url).await.unwrap();
        assert!(s.is_bought(&mint).await.unwrap());
        assert!(s.load_armed().await.unwrap().iter().any(|a| a.mint == mint));
    }

    #[tokio::test]
    async fn boot_restores_hot_set_and_pin() {
        let (_file, url) = temp_sqlite();
        let mut follow = seed_launcher(pk(1), 100);
        follow.hot.push(crate::follow::HotWallet {
            pubkey: pk(2),
            role: crate::follow::HotRole::Pending,
            hop_amount_lamports: Some(50_000_000_000),
            started_at_unix: 101,
        });
        set_pin(&mut follow, Some(pk(1)));

        let s = Store::open(&url).await.unwrap();
        s.save_follow(&follow).await.unwrap();
        drop(s);

        let s = Store::open(&url).await.unwrap();
        let (loaded, pin) = s.load_follow().await.unwrap();
        assert_eq!(loaded.hot, follow.hot);
        assert_eq!(loaded.pin, Some(pk(1)));
        assert_eq!(pin, Some(pk(1)));
    }

    #[tokio::test]
    async fn resume_open_bag() {
        let (_file, url) = temp_sqlite();
        let exit = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        let marks = PositionMarks {
            entry_price: 0.001,
            mark_price: 0.0012,
            peak_price: 0.0015,
            opened_at_unix: 1_700_000_000,
            now_unix: 1_700_000_040,
            original_tokens: 1_000.0,
            remaining_tokens: 700.0,
            legs_fired: vec![true],
            seatbelt_fired_at_unix: Some(1_700_000_010),
            metro_peels: 1,
            last_metro_at_unix: Some(1_700_000_030),
            metro_high: Some(0.0014),
            runner_tokens: None,
        };
        let pos = OpenPosition {
            mint: pk(9),
            pool: pk(7),
            exit: exit.clone(),
            token_decimals: 6,
            marks: marks.clone(),
            lane: default_lane(),
        };

        let s = Store::open(&url).await.unwrap();
        s.save_position(&pos).await.unwrap();
        drop(s);

        let s = Store::open(&url).await.unwrap();
        let loaded = s.load_open_position().await.unwrap().expect("open bag");
        assert_eq!(loaded.mint, pk(9));
        assert_eq!(loaded.pool, pk(7));
        assert_eq!(loaded.exit, exit);
        assert_eq!(loaded.marks, marks);
        assert_eq!(loaded.token_decimals, 6);
        assert_eq!(loaded.lane, "leftover_early");
    }

    #[tokio::test]
    async fn save_follow_is_one_transaction() {
        let src = include_str!("store.rs");
        let start = src.find("pub async fn save_follow").expect("save_follow");
        let body = &src[start..];
        let end = body.find("pub async fn upsert_armed").unwrap_or(body.len());
        let body = &body[..end];
        assert!(body.contains("self.pool.begin()"), "{body}");
        assert!(body.contains("tx.commit()"), "{body}");
        assert!(
            !body.contains("self.save_pin"),
            "pin must commit in the same tx"
        );

        let (_file, url) = temp_sqlite();
        let mut follow = seed_launcher(pk(1), 100);
        set_pin(&mut follow, Some(pk(1)));
        let s = Store::open(&url).await.unwrap();
        s.save_follow(&follow).await.unwrap();
        let (loaded, pin) = s.load_follow().await.unwrap();
        assert_eq!(loaded.hot, follow.hot);
        assert_eq!(pin, Some(pk(1)));
    }

    #[tokio::test]
    async fn globals_round_trip_size_tip_exit() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        assert!(s.load_globals().await.unwrap().is_none());
        let mut exit = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        exit.max_hold_secs = Some(7200);
        s.save_globals(&Globals {
            buy_sol: 1.0,
            jito_tip_sol: 0.002,
            exit: exit.clone(),
            cap_sol: Some(0.15),
            jito_tip_routine_sol: Some(0.0001),
            leftover_sol: Some(1.0),
            pack_a_sol: Some(0.05),
            pack_b_sol: Some(0.05),
        })
        .await
        .unwrap();
        let loaded = s.load_globals().await.unwrap().expect("globals");
        assert!((loaded.buy_sol - 1.0).abs() < 1e-12);
        assert!((loaded.jito_tip_sol - 0.002).abs() < 1e-12);
        assert_eq!(loaded.exit, exit);
        assert!((loaded.cap_sol.unwrap() - 0.15).abs() < 1e-12);
        assert!((loaded.leftover_sol.unwrap() - 1.0).abs() < 1e-12);
    }

    #[tokio::test]
    async fn old_globals_json_without_cap_still_parses() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        let exit = exit_profile_for_mode(ExitMode::Metronome).unwrap();
        let raw = serde_json::json!({
            "buy_sol": 0.5,
            "jito_tip_sol": 0.001,
            "exit": exit,
        });
        sqlx::query::query("INSERT INTO meta (key, value) VALUES ('globals', ?)")
            .bind(raw.to_string())
            .execute(&s.pool)
            .await
            .unwrap();
        let loaded = s.load_globals().await.unwrap().expect("globals");
        assert!((loaded.buy_sol - 0.5).abs() < 1e-12);
        assert!(loaded.cap_sol.is_none());
        assert!(loaded.leftover_sol.is_none());
    }

    fn sample_open(mint: Pubkey, pool: Pubkey) -> OpenPosition {
        sample_open_lane(mint, pool, DEFAULT_LANE)
    }

    fn sample_open_lane(mint: Pubkey, pool: Pubkey, lane: &str) -> OpenPosition {
        OpenPosition {
            mint,
            pool,
            exit: exit_profile_for_mode(ExitMode::Metronome).unwrap(),
            token_decimals: 6,
            marks: PositionMarks {
                entry_price: 0.001,
                mark_price: 0.001,
                peak_price: 0.001,
                opened_at_unix: 1_700_000_000,
                now_unix: 1_700_000_000,
                original_tokens: 100.0,
                remaining_tokens: 100.0,
                legs_fired: vec![false],
                seatbelt_fired_at_unix: None,
                metro_peels: 0,
                last_metro_at_unix: None,
                metro_high: None,
                runner_tokens: None,
            },
            lane: lane.to_string(),
        }
    }

    #[tokio::test]
    async fn seed_loads_pack_a_atub_pair() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        let loaded = s.load_roster().await.unwrap();
        let seeded = crate::detect::PackRoster::seeded();
        let seeded_a = seeded
            .packs
            .iter()
            .find(|p| p.id == crate::detect::PackId::A)
            .expect("seeded pack a");
        let loaded_a = loaded
            .packs
            .iter()
            .find(|p| p.id == crate::detect::PackId::A)
            .expect("loaded pack a");
        assert_eq!(loaded_a.opener_pairs, seeded_a.opener_pairs);
        assert_eq!(loaded_a.opener_pairs.len(), 1);
        assert_eq!(loaded_a.opener_pairs[0].a, seeded_a.opener_pairs[0].a);
        assert!(loaded_a.enabled);
    }

    #[tokio::test]
    async fn try_insert_first_buy_second_call_returns_false() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        let mint = pk(9);
        let pair = crate::detect::PackRoster::seeded()
            .packs
            .iter()
            .find(|p| p.id == crate::detect::PackId::A)
            .expect("seeded pack a")
            .opener_pairs[0];
        let wallets = [pair.a, pair.b];
        assert!(s
            .try_insert_first_buy(crate::detect::PackId::A, &mint, &wallets)
            .await
            .unwrap());
        assert!(
            !s.try_insert_first_buy(crate::detect::PackId::A, &mint, &wallets)
                .await
                .unwrap(),
            "second insert of the same pack+mint must be false and must not overwrite"
        );
    }

    #[tokio::test]
    async fn load_open_positions_returns_two_opens() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        s.save_position(&sample_open(pk(9), pk(7))).await.unwrap();
        s.save_position(&sample_open_lane(pk(10), pk(8), "pack_a"))
            .await
            .unwrap();
        let opens = s.load_open_positions().await.unwrap();
        assert_eq!(opens.len(), 2);
        let mints: Vec<_> = opens.iter().map(|p| p.mint).collect();
        assert!(mints.contains(&pk(9)));
        assert!(mints.contains(&pk(10)));
        assert_eq!(
            opens.iter().find(|p| p.mint == pk(9)).unwrap().lane,
            "leftover_early"
        );
        assert_eq!(
            opens.iter().find(|p| p.mint == pk(10)).unwrap().lane,
            "pack_a"
        );
        let first = s.load_open_position().await.unwrap().expect("compat first");
        assert_eq!(first.mint, opens[0].mint);
    }

    #[tokio::test]
    async fn close_position_leaves_the_other_open() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        s.save_position(&sample_open(pk(9), pk(7))).await.unwrap();
        s.save_position(&sample_open(pk(10), pk(8))).await.unwrap();
        s.close_position(&pk(9)).await.unwrap();
        let opens = s.load_open_positions().await.unwrap();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].mint, pk(10));
        assert!(s.load_open_position().await.unwrap().is_some());
    }

    #[tokio::test]
    async fn last_ys_slot_round_trips() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        assert_eq!(s.load_last_ys_slot().await.unwrap(), None);
        s.save_last_ys_slot(42).await.unwrap();
        assert_eq!(s.load_last_ys_slot().await.unwrap(), Some(42));
        s.save_last_ys_slot(99).await.unwrap();
        assert_eq!(s.load_last_ys_slot().await.unwrap(), Some(99));
    }

    #[tokio::test]
    async fn last_ys_slot_is_monotonic_under_reorder() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        s.save_last_ys_slot(100).await.unwrap();
        s.save_last_ys_slot(90).await.unwrap();
        assert_eq!(s.load_last_ys_slot().await.unwrap(), Some(100));
        s.save_last_ys_slot(101).await.unwrap();
        assert_eq!(s.load_last_ys_slot().await.unwrap(), Some(101));
    }

    #[tokio::test]
    async fn try_claim_candidate_second_call_returns_false() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        let mint = pk(9);
        assert!(s
            .try_claim_candidate(&mint, "leftover_early", "leftover_create", None)
            .await
            .unwrap());
        assert!(
            !s.try_claim_candidate(&mint, "pack_a", "pack_first_buy", None)
                .await
                .unwrap(),
            "second claim must lose; first lane keeps the mint"
        );
        let loaded = s.load_candidates().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].owner_lane, "leftover_early");
    }

    #[tokio::test]
    async fn candidate_round_trips() {
        let (_file, url) = temp_sqlite();
        let s = Store::open(&url).await.unwrap();
        let row = CandidateRow {
            mint: pk(9),
            owner_lane: "pack_a".to_string(),
            corroboration: "dbc".to_string(),
            pool: Some(pk(7)),
            dev: Some(pk(1)),
            state: "open".to_string(),
        };
        s.save_candidate(&row).await.unwrap();
        let loaded = s.load_candidates().await.unwrap();
        assert_eq!(loaded, vec![row.clone()]);
        s.save_candidate(&CandidateRow {
            corroboration: "dbc,pack_b".to_string(),
            ..row.clone()
        })
        .await
        .unwrap();
        let loaded = s.load_candidates().await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].corroboration, "dbc,pack_b");
        assert_eq!(loaded[0].mint, pk(9));
    }
}
