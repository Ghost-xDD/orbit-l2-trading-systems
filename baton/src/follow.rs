use solana_sdk::pubkey::Pubkey;

use crate::config::{lamports, Config};
use crate::constants::never_follow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotRole {
    Launcher,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotWallet {
    pub pubkey: Pubkey,
    pub role: HotRole,
    pub hop_amount_lamports: Option<u64>, // Some on pending = pile it received
    pub started_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowState {
    pub hot: Vec<HotWallet>,
    pub pin: Option<Pubkey>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HopKnobs {
    pub hop_min: u64,
    pub hop_alt: u64,
    pub hop_frac: f64,
    pub dust: u64,
    pub pending_ttl: i64,
    pub max_hot: usize,
}

impl Default for HopKnobs {
    fn default() -> Self {
        Self {
            hop_min: 50 * LAMPORTS,
            hop_alt: 10 * LAMPORTS,
            hop_frac: 0.80,
            dust: LAMPORTS,
            pending_ttl: 120,
            max_hot: 8,
        }
    }
}

impl HopKnobs {
    pub fn from_config(c: &Config) -> Self {
        Self {
            hop_min: lamports(c.hop_min_sol),
            hop_alt: lamports(c.hop_alt_min_sol),
            hop_frac: c.hop_frac,
            dust: lamports(c.dust_sol),
            pending_ttl: i64::try_from(c.pending_ttl_secs).expect("pending_ttl_secs fits i64"),
            max_hot: c.max_hot,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LamportMove {
    pub source: Pubkey,
    pub dest: Pubkey,
    pub amount: u64,
    pub source_pre: u64,
    pub source_post: u64,
    pub now_unix: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowEvent {
    Ignored,
    Pending {
        dest: Pubkey,
        amount: u64,
    },
    Unwrap {
        launcher: Pubkey,
        dropped_pending: Pubkey,
    },
    PromotePending {
        launcher: Pubkey,
    },
    PendingTtl {
        dest: Pubkey,
    },
    LoggedPinned {
        dest: Pubkey,
        amount: u64,
    },
}

const LAMPORTS: u64 = 1_000_000_000;

pub fn seed_launcher(seed: Pubkey, now: i64) -> FollowState {
    FollowState {
        hot: vec![HotWallet {
            pubkey: seed,
            role: HotRole::Launcher,
            hop_amount_lamports: None,
            started_at_unix: now,
        }],
        pin: None,
    }
}

pub fn apply_move(state: &mut FollowState, knobs: &HopKnobs, mv: &LamportMove) -> FollowEvent {
    if never_follow(&mv.dest) || mv.dest == mv.source || is_hot(state, &mv.dest) {
        return FollowEvent::Ignored;
    }
    let Some(source) = state.hot.iter().find(|h| h.pubkey == mv.source).cloned() else {
        return FollowEvent::Ignored;
    };

    let would_unwrap = source.role == HotRole::Pending && {
        let age = mv.now_unix.saturating_sub(source.started_at_unix);
        let hop = source.hop_amount_lamports.unwrap_or(0);
        age <= knobs.pending_ttl && mv.amount as f64 >= knobs.hop_frac * hop as f64
    };
    if state.pin.is_some() {
        if would_unwrap || is_drain(knobs, mv) {
            return FollowEvent::LoggedPinned {
                dest: mv.dest,
                amount: mv.amount,
            };
        }
        return FollowEvent::Ignored;
    }

    if would_unwrap {
        state.hot.retain(|h| h.pubkey != mv.source);
        state.hot.push(HotWallet {
            pubkey: mv.dest,
            role: HotRole::Launcher,
            hop_amount_lamports: None,
            started_at_unix: mv.now_unix,
        });
        cap_drop_oldest_pending(state, knobs);
        return FollowEvent::Unwrap {
            launcher: mv.dest,
            dropped_pending: mv.source,
        };
    }

    if !is_drain(knobs, mv) {
        return FollowEvent::Ignored;
    }

    state.hot.push(HotWallet {
        pubkey: mv.dest,
        role: HotRole::Pending,
        hop_amount_lamports: Some(mv.amount),
        started_at_unix: mv.now_unix,
    });
    if source.role == HotRole::Launcher
        && mv.source_post <= knobs.dust
        && state.pin != Some(mv.source)
    {
        state.hot.retain(|h| h.pubkey != mv.source);
    }
    cap_drop_oldest_pending(state, knobs);
    FollowEvent::Pending {
        dest: mv.dest,
        amount: mv.amount,
    }
}

pub fn expire_pending(state: &mut FollowState, knobs: &HopKnobs, now: i64) -> Vec<FollowEvent> {
    let mut events = Vec::new();
    state.hot.retain(|h| {
        if h.role == HotRole::Pending && now.saturating_sub(h.started_at_unix) >= knobs.pending_ttl
        {
            events.push(FollowEvent::PendingTtl { dest: h.pubkey });
            false
        } else {
            true
        }
    });
    events
}

pub fn promote_pending_to_launcher(state: &mut FollowState, pk: Pubkey) -> FollowEvent {
    match state.hot.iter_mut().find(|h| h.pubkey == pk) {
        Some(h) if h.role == HotRole::Pending => {
            h.role = HotRole::Launcher;
            h.hop_amount_lamports = None;
            FollowEvent::PromotePending { launcher: pk }
        }
        _ => FollowEvent::Ignored,
    }
}

pub fn set_pin(state: &mut FollowState, pk: Option<Pubkey>) {
    apply_pin(state, pk, 0);
}

/// Operator Follow: this pubkey is the current leftover deployer.
/// Replaces the hot set and clears pin so hops can rotate.
pub fn follow_launcher(state: &mut FollowState, pk: Pubkey, now: i64) {
    *state = seed_launcher(pk, now);
}

/// Pin is a freeze flag: upsert the pubkey as `launcher` and stop auto-follow.
/// Unpin keeps that pubkey as launcher (resume from the pinned identity).
pub fn apply_pin(state: &mut FollowState, pk: Option<Pubkey>, now: i64) {
    match pk {
        Some(pin) => {
            upsert_launcher(state, pin, now);
            state.pin = Some(pin);
        }
        None => {
            state.pin = None;
        }
    }
}

fn upsert_launcher(state: &mut FollowState, pk: Pubkey, now: i64) {
    if let Some(h) = state.hot.iter_mut().find(|h| h.pubkey == pk) {
        h.role = HotRole::Launcher;
        h.hop_amount_lamports = None;
        return;
    }
    state.hot.push(HotWallet {
        pubkey: pk,
        role: HotRole::Launcher,
        hop_amount_lamports: None,
        started_at_unix: now,
    });
}

pub fn is_hot_launcher(state: &FollowState, pk: &Pubkey) -> bool {
    state
        .hot
        .iter()
        .any(|h| h.pubkey == *pk && h.role == HotRole::Launcher)
}

fn is_hot(state: &FollowState, pk: &Pubkey) -> bool {
    state.hot.iter().any(|h| h.pubkey == *pk)
}

fn is_drain(knobs: &HopKnobs, mv: &LamportMove) -> bool {
    if mv.amount >= knobs.hop_min {
        return true;
    }
    mv.amount >= knobs.hop_alt
        && mv.amount as f64 >= knobs.hop_frac * mv.source_pre as f64
        && mv.source_post <= knobs.dust
}

fn cap_drop_oldest_pending(state: &mut FollowState, knobs: &HopKnobs) {
    while state.hot.len() > knobs.max_hot {
        let oldest = state
            .hot
            .iter()
            .enumerate()
            .filter(|(_, h)| h.role == HotRole::Pending)
            .min_by_key(|(i, h)| (h.started_at_unix, *i))
            .map(|(i, _)| i);
        match oldest {
            Some(i) => {
                state.hot.remove(i);
            }
            None => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::{HELPER, JITO_TIPS};

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn knobs() -> HopKnobs {
        HopKnobs::default()
    }

    const SOL: u64 = 1_000_000_000;

    #[test]
    fn hop_knobs_defaults_match_config() {
        let k = knobs();
        assert_eq!(k.hop_min, 50 * SOL);
        assert_eq!(k.hop_alt, 10 * SOL);
        assert_eq!(k.hop_frac, 0.80);
        assert_eq!(k.dust, SOL);
        assert_eq!(k.pending_ttl, 120);
        assert_eq!(k.max_hot, 8);
        assert_eq!(k.hop_min, lamports(50.0));
        assert_eq!(k.hop_alt, lamports(10.0));
        assert_eq!(k.dust, lamports(1.0));
    }

    #[test]
    fn shuttle_forward_promotes_dest_not_middle() {
        let mut s = seed_launcher(pk(1), 0);
        // 628 SOL seed+close into shuttle pk(2)
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 628 * SOL,
                source_pre: 628 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Pending { dest, .. } if dest == pk(2)));
        // shuttle forwards to launcher pk(3)
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(2),
                dest: pk(3),
                amount: 628 * SOL,
                source_pre: 628 * SOL,
                source_post: 0,
                now_unix: 2,
            },
        );
        assert!(matches!(
            e,
            FollowEvent::Unwrap {
                launcher,
                dropped_pending
            } if launcher == pk(3) && dropped_pending == pk(2)
        ));
        assert!(is_hot_launcher(&s, &pk(3)));
        assert!(!s.hot.iter().any(|h| h.pubkey == pk(2)));
    }

    #[test]
    fn cl8_style_direct_forward_after_seed() {
        // same as above — dest of unwrap is the launcher
        let mut s = seed_launcher(pk(1), 0);
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 628 * SOL,
                source_pre: 628 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Pending { dest, .. } if dest == pk(2)));
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(2),
                dest: pk(3),
                amount: 628 * SOL,
                source_pre: 628 * SOL,
                source_post: 0,
                now_unix: 2,
            },
        );
        assert!(matches!(
            e,
            FollowEvent::Unwrap { launcher, dropped_pending }
            if launcher == pk(3) && dropped_pending == pk(2)
        ));
        assert!(is_hot_launcher(&s, &pk(3)));
        assert!(!s.hot.iter().any(|h| h.pubkey == pk(2)));
    }

    #[test]
    fn thirty_sol_spray_from_fat_launcher_does_not_promote() {
        let mut s = seed_launcher(pk(1), 0);
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(9),
                amount: 30 * SOL,
                source_pre: 183 * SOL,
                source_post: 153 * SOL,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Ignored));
    }

    #[test]
    fn forty_sol_identity_death_does_promote() {
        let mut s = seed_launcher(pk(1), 0);
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 40 * SOL,
                source_pre: 40 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(
            e,
            FollowEvent::Pending { dest, amount }
            if dest == pk(2) && amount == 40 * SOL
        ));
    }

    #[test]
    fn pin_blocks_auto_promote() {
        let mut s = seed_launcher(pk(1), 0);
        set_pin(&mut s, Some(pk(1)));
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 200 * SOL,
                source_pre: 200 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::LoggedPinned { dest, .. } if dest == pk(2)));
        assert_eq!(s.hot.len(), 1);
        assert!(is_hot_launcher(&s, &pk(1)));
    }

    #[test]
    fn pin_upserts_launcher_and_blocks_unwrap() {
        let mut s = seed_launcher(pk(1), 0);
        apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 200 * SOL,
                source_pre: 200 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        apply_pin(&mut s, Some(pk(9)), 5);
        assert!(is_hot_launcher(&s, &pk(9)));
        assert_eq!(s.pin, Some(pk(9)));

        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(2),
                dest: pk(3),
                amount: 200 * SOL,
                source_pre: 200 * SOL,
                source_post: 0,
                now_unix: 6,
            },
        );
        assert!(matches!(e, FollowEvent::LoggedPinned { dest, .. } if dest == pk(3)));
        assert!(!is_hot_launcher(&s, &pk(3)));
        assert!(s.hot.iter().any(|h| h.pubkey == pk(2)));

        apply_pin(&mut s, None, 7);
        assert!(s.pin.is_none());
        assert!(is_hot_launcher(&s, &pk(9)));
    }

    #[test]
    fn follow_launcher_replaces_hot_and_clears_pin() {
        let mut s = seed_launcher(pk(1), 0);
        apply_pin(&mut s, Some(pk(1)), 1);
        s.hot.push(HotWallet {
            pubkey: pk(2),
            role: HotRole::Pending,
            hop_amount_lamports: Some(50 * SOL),
            started_at_unix: 2,
        });
        follow_launcher(&mut s, pk(9), 3);
        assert!(s.pin.is_none());
        assert_eq!(s.hot.len(), 1);
        assert!(is_hot_launcher(&s, &pk(9)));
        assert!(!s.hot.iter().any(|h| h.pubkey == pk(1) || h.pubkey == pk(2)));
    }

    #[test]
    fn burst_is_per_dest_not_sum() {
        let mut s = seed_launcher(pk(1), 0);
        // eight 10 SOL dests — each Ignored
        for n in 10..18 {
            let e = apply_move(
                &mut s,
                &knobs(),
                &LamportMove {
                    source: pk(1),
                    dest: pk(n),
                    amount: 10 * SOL,
                    source_pre: 200 * SOL,
                    source_post: 190 * SOL,
                    now_unix: 1,
                },
            );
            assert!(matches!(e, FollowEvent::Ignored), "{n}");
        }
    }

    #[test]
    fn never_follow_helper_and_jito() {
        let mut s = seed_launcher(pk(1), 0);
        let helper: Pubkey = HELPER.parse().unwrap();
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: helper,
                amount: 200 * SOL,
                source_pre: 200 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Ignored));

        let tip: Pubkey = JITO_TIPS[0].parse().unwrap();
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: tip,
                amount: 200 * SOL,
                source_pre: 200 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Ignored));
        assert_eq!(s.hot.len(), 1);
    }

    #[test]
    fn pending_ttl_drops() {
        let mut s = seed_launcher(pk(1), 0);
        apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 200 * SOL,
                source_pre: 200 * SOL,
                source_post: 0,
                now_unix: 0,
            },
        );
        let ev = expire_pending(&mut s, &knobs(), 121);
        assert!(matches!(ev[0], FollowEvent::PendingTtl { dest } if dest == pk(2)));
    }

    #[test]
    fn self_transfer_is_ignored() {
        let mut s = seed_launcher(pk(1), 0);
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(1),
                amount: 200 * SOL,
                source_pre: 200 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Ignored));
        assert_eq!(s.hot.len(), 1);
    }

    #[test]
    fn already_hot_dest_is_ignored() {
        let mut s = seed_launcher(pk(1), 0);
        apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 50 * SOL,
                source_pre: 200 * SOL,
                source_post: 150 * SOL,
                now_unix: 1,
            },
        );
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 50 * SOL,
                source_pre: 150 * SOL,
                source_post: 100 * SOL,
                now_unix: 2,
            },
        );
        assert!(matches!(e, FollowEvent::Ignored));
    }

    #[test]
    fn dusted_launcher_is_demoted_on_drain() {
        let mut s = seed_launcher(pk(1), 0);
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 40 * SOL,
                source_pre: 40 * SOL,
                source_post: 0,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Pending { dest, .. } if dest == pk(2)));
        assert!(!s.hot.iter().any(|h| h.pubkey == pk(1)));
        assert!(s
            .hot
            .iter()
            .any(|h| h.pubkey == pk(2) && h.role == HotRole::Pending));
    }

    #[test]
    fn fat_launcher_kept_after_hop_min_drain() {
        let mut s = seed_launcher(pk(1), 0);
        let e = apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 50 * SOL,
                source_pre: 200 * SOL,
                source_post: 150 * SOL,
                now_unix: 1,
            },
        );
        assert!(matches!(e, FollowEvent::Pending { dest, .. } if dest == pk(2)));
        assert!(is_hot_launcher(&s, &pk(1)));
        assert!(s
            .hot
            .iter()
            .any(|h| h.pubkey == pk(2) && h.role == HotRole::Pending));
    }

    #[test]
    fn cap_drops_oldest_pending_only() {
        let mut s = seed_launcher(pk(1), 0);
        for n in 2..=9 {
            let e = apply_move(
                &mut s,
                &knobs(),
                &LamportMove {
                    source: pk(1),
                    dest: pk(n),
                    amount: 50 * SOL,
                    source_pre: 1000 * SOL,
                    source_post: 950 * SOL,
                    now_unix: i64::from(n),
                },
            );
            assert!(
                matches!(e, FollowEvent::Pending { dest, .. } if dest == pk(n)),
                "{n}"
            );
        }
        assert_eq!(s.hot.len(), 8);
        assert!(is_hot_launcher(&s, &pk(1)));
        assert!(!s.hot.iter().any(|h| h.pubkey == pk(2)));
        assert!(s
            .hot
            .iter()
            .any(|h| h.pubkey == pk(9) && h.role == HotRole::Pending));
    }

    #[test]
    fn promote_pending_to_launcher_on_dbc_create() {
        let mut s = seed_launcher(pk(1), 0);
        apply_move(
            &mut s,
            &knobs(),
            &LamportMove {
                source: pk(1),
                dest: pk(2),
                amount: 50 * SOL,
                source_pre: 200 * SOL,
                source_post: 150 * SOL,
                now_unix: 1,
            },
        );
        let e = promote_pending_to_launcher(&mut s, pk(2));
        assert!(matches!(e, FollowEvent::PromotePending { launcher } if launcher == pk(2)));
        assert!(is_hot_launcher(&s, &pk(2)));
    }
}
