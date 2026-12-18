//! Funding-mix and roster pins for 0x547dd6…. The 30d census lives in coverage.rs
//! (`coverage::T_547DD6`).
use crate::index::WarmIndex;
use crate::types::{FeedTx, Route, VenueId, USDG, WETH};
use crate::venue::Venue;
use alloy::primitives::{address, Address, U256};
use serde::Deserialize;
use std::path::Path;

const LEADER: Address = address!("547dd6e4b0296446837d15776e1d9318ba20824f");

#[derive(Deserialize)]
struct TapeRowIn {
    tx_hash: String,
    class: String,
}

#[test]
fn leader_547dd6_30d_exact_buy_funding_mix() {
    if !crate::coverage::has_tape("leader_547dd6_30d.jsonl") {
        return;
    }
    let (text, txs) = crate::coverage::rows_of("leader_547dd6_30d.jsonl");
    assert!(txs.len() > 100, "tape too thin — rerun the pull");
    // The tape's `class` field is used only to select swap-class txs for the mix.
    let class_by_hash: std::collections::HashMap<_, _> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let r: TapeRowIn = serde_json::from_str(l).unwrap();
            (r.tx_hash.to_lowercase(), r.class)
        })
        .collect();
    assert_eq!(txs.len(), class_by_hash.len());

    let gmgn = crate::gmgn::GmgnVenue;
    let e492 = crate::e492::E492Venue;
    let pons = crate::pons::PonsVenue;
    let ur = crate::ur::UrVenue;
    let instant = crate::instant::InstantVenue;
    let venues: [&dyn Venue; 5] = [&gmgn, &e492, &pons, &ur, &instant];
    let idx = WarmIndex::default();
    let mut native = 0usize;
    let mut weth = 0usize;
    let mut usdg = 0usize;
    let mut other = 0usize;
    for tx in &txs {
        let h = format!("{:#x}", tx.tx_hash);
        if class_by_hash.get(&h).map(String::as_str) != Some("swap") {
            continue;
        }
        let feed = FeedTx {
            tx_hash: tx.tx_hash,
            from: tx.from,
            to: tx.to.unwrap_or_default(),
            value: tx.value,
            input: tx.input.clone(),
        };
        let Some(v) = crate::classify::classify(feed.to, feed.selector(), &idx, &venues) else {
            continue;
        };
        for d in v.decode_all(&feed, &idx) {
            let crate::types::Decoded::Exact(t) = d else {
                continue;
            };
            if t.is_sell {
                continue;
            }
            let Some(token_in) = (match &t.route {
                Route::Uniswap(hops) => hops.first().map(|h| h.token_in),
                Route::Direct { .. } | Route::Passthrough { .. } => None,
            }) else {
                other += 1;
                continue;
            };
            if token_in.is_zero() {
                native += 1;
            } else if token_in == WETH {
                weth += 1;
            } else if token_in == USDG {
                usdg += 1;
            } else {
                other += 1;
            }
        }
    }
    let buys = native + weth + usdg + other;
    eprintln!(
        "547dd6 30d Exact buy funding mix n={buys} native={native} weth={weth} usdg={usdg} other={other}"
    );
    assert!(buys > 0);
    let _ = VenueId::Instant;
}

#[test]
fn roster_547dd6_dust_match_caps() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/roster_547dd6_dust.json");
    let roster = crate::replay::load_roster(Some(&path)).unwrap();
    let cfg = roster.get(LEADER).expect("row");
    assert!(cfg.match_leader);
    assert_eq!(cfg.exit_mode, crate::types::ExitMode::MirrorProportion);
    assert!(cfg.reentries);
    assert_eq!(
        cfg.match_cap_by_asset.get(&USDG).copied(),
        Some(U256::from(2_000_000u64))
    );
    assert_eq!(
        cfg.match_cap_by_asset.get(&WETH).copied(),
        Some(U256::from(818_338_927_547_277u64))
    );
}
