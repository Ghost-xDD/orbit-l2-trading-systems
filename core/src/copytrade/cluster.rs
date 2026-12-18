//! Cluster mode state machine — scout on first NEO/Yoda signal, confirm on
//! the second wallet within a sliding window. Pure in-memory; Task 7 wires
//! feed + `cluster_events` persistence.

use crate::control::ControlState;
use crate::copytrade::feed_decode::DecodedSwap;
use crate::venues::PoolKey;
use alloy::primitives::{address, Address};
use std::collections::HashMap;

/// Yoda — cluster trigger/confirm wallet (v1 pair with [`NEO`]).
pub const YODA: Address = address!("371903abb32f5f69b536b77495e92adedfea25da");
/// NEO — cluster trigger/confirm wallet (v1 pair with [`YODA`]).
pub const NEO: Address = address!("e28601398a5448d1147e6e8b0e0c6d686f0d216d");

#[derive(Debug, Clone)]
pub struct ClusterConfig {
    pub cluster_window_secs: u64,
    pub cluster_scout_weth: f64,
    pub cluster_confirm_weth: f64,
    pub cluster_neo_min_buy_weth: f64,
}

pub fn default_config() -> ClusterConfig {
    crate::types::ClusterParams::default().into()
}

impl From<crate::types::ClusterParams> for ClusterConfig {
    fn from(p: crate::types::ClusterParams) -> Self {
        Self {
            cluster_window_secs: p.window_secs,
            cluster_scout_weth: p.scout_weth,
            cluster_confirm_weth: p.confirm_weth,
            cluster_neo_min_buy_weth: p.neo_min_buy_weth,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClusterEntry {
    pub wallet: Address,
    pub token: Address,
    pub timestamp_ms: u64,
    pub size_eth: f64,
    pub venue: &'static str,
}

#[derive(Debug, Clone)]
struct TokenWindow {
    window_id: String,
    entries: Vec<ClusterEntry>,
}

#[derive(Debug)]
pub struct ClusterState {
    config: ClusterConfig,
    windows: HashMap<Address, TokenWindow>,
}

/// Decision from [`ClusterState::on_signal`].
#[derive(Debug, Clone)]
pub enum ClusterDecision {
    Scout {
        token: Address,
        size_eth: f64,
        pool_key: Option<PoolKey>,
    },
    Confirm {
        token: Address,
        add_size_eth: f64,
        pool_key: Option<PoolKey>,
    },
    Skip {
        reason: SkipReason,
    },
}

/// Skip reasons from findings §5.7 (snake_case via [`SkipReason::as_str`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    UnknownSelector,
    BelowMinSize,
    DedupWithinWindow,
    /// TxDedup already holds this hash (in-flight or completed).
    DedupBusy,
    AlreadyPositioned,
    ExposureLimit,
    KillSwitch,
    StaleBlockLag,
    DecodeFailed,
    NoRouteV3ReceiptMiss,
    ClusterDisabled,
    ScoutNotConfirmed,
    NotClusterLeader,
    /// Leader wallet is NEO/Yoda but `copy_role` is not cluster-signal-eligible.
    WrongCopyRole,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SkipReason::UnknownSelector => "unknown_selector",
            SkipReason::BelowMinSize => "below_min_size",
            SkipReason::DedupWithinWindow => "dedup_within_window",
            SkipReason::DedupBusy => "dedup_busy",
            SkipReason::AlreadyPositioned => "already_positioned",
            SkipReason::ExposureLimit => "exposure_limit",
            SkipReason::KillSwitch => "kill_switch",
            SkipReason::StaleBlockLag => "stale_block_lag",
            SkipReason::DecodeFailed => "decode_failed",
            SkipReason::NoRouteV3ReceiptMiss => "no_route_v3_receipt_miss",
            SkipReason::ClusterDisabled => "cluster_disabled",
            SkipReason::ScoutNotConfirmed => "scout_not_confirmed",
            SkipReason::NotClusterLeader => "not_cluster_leader",
            SkipReason::WrongCopyRole => "wrong_copy_role",
        }
    }
}

