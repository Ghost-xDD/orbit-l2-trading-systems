use solana_sdk::pubkey::Pubkey;

use super::router::{accept_signal, Lane, Skip, DEFAULT_CAP_SOL, DEFAULT_SIZE_SOL};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterDecision {
    Buy,
    WouldBuy,
    Skip(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnterCtx {
    pub mint_armed: bool,
    pub already_bought: bool,
    pub already_attempted: bool,
    pub open_positions: usize,
    pub runtime_armed: bool,
    pub dry_run: bool,
    pub killed: bool,
    pub mint: Pubkey,
    pub lane: Lane,
    pub existing_owner: Option<Lane>,
    pub open_by_lane: [bool; 3],
    pub committed_sol: f64,
    pub size: f64,
    pub cap: f64,
}

pub fn decide_enter(c: &EnterCtx) -> EnterDecision {
    let leftover = matches!(c.lane, Lane::LeftoverEarly);
    if leftover && !c.mint_armed {
        return EnterDecision::Skip("not_armed");
    }
    if c.already_bought {
        return EnterDecision::Skip("already_bought");
    }
    if c.already_attempted {
        return EnterDecision::Skip("already_attempted");
    }
    if let Err(Skip(reason)) = accept_signal(
        c.mint,
        c.lane,
        c.existing_owner,
        c.open_by_lane,
        c.open_positions,
        c.committed_sol,
        c.size,
        c.cap,
    ) {
        return EnterDecision::Skip(reason);
    }
    if c.killed {
        return EnterDecision::Skip("killed");
    }
    if !c.runtime_armed || c.dry_run {
        return EnterDecision::WouldBuy;
    }
    EnterDecision::Buy
}

pub fn should_flatten_withdraw(withdraw_pool: &Pubkey, our_pool: Option<&Pubkey>) -> bool {
    our_pool == Some(withdraw_pool)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn leftover_ready() -> EnterCtx {
        EnterCtx {
            mint_armed: true,
            already_bought: false,
            already_attempted: false,
            open_positions: 0,
            runtime_armed: true,
            dry_run: false,
            killed: false,
            mint: pk(1),
            lane: Lane::LeftoverEarly,
            existing_owner: None,
            open_by_lane: [false; 3],
            committed_sol: 0.0,
            size: DEFAULT_SIZE_SOL,
            cap: DEFAULT_CAP_SOL,
        }
    }

    #[test]
    fn stranger_create_pool_not_armed() {
        let mut c = leftover_ready();
        c.mint_armed = false;
        assert!(matches!(decide_enter(&c), EnterDecision::Skip("not_armed")));
    }

    #[test]
    fn dry_run_would_buy() {
        let mut c = leftover_ready();
        c.dry_run = true;
        assert!(matches!(decide_enter(&c), EnterDecision::WouldBuy));
    }

    #[test]
    fn disarmed_would_buy() {
        let mut c = leftover_ready();
        c.runtime_armed = false;
        assert!(matches!(decide_enter(&c), EnterDecision::WouldBuy));
    }

    #[test]
    fn in_flight_skips_second_mint() {
        let mut c = leftover_ready();
        c.open_positions = 1;
        c.open_by_lane = [true, false, false];
        c.committed_sol = DEFAULT_SIZE_SOL;
        assert!(matches!(decide_enter(&c), EnterDecision::Skip("in_flight")));
    }

    #[test]
    fn leftover_enters_when_pack_a_occupied() {
        let mut c = leftover_ready();
        c.open_positions = 1;
        c.open_by_lane = [false, true, false];
        c.committed_sol = DEFAULT_SIZE_SOL;
        assert!(matches!(decide_enter(&c), EnterDecision::Buy));
    }

    #[test]
    fn pack_lane_enters_without_leftover_arm() {
        let mut c = leftover_ready();
        c.mint_armed = false;
        c.lane = Lane::PackA;
        c.dry_run = true;
        assert!(matches!(decide_enter(&c), EnterDecision::WouldBuy));
    }

    #[test]
    fn later_pack_skips_corroborate_not_second_buy() {
        let mut c = leftover_ready();
        c.mint_armed = false;
        c.lane = Lane::PackA;
        c.existing_owner = Some(Lane::LeftoverEarly);
        c.open_positions = 1;
        c.open_by_lane = [true, false, false];
        c.committed_sol = DEFAULT_SIZE_SOL;
        assert!(matches!(
            decide_enter(&c),
            EnterDecision::Skip("corroborate")
        ));
    }

    #[test]
    fn exposure_cap_skips_when_committed_plus_size_exceeds() {
        let mut c = leftover_ready();
        c.lane = Lane::PackB;
        c.open_positions = 2;
        c.open_by_lane = [true, true, false];
        c.committed_sol = DEFAULT_CAP_SOL;
        assert!(matches!(
            decide_enter(&c),
            EnterDecision::Skip("exposure_cap")
        ));
    }

    #[test]
    fn already_bought_restart_safe() {
        let mut c = leftover_ready();
        c.already_bought = true;
        assert!(matches!(
            decide_enter(&c),
            EnterDecision::Skip("already_bought")
        ));
    }

    #[test]
    fn failed_buy_does_not_retry() {
        let mut c = leftover_ready();
        c.already_attempted = true;
        assert!(matches!(
            decide_enter(&c),
            EnterDecision::Skip("already_attempted")
        ));
    }

    #[test]
    fn killed_beats_dry_run() {
        let mut c = leftover_ready();
        c.dry_run = true;
        c.killed = true;
        assert!(matches!(decide_enter(&c), EnterDecision::Skip("killed")));
    }

    #[test]
    fn withdraw_our_pool_flattens() {
        let p = pk(7);
        assert!(should_flatten_withdraw(&p, Some(&p)));
        assert!(!should_flatten_withdraw(&p, Some(&pk(8))));
    }
}
