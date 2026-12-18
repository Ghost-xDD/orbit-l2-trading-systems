//! Roster storage + in-memory mirror. Mirrors `control::ControlState`'s
//! DB-first-then-memory pattern exactly (see the plan's "Runtime-editable
//! roster" section): every mutation writes the `leaders` row FIRST, then
//! updates the in-memory copy, so a crash between the two can only ever
//! *lose* the in-memory edit, never the durable one — and boot reloads from
//! the DB.
//!
//! M1 ships the DB-backed data model + `COPY_LEADERS` boot seeding — the
//! watcher reads the roster from here, not from env, directly. The live
//! hot-swap admin endpoints (`/control/leaders` GET/POST/toggle/DELETE) and
//! dashboard panel land in M4; the mutation methods below are already wired
//! for that milestone to call, unexercised until then.

use crate::store::Store;
use crate::types::LeaderConfig;
use anyhow::{anyhow, bail, Result};
use std::sync::{Arc, RwLock};
use tokio::sync::watch;

/// Parse `COPY_LEADERS` — see `Config::copy_leaders`'s doc comment for the
/// exact grammar. Hand-rolled rather than `envy`'s comma-split `Vec<T>`
/// support, which only handles flat scalar element types, not a leader's
/// structured sub-fields — same "envy can't do this natively" reason
/// `config::de_u128` hand-rolls its own `deserialize_with`.
pub fn parse_copy_leaders(raw: &str) -> Result<Vec<LeaderConfig>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_one_leader)
        .collect()
}

fn parse_one_leader(entry: &str) -> Result<LeaderConfig> {
    let fields: Vec<&str> = entry.split(':').collect();
    if fields.len() != 7 {
        bail!(
            "COPY_LEADERS entry '{entry}' has {} fields, want 7 \
             (address:handle:size_weth:mc_floor_weth:mc_ceiling_weth:min_buy_weth:exit_mode)",
            fields.len()
        );
    }
    let address = fields[0].trim().to_ascii_lowercase();
    if address.parse::<alloy::primitives::Address>().is_err() {
        bail!("COPY_LEADERS entry '{entry}': '{address}' is not a valid address");
    }
    let parse_opt_f64 = |s: &str, field: &str| -> Result<Option<f64>> {
        let s = s.trim();
        if s.is_empty() {
            return Ok(None);
        }
        s.parse::<f64>()
            .map(Some)
            .map_err(|e| anyhow!("COPY_LEADERS entry '{entry}': bad {field} '{s}': {e}"))
    };
    let size_weth = fields[2].trim().parse::<f64>().map_err(|e| {
        anyhow!(
            "COPY_LEADERS entry '{entry}': bad size_weth '{}': {e}",
            fields[2]
        )
    })?;
    let mc_floor_weth = parse_opt_f64(fields[3], "mc_floor_weth")?;
    let mc_ceiling_weth = parse_opt_f64(fields[4], "mc_ceiling_weth")?;
    let min_buy_weth = fields[5].trim().parse::<f64>().map_err(|e| {
        anyhow!(
            "COPY_LEADERS entry '{entry}': bad min_buy_weth '{}': {e}",
            fields[5]
        )
    })?;
    let exit_mode = fields[6].trim().to_ascii_lowercase();
    if !crate::types::VALID_EXIT_MODES.contains(&exit_mode.as_str()) {
        bail!(
            "COPY_LEADERS entry '{entry}': exit_mode '{exit_mode}' must be one of {:?}",
            crate::types::VALID_EXIT_MODES
        );
    }
    Ok(LeaderConfig {
        address,
        handle: fields[1].trim().to_string(),
        enabled: true,
        size_weth,
        mc_floor_weth,
        mc_ceiling_weth,
        min_buy_weth,
        exit_mode,
        copy_gate_enabled: true,
        max_revm_price_gap_bps: 2_500,
        max_haircut_bps: 350,
        prevent_reentry: false,
        personal_tp_mult: 2.0,
        personal_tp_pct: 50,
        max_hold_secs: None,
        stop_loss_enabled: true,
        // Env grammar has no copy_role field — default solo (migration 0044).
        copy_role: "solo".into(),
    })
}

/// Read-mostly in-memory mirror of the `leaders` table. Reads (`leaders`,
/// `active_leaders`, `find`) are a lock + cheap `Vec` clone — the watcher
/// snapshots it once per WS (re)connect, never holding the lock across an
/// await.
pub struct RosterState {
    inner: RwLock<Vec<LeaderConfig>>,
    generation: watch::Sender<u64>,
}

