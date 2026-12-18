use super::Store;
use anyhow::Result;
use sqlx::Row;

#[derive(Debug, Clone)]
pub struct LaunchpadSurfaceRow {
    pub surface_hash: String,
    pub family_hash: String,
    pub tx_to: String,
    pub selector: String,
    pub unlocker: Option<String>,
    pub unlocker_codehash: Option<String>,
    pub hooks: Vec<String>,
    pub hook_codehash: Option<String>,
    pub gate_state: String,
    pub adapter_id: Option<String>,
    pub buy_ok_count: i64,
    pub sell_ok_count: i64,
    pub missed_buy_count: i64,
    pub missed_notional_weth: f64,
    pub example_tx: String,
}

impl Store {
    /// Upsert one observed surface. Returns `true` when this `family_hash` had
    /// never been seen before — the caller alerts on that, once per family,
    /// rather than on every leader buy.
    ///
    /// Counters accumulate (`missed_*` in particular) so the gated-miss
    /// inventory can be ranked by missed notional. `adapter_id` is an optional
    /// inventory label only (Phase 1 execution was cancelled).
    pub async fn upsert_launchpad_surface(
        &self,
        chain_id: i64,
        row: &LaunchpadSurfaceRow,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let known: i64 =
            sqlx::query_scalar("SELECT count(*) FROM launchpad_surfaces WHERE family_hash = $1")
                .bind(&row.family_hash)
                .fetch_one(&mut *tx)
                .await?;

        sqlx::query(
            "INSERT INTO launchpad_surfaces (
                chain_id, surface_hash, family_hash, tx_to, selector, unlocker,
                unlocker_codehash, hooks, hook_codehash, gate_state, adapter_id,
                buy_ok_count, sell_ok_count, missed_buy_count,
                missed_notional_weth, example_tx, last_seen_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16, now())
             ON CONFLICT (surface_hash) DO UPDATE SET
                gate_state = CASE
                    WHEN EXCLUDED.gate_state = 'unknown' THEN launchpad_surfaces.gate_state
                    WHEN launchpad_surfaces.gate_state = 'confirmed' THEN 'confirmed'
                    ELSE EXCLUDED.gate_state
                END,
                unlocker = COALESCE(EXCLUDED.unlocker, launchpad_surfaces.unlocker),
                unlocker_codehash = COALESCE(EXCLUDED.unlocker_codehash, launchpad_surfaces.unlocker_codehash),
                hook_codehash = COALESCE(EXCLUDED.hook_codehash, launchpad_surfaces.hook_codehash),
                buy_ok_count = launchpad_surfaces.buy_ok_count + EXCLUDED.buy_ok_count,
                sell_ok_count = launchpad_surfaces.sell_ok_count + EXCLUDED.sell_ok_count,
                missed_buy_count = launchpad_surfaces.missed_buy_count + EXCLUDED.missed_buy_count,
                missed_notional_weth = launchpad_surfaces.missed_notional_weth + EXCLUDED.missed_notional_weth,
                last_seen_at = now()",
        )
        .bind(chain_id)
        .bind(&row.surface_hash)
        .bind(&row.family_hash)
        .bind(&row.tx_to)
        .bind(&row.selector)
        .bind(&row.unlocker)
        .bind(&row.unlocker_codehash)
        .bind(&row.hooks)
        .bind(&row.hook_codehash)
        .bind(&row.gate_state)
        .bind(&row.adapter_id)
        .bind(row.buy_ok_count)
        .bind(row.sell_ok_count)
        .bind(row.missed_buy_count)
        .bind(row.missed_notional_weth)
        .bind(&row.example_tx)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(known == 0)
    }

    /// Untagged gated-miss inventory, most valuable miss first.
    pub async fn launchpad_surfaces_without_adapter(
        &self,
        limit: i64,
    ) -> Result<Vec<LaunchpadSurfaceRow>> {
        let rows = sqlx::query(
            "SELECT surface_hash, family_hash, tx_to, selector, unlocker,
                    unlocker_codehash, hooks, hook_codehash, gate_state, adapter_id,
                    buy_ok_count, sell_ok_count, missed_buy_count,
                    missed_notional_weth, example_tx
             FROM launchpad_surfaces
             WHERE adapter_id IS NULL
             ORDER BY missed_notional_weth DESC, missed_buy_count DESC
             LIMIT $1",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| LaunchpadSurfaceRow {
                surface_hash: r.get("surface_hash"),
                family_hash: r.get("family_hash"),
                tx_to: r.get("tx_to"),
                selector: r.get("selector"),
                unlocker: r.get("unlocker"),
                unlocker_codehash: r.get("unlocker_codehash"),
                hooks: r.get("hooks"),
                hook_codehash: r.get("hook_codehash"),
                gate_state: r.get("gate_state"),
                adapter_id: r.get("adapter_id"),
                buy_ok_count: r.get("buy_ok_count"),
                sell_ok_count: r.get("sell_ok_count"),
                missed_buy_count: r.get("missed_buy_count"),
                missed_notional_weth: r.get("missed_notional_weth"),
                example_tx: r.get("example_tx"),
            })
            .collect())
    }

    /// Attach an inventory label to every instance of a family. Labels are
    /// bookkeeping only — they do not enable execution (Phase 1 cancelled).
    pub async fn set_launchpad_adapter(&self, family_hash: &str, adapter_id: &str) -> Result<()> {
        sqlx::query("UPDATE launchpad_surfaces SET adapter_id = $2 WHERE family_hash = $1")
            .bind(family_hash)
            .bind(adapter_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn launchpad_adapter_for_family(&self, family_hash: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT adapter_id FROM launchpad_surfaces
             WHERE family_hash = $1 AND adapter_id IS NOT NULL LIMIT 1",
        )
        .bind(family_hash)
        .fetch_optional(&self.pool)
        .await?
        .flatten())
    }

    /// Read the durable `gate_state` for a family. Missing rows map to
    /// `Unknown` so `FamilyClassCache` can fail closed without treating
    /// "never seen" as ungated.
    pub async fn launchpad_gate_state_for_family(
        &self,
        family_hash: &str,
    ) -> Result<crate::venues::launchpad::GateState> {
        use crate::venues::launchpad::GateState;
        let raw: Option<String> = sqlx::query_scalar(
            "SELECT gate_state FROM launchpad_surfaces WHERE family_hash = $1 LIMIT 1",
        )
        .bind(family_hash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(raw
            .as_deref()
            .map(GateState::from_db)
            .unwrap_or(GateState::Unknown))
    }
}
