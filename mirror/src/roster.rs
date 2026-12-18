use crate::types::{Decoded, ExitMode, LeaderTrade, Route, USDG};
use alloy::primitives::{Address, U256};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    NotRoster,
    LeaderSell,
    Dust,
    AwaitingLeaderSell,
    AlreadyHeld,
    InFlight,
    Catchup,
    Paused,
    PartialDisabled,
    Unknown,
    KnownUnadapted,
    NotEncodable,
    NoSizeForAsset,
    NoWallet,
    GasBudget,
    UnknownCmd,
    AddCap,
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    WouldFire,
    Skip(SkipReason),
}

impl std::fmt::Display for Decision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Decision::WouldFire => write!(f, "WouldFire"),
            Decision::Skip(reason) => write!(f, "Skip({reason})"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LeaderCfg {
    pub min_leader_wei: U256,
    pub first_buy_wins: bool,
    pub partial_enabled: bool,
    pub size_by_asset: HashMap<Address, U256>,
    pub match_leader: bool,
    pub match_cap_by_asset: HashMap<Address, U256>,
    pub slippage_bps: u32,
    pub curve_slippage_bps: u32,
    pub absolute_floor: U256,
    pub exit_mode: ExitMode,
    pub exit_floor: U256,
    pub exit_floor_bps: u32,
    pub hold_secs: u64,
    pub reentries: bool,
    pub max_adds: Option<u32>,
    /// Opt out of PatchedCopy. Default true (fallback on). Control `patched_copy` gates send only.
    pub patched_copy: bool,
    /// Lane A take-profit. Absent = arm off. Only legal on `mirror_or_timer`.
    pub tp_bps: Option<u32>,
    /// Proportion ladder. Empty = off. Only legal on `mirror_proportion`.
    pub tps: Vec<crate::types::TpRung>,
    /// Lane A stop. Absent = arm off. Only legal on `mirror_or_timer`.
    pub sl_bps: Option<u32>,
    /// Lane B delayed packed sell. `None`/`Some(0)` = same-burst. Only legal on `packed`.
    pub sell_after_blocks: Option<u8>,
    /// 917f leftover-after-sell: WouldFire a buy only when they have sold this
    /// mint and still hold. Default false (2cb2 / everyone else).
    pub after_leader_sell: bool,
    seen_tokens: HashSet<Address>,
}

impl Default for LeaderCfg {
    fn default() -> Self {
        Self {
            min_leader_wei: U256::ZERO,
            first_buy_wins: true,
            partial_enabled: false,
            size_by_asset: HashMap::new(),
            match_leader: false,
            match_cap_by_asset: HashMap::new(),
            slippage_bps: 500,
            curve_slippage_bps: 3000,
            absolute_floor: U256::from(1),
            exit_mode: ExitMode::Timer,
            exit_floor: U256::ZERO,
            exit_floor_bps: 0,
            hold_secs: 24,
            reentries: false,
            max_adds: None,
            patched_copy: true,
            tp_bps: None,
            tps: Vec::new(),
            sl_bps: None,
            sell_after_blocks: None,
            after_leader_sell: false,
            seen_tokens: HashSet::new(),
        }
    }
}

impl LeaderCfg {
    pub fn with_min_leader_wei(min_leader_wei: U256) -> Self {
        Self {
            min_leader_wei,
            ..Self::default()
        }
    }

    pub fn mirrors_every_move(&self) -> bool {
        self.reentries
            && matches!(
                self.exit_mode,
                ExitMode::MirrorProportion | ExitMode::MirrorOrTimer
            )
    }

    pub fn add_cap_hit(&self, landed: u32) -> bool {
        self.max_adds.is_some_and(|n| landed >= n)
    }

    /// The Implied band for this trade: curve routes use `curve_slippage_bps`,
    /// everything else `slippage_bps`.
    pub fn slippage_for(&self, trade: &LeaderTrade) -> u32 {
        if trade.is_curve_route() {
            self.curve_slippage_bps
        } else {
            self.slippage_bps
        }
    }

    /// ETH/WETH (and Direct native) `amount_in` below `min_leader_wei`.
    /// USDG-quoted Exact never matches: the min is 18-dec wei.
    pub fn below_dust(&self, trade: &LeaderTrade) -> bool {
        if self.min_leader_wei.is_zero() {
            return false;
        }
        let funding = match &trade.route {
            Route::Uniswap(hops) => hops.first().map(|h| h.token_in),
            Route::Direct { .. } => Some(Address::ZERO),
            Route::Passthrough { .. } => None,
        };
        match funding {
            Some(a) if a == USDG => false,
            Some(_) => trade.amount_in < self.min_leader_wei,
            None => false,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Roster {
    leaders: HashMap<Address, LeaderCfg>,
}

impl Roster {
    pub fn upsert(&mut self, leader: Address, cfg: LeaderCfg) {
        self.leaders.insert(leader, cfg);
    }

    pub fn note_token(&mut self, leader: Address, token: Address) {
        if token.is_zero() {
            return;
        }
        if let Some(cfg) = self.leaders.get_mut(&leader) {
            if cfg.mirrors_every_move() {
                return;
            }
            cfg.seen_tokens.insert(token);
        }
    }

    pub fn forget_token(&mut self, leader: Address, token: Address) {
        if let Some(cfg) = self.leaders.get_mut(&leader) {
            cfg.seen_tokens.remove(&token);
        }
    }

    pub fn apply_burns(&mut self, burns: &crate::burns::Burns) {
        for (leader, cfg) in self.leaders.iter_mut() {
            if let Some(set) = burns.by_leader.get(leader) {
                cfg.seen_tokens
                    .extend(set.iter().copied().filter(|t| !t.is_zero()));
            }
        }
    }

    pub fn get(&self, leader: Address) -> Option<&LeaderCfg> {
        self.leaders.get(&leader)
    }

    /// `exit_floor_bps` per leader, for threads that do not own the roster
    /// (the exit sidecar floors TP dumps with it).
    pub fn floors(&self) -> HashMap<Address, u32> {
        self.leaders
            .iter()
            .map(|(a, c)| (*a, c.exit_floor_bps))
            .collect()
    }

    /// Replace cfgs from a freshly loaded roster. Keeps in-memory `seen_tokens`
    /// for leaders that still exist so a dash edit does not reset first-buy.
    pub fn reload_cfgs(&mut self, fresh: Roster) {
        self.leaders
            .retain(|addr, _| fresh.leaders.contains_key(addr));
        for (addr, mut new_cfg) in fresh.leaders {
            if let Some(old) = self.leaders.remove(&addr) {
                new_cfg.seen_tokens = old.seen_tokens;
            }
            self.leaders.insert(addr, new_cfg);
        }
    }
}

pub fn decide(roster: &Roster, trade: &LeaderTrade, catchup: bool, paused: bool) -> Decision {
    let Some(cfg) = roster.get(trade.leader) else {
        return Decision::Skip(SkipReason::NotRoster);
    };
    if paused {
        return Decision::Skip(SkipReason::Paused);
    }
    if trade.is_sell {
        return Decision::Skip(SkipReason::LeaderSell);
    }
    if cfg.below_dust(trade) {
        return Decision::Skip(SkipReason::Dust);
    }
    if !cfg.mirrors_every_move()
        && cfg.first_buy_wins
        && !trade.token.is_zero()
        && cfg.seen_tokens.contains(&trade.token)
    {
        return Decision::Skip(SkipReason::AlreadyHeld);
    }
    if catchup {
        return Decision::Skip(SkipReason::Catchup);
    }
    if trade.unknown_cmd > 0 {
        return Decision::Skip(SkipReason::UnknownCmd);
    }
    Decision::WouldFire
}

pub fn decide_decoded(roster: &Roster, decoded: &Decoded, catchup: bool, paused: bool) -> Decision {
    match decoded {
        Decoded::None => Decision::Skip(SkipReason::Unknown),
        Decoded::Exact(trade) => decide(roster, trade, catchup, paused),
        Decoded::Partial(trade) => match decide(roster, trade, catchup, paused) {
            Decision::WouldFire if !roster.get(trade.leader).is_some_and(|c| c.partial_enabled) => {
                Decision::Skip(SkipReason::PartialDisabled)
            }
            other => other,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tape::TapeRow;
    use crate::types::{ExitMode, Hop, MinOutBasis, Route, VenueId, USDG, WETH};
    use alloy::primitives::{Address, B256};

    fn dummy_exact() -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::Gmgn,
            token: Address::repeat_byte(0xbb),
            amount_in: U256::from(1_000_000_000_000_000_000u64),
            amount_out_min: U256::from(1),
            route: Route::Uniswap(vec![Hop {
                command_type: 2,
                token_in: Address::ZERO,
                token_out: Address::repeat_byte(0xbb),
                fee: 3000,
                tick_spacing: 60,
                hooks: Address::ZERO,
                payer: Address::ZERO,
                pool_manager: Address::ZERO,
                execute_in_phase2: true,
            }]),
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    #[test]
    fn leader_cfg_defaults() {
        let cfg = LeaderCfg::default();
        assert_eq!(cfg.min_leader_wei, U256::ZERO);
        assert!(cfg.first_buy_wins);
        assert!(!cfg.partial_enabled);
        assert!(cfg.size_by_asset.is_empty());
        assert_eq!(cfg.slippage_bps, 500);
        assert_eq!(cfg.curve_slippage_bps, 3000);
        assert_eq!(cfg.absolute_floor, U256::from(1));
        assert_eq!(cfg.exit_mode, crate::types::ExitMode::Timer);
        assert_eq!(cfg.exit_floor, U256::ZERO);
        assert_eq!(cfg.exit_floor_bps, 0);
        assert_eq!(cfg.hold_secs, 24);
        assert!(!cfg.reentries);
        assert!(!cfg.mirrors_every_move());
        assert!(!cfg.after_leader_sell);
        assert!(cfg.patched_copy);
        assert_eq!(cfg.max_adds, None);
        assert_eq!(cfg.tp_bps, None);
        assert_eq!(cfg.sl_bps, None);
        assert_eq!(cfg.sell_after_blocks, None);
        assert!(!cfg.add_cap_hit(0));
        assert!(!cfg.add_cap_hit(99));
    }

    #[test]
    fn mirrors_every_move_includes_mirror_or_timer() {
        let mut cfg = LeaderCfg::default();
        cfg.reentries = true;
        cfg.exit_mode = ExitMode::MirrorOrTimer;
        assert!(cfg.mirrors_every_move());
        cfg.reentries = false;
        assert!(!cfg.mirrors_every_move());
        cfg.reentries = true;
        cfg.exit_mode = ExitMode::MirrorProportion;
        assert!(cfg.mirrors_every_move());
    }

    #[test]
    fn add_cap_hit_none_never() {
        let cfg = LeaderCfg::default();
        assert!(!cfg.add_cap_hit(0));
        assert!(!cfg.add_cap_hit(1));
    }

    #[test]
    fn add_cap_hit_zero_blocks_any_landed() {
        let mut cfg = LeaderCfg::default();
        cfg.max_adds = Some(0);
        assert!(cfg.add_cap_hit(0));
        assert!(cfg.add_cap_hit(1));
    }

    #[test]
    fn add_cap_hit_one_after_first_landed() {
        let mut cfg = LeaderCfg::default();
        cfg.max_adds = Some(1);
        assert!(!cfg.add_cap_hit(0));
        assert!(cfg.add_cap_hit(1));
    }

    #[test]
    fn slippage_for_picks_curve_band() {
        let cfg = LeaderCfg::default();
        let mut kind3 = dummy_exact();
        kind3.venue = VenueId::X39;
        kind3.route = Route::Uniswap(vec![Hop {
            command_type: 3,
            token_in: Address::ZERO,
            token_out: Address::repeat_byte(0xbb),
            fee: 0,
            tick_spacing: 0,
            hooks: Address::ZERO,
            payer: Address::ZERO,
            pool_manager: Address::ZERO,
            execute_in_phase2: true,
        }]);
        let v3 = dummy_exact();
        let mut pons = dummy_exact();
        pons.venue = VenueId::Pons;
        pons.route = Route::Direct {
            to: Address::repeat_byte(0x04),
            selector: [0; 4],
        };
        assert_eq!(cfg.slippage_for(&kind3), 3000);
        assert_eq!(cfg.slippage_for(&v3), 500);
        assert_eq!(cfg.slippage_for(&pons), 3000);
    }

    #[test]
    fn empty_roster_skips_not_roster() {
        let r = Roster::default();
        let t = dummy_exact();
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::NotRoster)
        );
    }

    #[test]
    fn sell_is_skipped_even_on_roster() {
        let mut r = Roster::default();
        r.upsert(dummy_exact().leader, LeaderCfg::default());
        let mut t = dummy_exact();
        t.is_sell = true;
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::LeaderSell)
        );
    }

    #[test]
    fn dust_below_min_leader_wei_skips() {
        let mut r = Roster::default();
        let mut t = dummy_exact();
        r.upsert(
            t.leader,
            LeaderCfg {
                min_leader_wei: U256::from(5_000_000_000_000_000u64),
                ..LeaderCfg::default()
            },
        );
        t.amount_in = U256::from(1_000_000_000_000_000u64);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::Dust)
        );
    }

    const DUST_MIN: u128 = 4_100_000_000_000_000; // 0.0041e18

    fn with_min(t: &LeaderTrade) -> Roster {
        let mut r = Roster::default();
        r.upsert(
            t.leader,
            LeaderCfg {
                min_leader_wei: U256::from(DUST_MIN),
                ..LeaderCfg::default()
            },
        );
        r
    }

    #[test]
    fn usdg_exact_ignores_eth_wei_dust_floor() {
        let mut t = dummy_exact();
        t.amount_in = U256::from(10_000_000u64); // 10 USDG (6 dec)
        if let Route::Uniswap(h) = &mut t.route {
            h[0].token_in = USDG;
        }
        let r = with_min(&t);
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
        assert!(!r.get(t.leader).unwrap().below_dust(&t));
    }

    #[test]
    fn native_amount_just_below_0041_is_dust() {
        let mut t = dummy_exact();
        t.amount_in = U256::from(DUST_MIN - 1);
        let r = with_min(&t);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::Dust)
        );
    }

    #[test]
    fn native_amount_at_0041_would_fire() {
        let mut t = dummy_exact();
        t.amount_in = U256::from(DUST_MIN);
        let r = with_min(&t);
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
    }

    #[test]
    fn weth_hop0_uses_the_same_wei_floor() {
        let mut t = dummy_exact();
        t.amount_in = U256::from(DUST_MIN - 1);
        if let Route::Uniswap(h) = &mut t.route {
            h[0].token_in = WETH;
        }
        let r = with_min(&t);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::Dust)
        );
    }

    #[test]
    fn direct_native_buy_uses_the_wei_floor() {
        let mut t = dummy_exact();
        t.amount_in = U256::from(DUST_MIN - 1);
        t.route = Route::Direct {
            to: Address::repeat_byte(0x04),
            selector: [0; 4],
        };
        let r = with_min(&t);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::Dust)
        );
    }

    #[test]
    fn zero_min_never_dusts() {
        let mut r = Roster::default();
        let mut t = dummy_exact();
        t.amount_in = U256::from(1u64);
        r.upsert(t.leader, LeaderCfg::default());
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
    }

    #[test]
    fn dust_native_buy_must_not_count_as_seen_for_first_buy_wins() {
        let mut t = dummy_exact();
        t.amount_in = U256::from(DUST_MIN - 1);
        let mut r = with_min(&t);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::Dust)
        );
        // Detect must not note_token on Dust. If it did, the next line would AlreadyHeld.
        t.amount_in = U256::from(DUST_MIN);
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
        r.note_token(t.leader, t.token);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::AlreadyHeld)
        );
    }

    #[test]
    fn usdg_buy_still_notes_when_eth_wei_floor_is_set() {
        let mut t = dummy_exact();
        t.amount_in = U256::from(10_000_000u64);
        if let Route::Uniswap(h) = &mut t.route {
            h[0].token_in = USDG;
        }
        let mut r = with_min(&t);
        assert!(!r.get(t.leader).unwrap().below_dust(&t));
        r.note_token(t.leader, t.token);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::AlreadyHeld)
        );
    }

    #[test]
    fn first_buy_wins_second_token_skips() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.upsert(t.leader, LeaderCfg::default());
        r.note_token(t.leader, t.token);
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::AlreadyHeld)
        );
    }

    #[test]
    fn reentries_proportion_ignores_seen_tokens() {
        let mut r = Roster::default();
        let t = dummy_exact();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.reentries = true;
        r.upsert(t.leader, cfg);
        r.note_token(t.leader, t.token);
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
    }

    #[test]
    fn reload_cfgs_keeps_seen_tokens_and_drops_removed() {
        let mut live = Roster::default();
        let t = dummy_exact();
        live.upsert(t.leader, LeaderCfg::default());
        live.note_token(t.leader, t.token);
        let other = Address::repeat_byte(0xbb);
        live.upsert(other, LeaderCfg::default());

        let mut fresh = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.reentries = true;
        cfg.exit_mode = ExitMode::MirrorProportion;
        cfg.size_by_asset
            .insert(crate::types::USDG, U256::from(500_000u64));
        fresh.upsert(t.leader, cfg);

        live.reload_cfgs(fresh);
        let got = live.get(t.leader).unwrap();
        assert!(got.reentries);
        assert_eq!(got.exit_mode, ExitMode::MirrorProportion);
        assert_eq!(
            got.size_by_asset.get(&crate::types::USDG).copied(),
            Some(U256::from(500_000u64))
        );
        assert!(live.get(other).is_none());

        let mut timer_fresh = Roster::default();
        timer_fresh.upsert(t.leader, LeaderCfg::default());
        live.reload_cfgs(timer_fresh);
        assert_eq!(
            decide(&live, &t, false, false),
            Decision::Skip(SkipReason::AlreadyHeld)
        );
    }

    fn forget_token_allows_first_buy_wins_again() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.upsert(t.leader, LeaderCfg::default());
        r.note_token(t.leader, t.token);
        r.forget_token(t.leader, t.token);
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
    }

    #[test]
    fn note_token_zero_is_not_seen() {
        let mut r = Roster::default();
        let mut t = dummy_exact();
        t.token = Address::ZERO;
        r.upsert(t.leader, LeaderCfg::default());
        r.note_token(t.leader, Address::ZERO);
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
    }

    #[test]
    fn note_token_does_not_enroll_empty_roster() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.note_token(t.leader, t.token);
        assert!(r.get(t.leader).is_none());
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::NotRoster)
        );
    }

    #[test]
    fn catchup_never_would_fire() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.upsert(t.leader, LeaderCfg::default());
        assert_eq!(
            decide(&r, &t, true, false),
            Decision::Skip(SkipReason::Catchup)
        );
    }

    #[test]
    fn paused_or_not_shadow_still_tapes_would_fire_false() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.upsert(t.leader, LeaderCfg::default());
        let d = decide(&r, &t, false, true);
        assert_eq!(d, Decision::Skip(SkipReason::Paused));
        let row = TapeRow::from_trade(&t, "exact", &d);
        assert_eq!(row.tx_hash, t.tx_hash);
        assert_eq!(row.decision, "Skip(Paused)");
        assert_ne!(row.decision, "WouldFire");
    }

    #[test]
    fn exact_on_roster_is_would_fire() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.upsert(t.leader, LeaderCfg::default());
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
    }

    #[test]
    fn unknown_cmd_zero_still_would_fire() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.upsert(t.leader, LeaderCfg::default());
        assert_eq!(t.unknown_cmd, 0);
        assert_eq!(decide(&r, &t, false, false), Decision::WouldFire);
    }

    #[test]
    fn unknown_cmd_skips_otherwise_firable_exact() {
        let mut r = Roster::default();
        let mut t = dummy_exact();
        t.unknown_cmd = 1;
        r.upsert(t.leader, LeaderCfg::default());
        let d = decide(&r, &t, false, false);
        assert_eq!(d, Decision::Skip(SkipReason::UnknownCmd));
        let row = TapeRow::from_trade(&t, "exact", &d);
        assert_eq!(row.decision, "Skip(UnknownCmd)");
        assert_eq!(row.unknown_cmd, 1);
    }

    #[test]
    fn paused_wins_over_unknown_cmd() {
        let mut r = Roster::default();
        let mut t = dummy_exact();
        t.unknown_cmd = 1;
        r.upsert(t.leader, LeaderCfg::default());
        assert_eq!(
            decide(&r, &t, false, true),
            Decision::Skip(SkipReason::Paused)
        );
    }

    #[test]
    fn sell_wins_over_unknown_cmd() {
        let mut r = Roster::default();
        let mut t = dummy_exact();
        t.unknown_cmd = 1;
        t.is_sell = true;
        r.upsert(t.leader, LeaderCfg::default());
        assert_eq!(
            decide(&r, &t, false, false),
            Decision::Skip(SkipReason::LeaderSell)
        );
    }

    #[test]
    fn partial_off_by_default_skips_partial_disabled() {
        let mut r = Roster::default();
        let t = dummy_exact();
        r.upsert(t.leader, LeaderCfg::default());
        assert!(!LeaderCfg::default().partial_enabled);
        let decoded = Decoded::Partial(t);
        assert_eq!(
            decide_decoded(&r, &decoded, false, false),
            Decision::Skip(SkipReason::PartialDisabled)
        );
    }
}