impl RosterState {
    /// Seed the `leaders` table from `COPY_LEADERS` (idempotent — see
    /// `Store::seed_leaders`), then load the resulting table as the hot
    /// mirror. Called once at boot.
    pub async fn load(store: &Store, copy_leaders_env: &str) -> Result<Arc<Self>> {
        let seed = parse_copy_leaders(copy_leaders_env)?;
        if !seed.is_empty() {
            store.seed_leaders(&seed).await?;
        }
        let leaders = store.list_leaders().await?;
        tracing::info!(
            count = leaders.len(),
            enabled = leaders.iter().filter(|l| l.enabled).count(),
            "copytrade roster loaded"
        );
        let (generation, _) = watch::channel(0);
        Ok(Arc::new(Self {
            inner: RwLock::new(leaders),
            generation,
        }))
    }

    /// In-memory constructor (tests).
    pub fn new(leaders: Vec<LeaderConfig>) -> Arc<Self> {
        let (generation, _) = watch::channel(0);
        Arc::new(Self {
            inner: RwLock::new(leaders),
            generation,
        })
    }

    pub fn leaders(&self) -> Vec<LeaderConfig> {
        self.inner.read().unwrap().clone()
    }

    /// Enabled leaders only — what the watcher actually subscribes to /
    /// copies from.
    pub fn active_leaders(&self) -> Vec<LeaderConfig> {
        self.inner
            .read()
            .unwrap()
            .iter()
            .filter(|l| l.enabled)
            .cloned()
            .collect()
    }

