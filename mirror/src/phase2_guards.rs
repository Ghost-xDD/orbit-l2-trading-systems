//! Phase 2 plan-level source guards. Test-only; no production items.

use crate::classify::classify;
use crate::e492::{E492Venue, E492_ROUTER};
use crate::gmgn::{GmgnVenue, GMGN_ROUTER};
use crate::index::WarmIndex;
use crate::pons::{PonsVenue, PONS_LAB};
use crate::types::{Decoded, EncodeCtx, FeedTx};
use crate::venue::Venue;
use alloy::primitives::{address, Address, Bytes, B256, U256};
use std::panic::{catch_unwind, AssertUnwindSafe};

fn production(src: &str) -> &str {
    src.split("#[cfg(test)]").next().unwrap()
}

fn ctx() -> EncodeCtx {
    EncodeCtx {
        swapper: Address::repeat_byte(0x51),
        recipient: Address::repeat_byte(0x52),
    }
}

fn e492_trade(bin: &[u8]) -> crate::types::LeaderTrade {
    let tx = FeedTx {
        tx_hash: B256::ZERO,
        from: address!("2a16E2aAA49774d4446b1B5732872CF932396b00"),
        to: E492_ROUTER,
        value: U256::ZERO,
        input: Bytes::copy_from_slice(bin),
    };
    match E492Venue.decode(&tx, &WarmIndex::default()) {
        Decoded::Exact(t) => t,
        other => panic!("exact e492, got {other:?}"),
    }
}

fn yoda_trade() -> crate::types::LeaderTrade {
    let tx = FeedTx {
        tx_hash: B256::ZERO,
        from: Address::repeat_byte(0xaa),
        to: GMGN_ROUTER,
        value: U256::from(250_000_000_000_000_000u64),
        input: Bytes::copy_from_slice(include_bytes!("../testdata/gmgn_yoda.bin")),
    };
    match GmgnVenue.decode(&tx, &WarmIndex::default()) {
        Decoded::Exact(t) => t,
        other => panic!("exact yoda, got {other:?}"),
    }
}

fn ur_trade() -> crate::types::LeaderTrade {
    let tx = FeedTx {
        tx_hash: B256::ZERO,
        from: address!("e90c0a6c84125e82b1f8f5f3167953e73338f964"),
        to: crate::ur::UR_ROUTER,
        value: U256::from(4_000_000_000_000_000_000u128),
        input: Bytes::copy_from_slice(include_bytes!("../testdata/ur_v3_v4_chain_buy.bin")),
    };
    match crate::ur::UrVenue.decode(&tx, &WarmIndex::default()) {
        Decoded::Exact(t) => t,
        other => panic!("exact ur, got {other:?}"),
    }
}

fn axiom_trade() -> crate::types::LeaderTrade {
    let tx = FeedTx {
        tx_hash: B256::ZERO,
        from: address!("40e56fa7759c1bdc67764fcd76c8ee7bc9486c08"),
        to: crate::axiom::AXIOM_ROUTER,
        value: U256::from(97_932_079_550_000_000u128),
        input: Bytes::copy_from_slice(include_bytes!("../testdata/axiom_40e56_buy.bin")),
    };
    match crate::axiom::AxiomVenue.decode(&tx, &WarmIndex::default()) {
        Decoded::Exact(t) => t,
        other => panic!("exact axiom, got {other:?}"),
    }
}

fn pons_launch_trade() -> crate::types::LeaderTrade {
    let hex = include_str!("../testdata/pons_term.launchandbuy.hex").trim();
    let input = Bytes::from(
        alloy::primitives::hex::decode(hex.trim_start_matches("0x")).expect("term hex"),
    );
    let tx = FeedTx {
        tx_hash: B256::ZERO,
        from: address!("16F791becC3091037b337504bA5cE62C06EB5dfB"),
        to: PONS_LAB,
        value: U256::from(1),
        input,
    };
    match PonsVenue.decode(&tx, &WarmIndex::default()) {
        Decoded::Exact(t) => t,
        other => panic!("exact pons, got {other:?}"),
    }
}