fn is_cluster_wallet(wallet: Address) -> bool {
    wallet == YODA || wallet == NEO
}

fn pool_key_from_decoded(decoded: &DecodedSwap) -> PoolKey {
    // Native/ETH pairs: Address::ZERO is always currency0.
    PoolKey {
        currency0: format!("{:#x}", Address::ZERO),
        currency1: format!("{:#x}", decoded.token),
        fee: decoded.fee,
        tick_spacing: decoded.tick_spacing,
        hooks: format!("{:#x}", decoded.hooks),
    }
}

impl ClusterState {
    pub fn new(config: ClusterConfig) -> Self {
        Self {
            config,
            windows: HashMap::new(),
        }
    }

    pub fn config(&self) -> &ClusterConfig {
        &self.config
    }

    /// Replace live knobs (scout/confirm sizes, window, NEO min). Call under
    /// the cluster mutex from the watcher after reading `control.cluster_params()`
    /// — no Store on the hot path.
    pub fn set_config(&mut self, config: ClusterConfig) {
        self.config = config;
    }

    /// True when this token already has a live cluster window (scout/confirm
    /// in progress). Task 7 uses this so `has_position` does not block Confirm
    /// after our own scout opened a position.
    pub fn has_window(&self, token: Address) -> bool {
        self.windows.contains_key(&token)
    }

    /// Window id for audit rows (`cluster_events.cluster_window_id`).
    pub fn window_id(&self, token: Address) -> Option<&str> {
        self.windows.get(&token).map(|w| w.window_id.as_str())
    }

    /// Roll back a tentatively recorded wallet entry after enter failure.
    /// Drops the window entirely when no entries remain.
    pub fn forget_entry(&mut self, wallet: Address, token: Address) {
        let empty = if let Some(window) = self.windows.get_mut(&token) {
            window.entries.retain(|e| e.wallet != wallet);
            window.entries.is_empty()
        } else {
            false
        };
        if empty {
            self.windows.remove(&token);
        }
    }

    /// Core decision: kill → disabled → positioned → leader → NEO min →
    /// dedup → confirm (other wallet in window) → scout.
    #[allow(clippy::too_many_arguments)] // plan Task 6 interface; Task 7 may wrap
    pub fn on_signal(
        &mut self,
        wallet: Address,
        token: Address,
        size_eth: f64,
        venue: &'static str,
        timestamp_ms: u64,
        decoded: Option<DecodedSwap>,
        control: &ControlState,
        has_position: bool,
    ) -> ClusterDecision {
        if !control.entries_allowed() {
            return ClusterDecision::Skip {
                reason: SkipReason::KillSwitch,
            };
        }
        if !control.copy_cluster_enabled() {
            return ClusterDecision::Skip {
                reason: SkipReason::ClusterDisabled,
            };
        }
        if has_position {
            return ClusterDecision::Skip {
                reason: SkipReason::AlreadyPositioned,
            };
        }
        if !is_cluster_wallet(wallet) {
            return ClusterDecision::Skip {
                reason: SkipReason::NotClusterLeader,
            };
        }
        if wallet == NEO && size_eth < self.config.cluster_neo_min_buy_weth {
            return ClusterDecision::Skip {
                reason: SkipReason::BelowMinSize,
            };
        }

        self.prune_token(token, timestamp_ms);

        if self
            .windows
            .get(&token)
            .map(|w| w.entries.iter().any(|e| e.wallet == wallet))
            .unwrap_or(false)
        {
            return ClusterDecision::Skip {
                reason: SkipReason::DedupWithinWindow,
            };
        }

        let other_in_window = self
            .windows
            .get(&token)
            .map(|w| w.entries.iter().any(|e| e.wallet != wallet))
            .unwrap_or(false);

        let pool_key = decoded.as_ref().map(pool_key_from_decoded);

        self.record_entry(wallet, token, size_eth, venue, timestamp_ms);

        if other_in_window {
            ClusterDecision::Confirm {
                token,
                add_size_eth: self.config.cluster_confirm_weth,
                pool_key,
            }
        } else {
            ClusterDecision::Scout {
                token,
                size_eth: self.config.cluster_scout_weth,
                pool_key,
            }
        }
    }