    pub fn find(&self, address: &str) -> Option<LeaderConfig> {
        self.inner
            .read()
            .unwrap()
            .iter()
            .find(|l| l.address == address)
            .cloned()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    fn notify_changed(&self) {
        self.generation
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }

    /// DB-first, then mirror (M4 admin add/edit) — see the type doc comment.
    pub async fn upsert(&self, store: &Store, leader: LeaderConfig) -> Result<()> {
        store.upsert_leader(&leader).await?;
        {
            let mut guard = self.inner.write().unwrap();
            guard.retain(|l| l.address != leader.address);
            guard.push(leader);
        }
        self.notify_changed();
        Ok(())
    }

    /// DB-first, then mirror (M4 admin toggle).
    pub async fn set_enabled(&self, store: &Store, address: &str, enabled: bool) -> Result<()> {
        store.set_leader_enabled(address, enabled).await?;
        {
            let mut guard = self.inner.write().unwrap();
            if let Some(l) = guard.iter_mut().find(|l| l.address == address) {
                l.enabled = enabled;
            }
        }
        self.notify_changed();
        Ok(())
    }

    /// DB-first, then mirror (M4 admin delete). Doesn't touch any position's
    /// `entry_leader` — see migration `0014`'s doc comment.
    pub async fn remove(&self, store: &Store, address: &str) -> Result<()> {
        store.delete_leader(address).await?;
        self.inner.write().unwrap().retain(|l| l.address != address);
        self.notify_changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leader(overrides: &str) -> String {
        overrides.to_string()
    }

    #[test]
    fn parses_the_locked_v1_roster_default() {
        let raw =
            "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6:HunterOnlyETH:0.0075::81:0.016:mirror;\
                   0x3391a39a1b508e54a361924a26056c01c1c2c07d:Reljoo:0.0025:9.5::0.016:mirror";
        let leaders = parse_copy_leaders(raw).unwrap();
        assert_eq!(leaders.len(), 2);
        assert_eq!(
            leaders[0].address,
            "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6"
        );
        assert_eq!(leaders[0].handle, "HunterOnlyETH");
        assert_eq!(leaders[0].size_weth, 0.0075);
        assert_eq!(leaders[0].mc_floor_weth, None);
        assert_eq!(leaders[0].mc_ceiling_weth, Some(81.0));
        assert!(leaders[0].mirrors_exits());
        assert_eq!(leaders[1].mc_floor_weth, Some(9.5));
        assert_eq!(leaders[1].mc_ceiling_weth, None);
    }

    #[test]
    fn empty_string_is_an_empty_roster_not_an_error() {
        assert_eq!(parse_copy_leaders("").unwrap().len(), 0);
        assert_eq!(parse_copy_leaders("   ").unwrap().len(), 0);
    }

    #[test]
    fn rejects_wrong_field_count() {
        assert!(parse_copy_leaders(leader("0xabc:handle:0.01").as_str()).is_err());
    }

    #[test]
    fn rejects_invalid_address() {
        assert!(
            parse_copy_leaders(leader("not_an_address:handle:0.01::100:0.01:mirror").as_str())
                .is_err()
        );
    }

    #[test]
    fn rejects_invalid_exit_mode() {
        let a = "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6";
        assert!(parse_copy_leaders(&leader(&format!("{a}:handle:0.01::100:0.01:yolo"))).is_err());
    }

    #[test]
    fn accepts_all_five_valid_exit_modes() {
        // B3-0/B3 (2026-07-26 plan): mirror_proportional and follow_leader
        // are new, five-way legal values overall.
        let a = "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6";
        for mode in crate::types::VALID_EXIT_MODES {
            let parsed = parse_copy_leaders(&leader(&format!("{a}:handle:0.01::100:0.01:{mode}")))
                .unwrap_or_else(|e| panic!("exit_mode '{mode}' should be valid: {e}"));
            assert_eq!(parsed[0].exit_mode, mode);
        }
    }

    // ---- B3-0: mirrors_exits() / uses_proportional_mirror() / exit_policy_str() ----

    fn leader_with_exit_mode(exit_mode: &str) -> LeaderConfig {
        LeaderConfig {
            address: "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6".into(),
            handle: "test".into(),
            enabled: true,
            size_weth: 0.01,
            mc_floor_weth: None,
            mc_ceiling_weth: None,
            min_buy_weth: 0.0,
            exit_mode: exit_mode.into(),
            copy_gate_enabled: true,
            max_revm_price_gap_bps: 2_500,
            max_haircut_bps: 350,
            prevent_reentry: false,
            personal_tp_mult: 2.0,
            personal_tp_pct: 50,
            max_hold_secs: None,
            stop_loss_enabled: true,
            copy_role: "solo".into(),
        }
    }

    #[test]
    fn mirrors_exits_is_true_for_every_mode_except_backstop_only() {
        for mode in crate::types::VALID_EXIT_MODES {
            let expect_mirrors = mode != "backstop_only";
            assert_eq!(
                leader_with_exit_mode(mode).mirrors_exits(),
                expect_mirrors,
                "mirrors_exits() wrong for exit_mode '{mode}'"
            );
        }
    }

    #[test]
    fn uses_proportional_mirror_only_for_mirror_proportional_and_follow_leader() {
        assert!(!leader_with_exit_mode("mirror").uses_proportional_mirror());
        assert!(leader_with_exit_mode("mirror_proportional").uses_proportional_mirror());
        assert!(!leader_with_exit_mode("backstop_only").uses_proportional_mirror());
        assert!(!leader_with_exit_mode("tp_half_hold").uses_proportional_mirror());
        assert!(leader_with_exit_mode("follow_leader").uses_proportional_mirror());
    }

    #[test]
    fn exit_policy_str_only_diverges_for_tp_half_hold_and_follow_leader() {
        assert_eq!(leader_with_exit_mode("mirror").exit_policy_str(), "ladder");
        assert_eq!(
            leader_with_exit_mode("mirror_proportional").exit_policy_str(),
            "ladder"
        );
        assert_eq!(
            leader_with_exit_mode("backstop_only").exit_policy_str(),
            "ladder"
        );
        assert_eq!(
            leader_with_exit_mode("tp_half_hold").exit_policy_str(),
            "tp_half_hold"
        );
        assert_eq!(
            leader_with_exit_mode("follow_leader").exit_policy_str(),
            "follow_leader"
        );
    }

    #[test]
    fn active_leaders_filters_disabled() {
        let a = "0x7a2363a401b2340c7941dd2eeff0196a5078d2e6".to_string();
        let b = "0x3391a39a1b508e54a361924a26056c01c1c2c07d".to_string();
        let roster = RosterState::new(vec![
            LeaderConfig {
                address: a.clone(),
                handle: "A".into(),
                enabled: true,
                size_weth: 0.01,
                mc_floor_weth: None,
                mc_ceiling_weth: None,
                min_buy_weth: 0.0,
                exit_mode: "mirror".into(),
                copy_gate_enabled: true,
                max_revm_price_gap_bps: 2_500,
                max_haircut_bps: 350,
                prevent_reentry: false,
                personal_tp_mult: 2.0,
                personal_tp_pct: 50,
                max_hold_secs: None,
                stop_loss_enabled: true,
                copy_role: "solo".into(),
            },
            LeaderConfig {
                address: b,
                handle: "B".into(),
                enabled: false,
                size_weth: 0.01,
                mc_floor_weth: None,
                mc_ceiling_weth: None,
                min_buy_weth: 0.0,
                exit_mode: "mirror".into(),
                copy_gate_enabled: true,
                max_revm_price_gap_bps: 2_500,
                max_haircut_bps: 350,
                prevent_reentry: false,
                personal_tp_mult: 2.0,
                personal_tp_pct: 50,
                max_hold_secs: None,
                stop_loss_enabled: true,
                copy_role: "solo".into(),
            },
        ]);
        let active = roster.active_leaders();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].address, a);
    }

    #[tokio::test]
    async fn change_notification_advances_generation() {
        let roster = RosterState::new(Vec::new());
        let mut changes = roster.subscribe();
        roster.notify_changed();
        changes.changed().await.expect("sender remains alive");
        assert_eq!(*changes.borrow(), 1);
    }
}