#[test]
fn fire_path_production_has_no_rpc_or_provider() {
    let files = [
        ("encode.rs", include_str!("encode.rs")),
        ("min_out.rs", include_str!("min_out.rs")),
        ("wallets.rs", include_str!("wallets.rs")),
        ("fire.rs", include_str!("fire.rs")),
        ("detect.rs", include_str!("detect.rs")),
        ("sign.rs", include_str!("sign.rs")),
        ("proportion.rs", include_str!("proportion.rs")),
        ("tripwire.rs", include_str!("tripwire.rs")),
        ("inventory.rs", include_str!("inventory.rs")),
        ("cmd.rs", include_str!("cmd.rs")),
        ("reconcile.rs", include_str!("reconcile.rs")),
        ("timer.rs", include_str!("timer.rs")),
        ("book.rs", include_str!("book.rs")),
        ("burns.rs", include_str!("burns.rs")),
        ("ur.rs", include_str!("ur.rs")),
        ("axiom.rs", include_str!("axiom.rs")),
        ("create2.rs", include_str!("create2.rs")),
        ("instant.rs", include_str!("instant.rs")),
        ("x39.rs", include_str!("x39.rs")),
        ("sigma.rs", include_str!("sigma.rs")),
        ("sigma_grammar.rs", include_str!("sigma_grammar.rs")),
        ("misc_swap.rs", include_str!("misc_swap.rs")),
        ("v2_router.rs", include_str!("v2_router.rs")),
        ("vault.rs", include_str!("vault.rs")),
        ("curve.rs", include_str!("curve.rs")),
        ("mark.rs", include_str!("mark.rs")),
    ];
    for (name, src) in files {
        let prod = production(src);
        for needle in [
            concat!("eth_sendRaw", "Transaction"),
            concat!("estimate", "Gas"),
            concat!("Pro", "vider"),
        ] {
            assert!(
                !prod.contains(needle),
                "{name} production contains {needle}"
            );
        }
        if name == "curve.rs" {
            for needle in [concat!("eth_", "call"), concat!("req", "west"), "std::fs"] {
                assert!(
                    !prod.contains(needle),
                    "curve.rs production contains {needle}"
                );
            }
        }
    }
}

#[test]
fn fire_rs_never_commits_or_sends() {
    let src = production(include_str!("fire.rs"));
    for needle in [
        concat!("commit", "("),
        concat!("crate::", "send"),
        concat!("req", "west"),
    ] {
        assert!(!src.contains(needle), "fire.rs contains {needle}");
    }
}

#[test]
fn fire_and_detect_still_do_not_construct_dual_path() {
    for (name, src) in [
        ("fire.rs", include_str!("fire.rs")),
        ("detect.rs", include_str!("detect.rs")),
    ] {
        for needle in [
            concat!("Dual", "Path"),
            concat!("crate::", "send"),
            concat!("eth_sendRaw", "Transaction"),
        ] {
            assert!(!src.contains(needle), "{name} contains {needle}");
        }
    }
}

#[test]
fn encode_buy_is_panic_free_on_all_venues() {
    let ctx = ctx();
    let gmgn = catch_unwind(AssertUnwindSafe(|| {
        GmgnVenue.encode_buy(&yoda_trade(), U256::from(1), U256::from(1), &ctx)
    }));
    assert!(gmgn.is_ok(), "GmgnVenue::encode_buy panicked");
    assert!(gmgn.unwrap().is_ok(), "GmgnVenue::encode_buy skipped yoda");

    let e492 = catch_unwind(AssertUnwindSafe(|| {
        E492Venue.encode_buy(
            &e492_trade(include_bytes!("../testdata/e492_elon.bin")),
            U256::from(1),
            U256::from(1),
            &ctx,
        )
    }));
    assert!(e492.is_ok(), "E492Venue::encode_buy panicked");
    assert!(e492.unwrap().is_ok(), "E492Venue::encode_buy skipped elon");

    let pons = catch_unwind(AssertUnwindSafe(|| {
        PonsVenue.encode_buy(
            &pons_launch_trade(),
            U256::from(1_000_000_000_000_000_000u64),
            U256::from(1),
            &ctx,
        )
    }));
    assert!(pons.is_ok(), "PonsVenue::encode_buy panicked");
    assert!(
        pons.unwrap().is_ok(),
        "PonsVenue::encode_buy skipped launch"
    );

    let ur = catch_unwind(AssertUnwindSafe(|| {
        crate::ur::UrVenue.encode_buy(&ur_trade(), U256::from(1), U256::from(1), &ctx)
    }));
    assert!(ur.is_ok(), "UrVenue::encode_buy panicked");
    assert!(ur.unwrap().is_ok(), "UrVenue::encode_buy skipped chain buy");

    let axiom = catch_unwind(AssertUnwindSafe(|| {
        crate::axiom::AxiomVenue.encode_buy(&axiom_trade(), U256::from(1), U256::from(1), &ctx)
    }));
    assert!(axiom.is_ok(), "AxiomVenue::encode_buy panicked");
    assert!(
        axiom.unwrap().is_ok(),
        "AxiomVenue::encode_buy skipped v4 buy"
    );
}