    /// Drop entries older than `cluster_window_secs` relative to `now_ms`.
    /// Returns `(token, window_id)` for fully expired windows (for logging).
    pub fn expire_windows(&mut self, now_ms: u64) -> Vec<(Address, String)> {
        let window_ms = self.config.cluster_window_secs.saturating_mul(1000);
        let mut expired = Vec::new();
        self.windows.retain(|token, window| {
            window
                .entries
                .retain(|e| now_ms.saturating_sub(e.timestamp_ms) <= window_ms);
            if window.entries.is_empty() {
                expired.push((*token, window.window_id.clone()));
                false
            } else {
                true
            }
        });
        expired
    }

    fn window_ms(&self) -> u64 {
        self.config.cluster_window_secs.saturating_mul(1000)
    }

    fn prune_token(&mut self, token: Address, now_ms: u64) {
        let window_ms = self.window_ms();
        if let Some(window) = self.windows.get_mut(&token) {
            window
                .entries
                .retain(|e| now_ms.saturating_sub(e.timestamp_ms) <= window_ms);
            if window.entries.is_empty() {
                self.windows.remove(&token);
            }
        }
    }

    fn record_entry(
        &mut self,
        wallet: Address,
        token: Address,
        size_eth: f64,
        venue: &'static str,
        timestamp_ms: u64,
    ) {
        let entry = ClusterEntry {
            wallet,
            token,
            timestamp_ms,
            size_eth,
            venue,
        };
        self.windows
            .entry(token)
            .or_insert_with(|| TokenWindow {
                window_id: format!("{token:#x}-{timestamp_ms}"),
                entries: Vec::new(),
            })
            .entries
            .push(entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ExecMode;
    use std::sync::Arc;

    const TOKEN_A: Address = address!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");

    fn mock_control(cluster_enabled: bool) -> Arc<ControlState> {
        let c = ControlState::new(ExecMode::Auto, false);
        c.set_copy_cluster_enabled_for_test(cluster_enabled);
        c
    }

    #[test]
    fn yoda_first_buy_triggers_scout() {
        let mut state = ClusterState::new(default_config());
        let decision = state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(true),
            false,
        );
        assert!(matches!(decision, ClusterDecision::Scout { .. }));
    }

    #[test]
    fn neo_dust_probe_is_skipped() {
        let mut state = ClusterState::new(default_config());
        let decision = state.on_signal(
            NEO,
            TOKEN_A,
            0.001,
            "v4",
            1000,
            None,
            &mock_control(true),
            false,
        );
        assert!(matches!(
            decision,
            ClusterDecision::Skip {
                reason: SkipReason::BelowMinSize
            }
        ));
    }

    #[test]
    fn neo_confirms_after_yoda_scout() {
        let mut state = ClusterState::new(default_config());
        state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(true),
            false,
        );
        let decision = state.on_signal(
            NEO,
            TOKEN_A,
            0.1,
            "v4",
            5000,
            None,
            &mock_control(true),
            false,
        );
        assert!(matches!(decision, ClusterDecision::Confirm { .. }));
    }

