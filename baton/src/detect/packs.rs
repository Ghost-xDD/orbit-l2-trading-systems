//! Pack roster seed and first-buy predicate (pure). Persistence and decode are later tasks.

use solana_sdk::pubkey::Pubkey;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackId {
    A,
    B,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenerPair {
    pub a: Pubkey,
    pub b: Pubkey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pack {
    pub id: PackId,
    pub enabled: bool,
    pub opener_pairs: Vec<OpenerPair>,
    pub grind_wallets: Vec<Pubkey>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackRoster {
    pub packs: Vec<Pack>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstBuyEvidence {
    pub signers: Vec<Pubkey>,
    pub mint: Pubkey,
    pub ata_pre: Vec<(Pubkey, u64)>,
    pub ata_post: Vec<(Pubkey, u64)>,
    pub sol_delta_negative: bool,
    pub is_pumpswap_buy: bool,
    pub seen_pack_mint: bool,
    pub seen_wallet_mint: bool,
}

fn seed_pk(s: &str) -> Pubkey {
    Pubkey::from_str(s).expect("seeded pack pubkey")
}

impl PackRoster {
    pub fn seeded() -> Self {
        Self {
            packs: vec![
                Pack {
                    id: PackId::A,
                    enabled: true,
                    opener_pairs: vec![OpenerPair {
                        a: seed_pk("AtubNfJkT66poK6Myr9A4NsXebDFBw5nY1nUwP1saBwn"),
                        b: seed_pk("3mo6rJqsKm441zM1Rz9SiVB6zEnpwMAE2rcKfqjMhvJP"),
                    }],
                    grind_wallets: vec![
                        seed_pk("EHFmL3z8S4fHrYaqpWnreVT8ToFghP5gYYxb77qjFice"),
                        seed_pk("2sEnXZP6UJztobpkNBSC43pLzbudjZhgEiCUEuHUmWZL"),
                    ],
                },
                Pack {
                    id: PackId::B,
                    enabled: true,
                    opener_pairs: vec![
                        OpenerPair {
                            a: seed_pk("12Rzw9CS8XFAwmL93UzKUE8toM1ALSwybAqUVjsjgzeK"),
                            b: seed_pk("9nKxE3YSvLes8AQR8HsiWgoDYrwiBJUPR1bSzwVBp56X"),
                        },
                        OpenerPair {
                            a: seed_pk("BbBg76u766gBUjDygvqSF93TyesxJFAk2TR1oX79pD5"),
                            b: seed_pk("7Askb8y6g89gnuTMn5wATp3HecRGbc9aisdaNBgRZWhN"),
                        },
                    ],
                    grind_wallets: Vec::new(),
                },
            ],
        }
    }
}

fn ata_balance(rows: &[(Pubkey, u64)], wallet: &Pubkey) -> Option<u64> {
    rows.iter()
        .find(|(pk, _)| pk == wallet)
        .map(|(_, bal)| *bal)
}

fn pair_in_signers(pair: &OpenerPair, signers: &[Pubkey]) -> bool {
    signers.iter().any(|s| *s == pair.a) && signers.iter().any(|s| *s == pair.b)
}

fn pair_zero_to_positive(pair: &OpenerPair, ev: &FirstBuyEvidence) -> bool {
    match (
        ata_balance(&ev.ata_pre, &pair.a),
        ata_balance(&ev.ata_pre, &pair.b),
        ata_balance(&ev.ata_post, &pair.a),
        ata_balance(&ev.ata_post, &pair.b),
    ) {
        (Some(0), Some(0), Some(post_a), Some(post_b)) if post_a > 0 && post_b > 0 => true,
        _ => false,
    }
}

/// Atub (pack A) and 12Rz (pack B pair 1). Not pair.a of every pair — BbBg is pair.a of B pair 2.
fn is_solo_opener(wallet: &Pubkey) -> bool {
    *wallet == seed_pk("AtubNfJkT66poK6Myr9A4NsXebDFBw5nY1nUwP1saBwn")
        || *wallet == seed_pk("12Rzw9CS8XFAwmL93UzKUE8toM1ALSwybAqUVjsjgzeK")
}

fn wallet_zero_to_positive(wallet: &Pubkey, ev: &FirstBuyEvidence) -> bool {
    match (
        ata_balance(&ev.ata_pre, wallet),
        ata_balance(&ev.ata_post, wallet),
    ) {
        (Some(0), Some(post)) if post > 0 => true,
        _ => false,
    }
}

fn signer_has(signers: &[Pubkey], wallet: &Pubkey) -> bool {
    signers.iter().any(|s| s == wallet)
}

pub fn is_first_buy(roster: &PackRoster, ev: &FirstBuyEvidence) -> Option<PackId> {
    if !ev.is_pumpswap_buy || !ev.sol_delta_negative {
        return None;
    }
    if ev.seen_pack_mint || ev.seen_wallet_mint {
        return None;
    }
    for pack in roster.packs.iter().filter(|p| p.enabled) {
        for pair in &pack.opener_pairs {
            if pair_in_signers(pair, &ev.signers) && pair_zero_to_positive(pair, ev) {
                return Some(pack.id);
            }
            for lead in [pair.a, pair.b] {
                if !is_solo_opener(&lead) || !signer_has(&ev.signers, &lead) {
                    continue;
                }
                let partner = if lead == pair.a { pair.b } else { pair.a };
                if signer_has(&ev.signers, &partner) {
                    continue;
                }
                if wallet_zero_to_positive(&lead, ev) {
                    return Some(pack.id);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_sdk::pubkey::Pubkey;
    use std::str::FromStr;

    fn pk(n: u8) -> Pubkey {
        let mut a = [0u8; 32];
        a[31] = n;
        Pubkey::new_from_array(a)
    }

    fn pack_a_atub() -> Pubkey {
        Pubkey::from_str("AtubNfJkT66poK6Myr9A4NsXebDFBw5nY1nUwP1saBwn").unwrap()
    }

    fn pack_a_3mo6() -> Pubkey {
        Pubkey::from_str("3mo6rJqsKm441zM1Rz9SiVB6zEnpwMAE2rcKfqjMhvJP").unwrap()
    }

    fn pack_a_ehfm() -> Pubkey {
        Pubkey::from_str("EHFmL3z8S4fHrYaqpWnreVT8ToFghP5gYYxb77qjFice").unwrap()
    }

    fn pack_a_2sen() -> Pubkey {
        Pubkey::from_str("2sEnXZP6UJztobpkNBSC43pLzbudjZhgEiCUEuHUmWZL").unwrap()
    }

    fn pack_b_12rz() -> Pubkey {
        Pubkey::from_str("12Rzw9CS8XFAwmL93UzKUE8toM1ALSwybAqUVjsjgzeK").unwrap()
    }

    fn pack_b_9nkx() -> Pubkey {
        Pubkey::from_str("9nKxE3YSvLes8AQR8HsiWgoDYrwiBJUPR1bSzwVBp56X").unwrap()
    }

    fn pack_b_bbbg() -> Pubkey {
        Pubkey::from_str("BbBg76u766gBUjDygvqSF93TyesxJFAk2TR1oX79pD5").unwrap()
    }

    fn pack_b_7ask() -> Pubkey {
        Pubkey::from_str("7Askb8y6g89gnuTMn5wATp3HecRGbc9aisdaNBgRZWhN").unwrap()
    }

    #[test]
    fn pack_a_pair_zero_to_positive_is_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 0), (pack_a_3mo6(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), Some(PackId::A));
    }

    #[test]
    fn grind_nonzero_pre_is_not_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 500), (pack_a_3mo6(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);
    }

    fn solo_ev(signer: Pubkey, pre: u64, post: u64) -> FirstBuyEvidence {
        FirstBuyEvidence {
            signers: vec![signer],
            mint: pk(9),
            ata_pre: vec![(signer, pre)],
            ata_post: vec![(signer, post)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        }
    }

    #[test]
    fn pack_a_atub_solo_zero_to_positive_is_first_buy() {
        let roster = PackRoster::seeded();
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_a_atub(), 0, 1_000)),
            Some(PackId::A)
        );
    }

    #[test]
    fn pack_b_12rz_solo_zero_to_positive_is_first_buy() {
        let roster = PackRoster::seeded();
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_b_12rz(), 0, 1_000)),
            Some(PackId::B)
        );
    }

    #[test]
    fn partner_or_other_opener_solo_is_not_first_buy() {
        let roster = PackRoster::seeded();
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_a_3mo6(), 0, 1_000)),
            None
        );
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_b_9nkx(), 0, 1_000)),
            None
        );
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_b_bbbg(), 0, 1_000)),
            None
        );
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_b_7ask(), 0, 1_000)),
            None
        );
    }

    #[test]
    fn atub_solo_grind_nonzero_pre_is_not_first_buy() {
        let roster = PackRoster::seeded();
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_a_atub(), 500, 1_000)),
            None
        );
        assert_eq!(
            is_first_buy(&roster, &solo_ev(pack_b_12rz(), 500, 1_000)),
            None
        );
    }

    #[test]
    fn already_seen_pack_mint_is_not_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 0), (pack_a_3mo6(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: true,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);
    }

    #[test]
    fn pack_b_either_pair_counts() {
        let roster = PackRoster::seeded();
        let pair1 = FirstBuyEvidence {
            signers: vec![pack_b_12rz(), pack_b_9nkx()],
            mint: pk(9),
            ata_pre: vec![(pack_b_12rz(), 0), (pack_b_9nkx(), 0)],
            ata_post: vec![(pack_b_12rz(), 1_000), (pack_b_9nkx(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        let pair2 = FirstBuyEvidence {
            signers: vec![pack_b_bbbg(), pack_b_7ask()],
            mint: pk(11),
            ata_pre: vec![(pack_b_bbbg(), 0), (pack_b_7ask(), 0)],
            ata_post: vec![(pack_b_bbbg(), 2_000), (pack_b_7ask(), 1_800)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &pair1), Some(PackId::B));
        assert_eq!(is_first_buy(&roster, &pair2), Some(PackId::B));
    }

    #[test]
    fn already_seen_wallet_mint_is_not_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 0), (pack_a_3mo6(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: true,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);
    }

    #[test]
    fn grind_only_wallets_cannot_satisfy_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_ehfm(), pack_a_2sen()],
            mint: pk(9),
            ata_pre: vec![(pack_a_ehfm(), 0), (pack_a_2sen(), 0)],
            ata_post: vec![(pack_a_ehfm(), 1_000), (pack_a_2sen(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);

        let pack_a = roster
            .packs
            .iter()
            .find(|p| p.id == PackId::A)
            .expect("pack a");
        assert!(pack_a.grind_wallets.contains(&pack_a_ehfm()));
        assert!(pack_a.grind_wallets.contains(&pack_a_2sen()));
        for pair in &pack_a.opener_pairs {
            assert_ne!(pair.a, pack_a_ehfm());
            assert_ne!(pair.b, pack_a_ehfm());
            assert_ne!(pair.a, pack_a_2sen());
            assert_ne!(pair.b, pack_a_2sen());
        }
    }

    #[test]
    fn missing_ata_entry_is_not_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);
    }

    #[test]
    fn not_pumpswap_buy_is_not_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 0), (pack_a_3mo6(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 900)],
            sol_delta_negative: true,
            is_pumpswap_buy: false,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);
    }

    #[test]
    fn sol_delta_not_negative_is_not_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 0), (pack_a_3mo6(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 900)],
            sol_delta_negative: false,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);
    }

    #[test]
    fn zero_post_balance_is_not_first_buy() {
        let roster = PackRoster::seeded();
        let ev = FirstBuyEvidence {
            signers: vec![pack_a_atub(), pack_a_3mo6()],
            mint: pk(9),
            ata_pre: vec![(pack_a_atub(), 0), (pack_a_3mo6(), 0)],
            ata_post: vec![(pack_a_atub(), 1_000), (pack_a_3mo6(), 0)],
            sol_delta_negative: true,
            is_pumpswap_buy: true,
            seen_pack_mint: false,
            seen_wallet_mint: false,
        };
        assert_eq!(is_first_buy(&roster, &ev), None);
    }
}