#[test]
fn packed_router_0x55c20f86_is_sigma() {
    let needle = concat!("0x55c20", "f86");
    for (name, src) in [
        ("gmgn.rs", include_str!("gmgn.rs")),
        ("e492.rs", include_str!("e492.rs")),
        ("pons.rs", include_str!("pons.rs")),
        ("classify.rs", include_str!("classify.rs")),
        ("detect.rs", include_str!("detect.rs")),
        ("venue.rs", include_str!("venue.rs")),
        ("encode.rs", include_str!("encode.rs")),
    ] {
        assert!(
            !production(src).contains(needle),
            "{name} gained a packed-router decoder"
        );
    }
    let packed = address!("55c20f86d1aac3282782ab7646e704cdbaf36599");
    // Track B: switch to sigma_grammar (Task 3)
    let selector = crate::sigma::SIGMA_SEL;
    let idx = WarmIndex::default();
    let v = crate::replay::default_venues();
    let venues = v.as_slice();
    let hit = classify(packed, selector, &idx, &venues).expect("sigma claims");
    assert_eq!(hit.id(), crate::types::VenueId::Sigma);
    assert!(
        production(include_str!("sigma_grammar.rs")).contains("pub fn parse"),
        "sigma_grammar.rs must be on the RPC-free guard list"
    );
}

#[test]
fn gmgn_is_sell_remains_tx_value_is_zero() {
    let production = production(include_str!("gmgn.rs"));
    let line = concat!("is_sell: tx.value", ".is_zero()");
    assert!(
        production.contains(line),
        "gmgn.rs production lost `{line}`"
    );
    assert_eq!(
        production.matches(line).count(),
        2,
        "Exact + Partial decode both use tx.value.is_zero()"
    );
}

#[test]
fn mirror_detect_bin_may_construct_dual_path_but_not_commit() {
    let src = include_str!("bin/mirror-detect.rs");
    assert!(!src.contains(concat!("commit", "(")));
    assert!(!src.contains(concat!("eth_sendRaw", "Transaction")));
}

#[test]
fn encode_goldens_exist() {
    assert!(!include_bytes!("../testdata/e492_elon.bin").is_empty());
    assert!(!include_bytes!("../testdata/e492_x17z.bin").is_empty());
    assert!(!include_bytes!("../testdata/e492_cp.bin").is_empty());
    assert!(!include_bytes!("../testdata/e492_ct12.bin").is_empty());
    assert!(!include_bytes!("../testdata/e492_weth.bin").is_empty());
    assert!(!include_bytes!("../testdata/gmgn_yoda.bin").is_empty());
    let pons = include_str!("../testdata/pons_term.launchandbuy.hex").trim();
    assert!(pons.starts_with("0x") || pons.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(pons.len() > 8);
}

#[test]
fn every_rostered_tape_selector_is_claimed_or_ignored() {
    // Belt for coverage.rs: any selector on any committed tape that is neither
    // claimed by a venue nor in that tape's ignore list is a coverage gap.
    for t in [
        &crate::coverage::T_2FD1,
        &crate::coverage::T_4D96,
        &crate::coverage::T_D20,
        &crate::coverage::T_547DD6,
        &crate::coverage::T_80C9,
        &crate::coverage::T_3A13,
        &crate::coverage::T_E90C,
    ] {
        if !crate::coverage::has_tape(t.tape) {
            continue;
        }
        let _ = crate::coverage::census(t); // panics with the selector list on a gap
    }
}