    #[test]
    fn dedup_within_window_skips() {
        let mut state = ClusterState::new(default_config());
        state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(true),
            false,
        );
        let decision = state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            2000,
            None,
            &mock_control(true),
            false,
        );
        assert!(matches!(
            decision,
            ClusterDecision::Skip {
                reason: SkipReason::DedupWithinWindow
            }
        ));
    }

    #[test]
    fn already_positioned_skips() {
        let mut state = ClusterState::new(default_config());
        let decision = state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(true),
            true,
        );
        assert!(matches!(
            decision,
            ClusterDecision::Skip {
                reason: SkipReason::AlreadyPositioned
            }
        ));
    }

    #[test]
    fn cluster_disabled_skips() {
        let mut state = ClusterState::new(default_config());
        let decision = state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(false),
            false,
        );
        assert!(matches!(
            decision,
            ClusterDecision::Skip {
                reason: SkipReason::ClusterDisabled
            }
        ));
    }

    #[test]
    fn window_expires_after_timeout() {
        let mut state = ClusterState::new(default_config());
        state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(true),
            false,
        );
        let expired = state.expire_windows(1000 + 31_000); // 31s later
        assert_eq!(expired.len(), 1);
    }

    #[test]
    fn forget_entry_rolls_back_scout_window() {
        let mut state = ClusterState::new(default_config());
        state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(true),
            false,
        );
        assert!(state.has_window(TOKEN_A));
        state.forget_entry(YODA, TOKEN_A);
        assert!(!state.has_window(TOKEN_A));
        // A fresh signal may scout again after rollback.
        let decision = state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            2000,
            None,
            &mock_control(true),
            false,
        );
        assert!(matches!(decision, ClusterDecision::Scout { .. }));
    }

    #[test]
    fn kill_switch_skips() {
        let mut state = ClusterState::new(default_config());
        let control = ControlState::new(ExecMode::Auto, true);
        control.set_copy_cluster_enabled_for_test(true);
        let decision =
            state.on_signal(YODA, TOKEN_A, 0.08, "v4", 1000, None, &control, false);
        assert!(matches!(
            decision,
            ClusterDecision::Skip {
                reason: SkipReason::KillSwitch
            }
        ));
    }

    #[test]
    fn set_config_changes_scout_size_on_next_signal() {
        let mut state = ClusterState::new(default_config());
        let control = mock_control(true);
        // First scout at default 0.03
        let d1 = state.on_signal(YODA, TOKEN_A, 0.08, "v4", 1000, None, &control, false);
        assert!(matches!(d1, ClusterDecision::Scout { size_eth, .. } if (size_eth - 0.03).abs() < 1e-9));

        state.forget_entry(YODA, TOKEN_A); // clear so next is scout again
        state.set_config(ClusterConfig {
            cluster_scout_weth: 0.05,
            cluster_confirm_weth: 0.07,
            cluster_window_secs: 30,
            cluster_neo_min_buy_weth: 0.05,
        });
        let d2 = state.on_signal(YODA, TOKEN_A, 0.08, "v4", 2000, None, &control, false);
        assert!(matches!(d2, ClusterDecision::Scout { size_eth, .. } if (size_eth - 0.05).abs() < 1e-9));
    }

    #[test]
    fn scout_sizes_match_config() {
        let mut state = ClusterState::new(default_config());
        let decision = state.on_signal(
            YODA,
            TOKEN_A,
            0.08,
            "v4",
            1000,
            None,
            &mock_control(true),
            false,
        );
        match decision {
            ClusterDecision::Scout {
                size_eth,
                pool_key,
                ..
            } => {
                assert!((size_eth - 0.03).abs() < f64::EPSILON);
                assert!(pool_key.is_none());
            }
            other => panic!("expected Scout, got {other:?}"),
        }
    }

    #[test]
    fn confirm_add_size_matches_config() {
        let mut state = ClusterState::new(default_config());
        let c = mock_control(true);
        state.on_signal(YODA, TOKEN_A, 0.08, "v4", 1000, None, &c, false);
        let decision = state.on_signal(NEO, TOKEN_A, 0.1, "v4", 5000, None, &c, false);
        match decision {
            ClusterDecision::Confirm {
                add_size_eth,
                pool_key,
                ..
            } => {
                assert!((add_size_eth - 0.07).abs() < f64::EPSILON);
                assert!(pool_key.is_none());
            }
            other => panic!("expected Confirm, got {other:?}"),
        }
    }
}
