//! Mint candidate router: one bag per mint, one open per lane, three globally.

use solana_sdk::pubkey::Pubkey;

pub const DEFAULT_SIZE_SOL: f64 = 0.05;
pub const DEFAULT_CAP_SOL: f64 = 0.15;
const LAMPORTS_PER_SOL: f64 = 1_000_000_000.0;

fn sol_to_lamports(sol: f64) -> u64 {
    (sol * LAMPORTS_PER_SOL).round() as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lane {
    LeftoverEarly,
    PackA,
    PackB,
}

impl Lane {
    pub fn index(self) -> usize {
        match self {
            Lane::LeftoverEarly => 0,
            Lane::PackA => 1,
            Lane::PackB => 2,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lane::LeftoverEarly => "leftover_early",
            Lane::PackA => "pack_a",
            Lane::PackB => "pack_b",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "leftover_early" | "" => Some(Lane::LeftoverEarly),
            "pack_a" => Some(Lane::PackA),
            "pack_b" => Some(Lane::PackB),
            _ => None,
        }
    }
}

pub fn lane_for_pack(id: super::packs::PackId) -> Lane {
    match id {
        super::packs::PackId::A => Lane::PackA,
        super::packs::PackId::B => Lane::PackB,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub mint: Pubkey,
    pub lane: Lane,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Skip(pub &'static str);

pub fn accept_signal(
    mint: Pubkey,
    lane: Lane,
    existing_owner: Option<Lane>,
    open_by_lane: [bool; 3],
    open_count: usize,
    committed_sol: f64,
    size: f64,
    cap: f64,
) -> Result<Owner, Skip> {
    if existing_owner.is_some() {
        return Err(Skip("corroborate"));
    }
    if open_by_lane[lane.index()] {
        return Err(Skip("in_flight"));
    }
    if open_count >= 3 {
        return Err(Skip("in_flight"));
    }
    let committed_lamports = sol_to_lamports(committed_sol);
    let size_lamports = sol_to_lamports(size);
    let cap_lamports = sol_to_lamports(cap);
    if committed_lamports.saturating_add(size_lamports) > cap_lamports {
        return Err(Skip("exposure_cap"));
    }
    Ok(Owner { mint, lane })
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::pubkey::Pubkey;

    const DEFAULT_SIZE_SOL: f64 = 0.05;
    const DEFAULT_CAP_SOL: f64 = 0.15;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn accept(
        mint: Pubkey,
        lane: Lane,
        existing_owner: Option<Lane>,
        open_by_lane: [bool; 3],
        open_count: usize,
        committed_sol: f64,
    ) -> Result<Owner, Skip> {
        accept_signal(
            mint,
            lane,
            existing_owner,
            open_by_lane,
            open_count,
            committed_sol,
            DEFAULT_SIZE_SOL,
            DEFAULT_CAP_SOL,
        )
    }

    #[test]
    fn first_leftover_owns() {
        let mint = pk(1);
        let got = accept(mint, Lane::LeftoverEarly, None, [false; 3], 0, 0.0).unwrap();
        assert_eq!(
            got,
            Owner {
                mint,
                lane: Lane::LeftoverEarly
            }
        );
    }

    #[test]
    fn later_pack_corroborates_not_second_buy() {
        let mint = pk(1);
        let first = accept(mint, Lane::LeftoverEarly, None, [false; 3], 0, 0.0).unwrap();
        assert_eq!(first.lane, Lane::LeftoverEarly);

        let later = accept(
            mint,
            Lane::PackA,
            Some(first.lane),
            [true, false, false],
            1,
            DEFAULT_SIZE_SOL,
        );
        assert_eq!(later, Err(Skip("corroborate")));
    }

    #[test]
    fn pack_a_open_blocks_second_pack_a() {
        let later = accept(
            pk(2),
            Lane::PackA,
            None,
            [false, true, false],
            1,
            DEFAULT_SIZE_SOL,
        );
        assert_eq!(later, Err(Skip("in_flight")));
    }

    #[test]
    fn three_opens_and_new_mint_skip_in_flight() {
        let got = accept(
            pk(4),
            Lane::LeftoverEarly,
            None,
            [true, true, true],
            3,
            0.15,
        );
        assert_eq!(got, Err(Skip("in_flight")));
    }

    #[test]
    fn committed_plus_size_over_cap_skips_exposure_cap() {
        let got = accept(pk(5), Lane::PackB, None, [true, true, false], 2, 0.15);
        assert_eq!(got, Err(Skip("exposure_cap")));
    }

    #[test]
    fn committed_plus_size_at_cap_allows_owner() {
        let mint = pk(6);
        let got = accept(mint, Lane::LeftoverEarly, None, [false; 3], 0, 0.10).unwrap();
        assert_eq!(
            got,
            Owner {
                mint,
                lane: Lane::LeftoverEarly
            }
        );
    }

    #[test]
    fn same_mint_leftover_then_pack_is_one_owner() {
        let mint = pk(7);
        let first = accept(mint, Lane::LeftoverEarly, None, [false; 3], 0, 0.0).unwrap();
        let later = accept(
            mint,
            Lane::PackB,
            Some(first.lane),
            [true, false, false],
            1,
            DEFAULT_SIZE_SOL,
        );
        assert_eq!(later, Err(Skip("corroborate")));
        assert_eq!(first.lane, Lane::LeftoverEarly);
    }
}
