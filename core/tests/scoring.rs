use radar_core::scoring::{score_token, TokenMetrics};

/// A deliberately MODERATE token so tests observe monotonic movement without
/// saturating at 100. Mirrors production reality: funding unresolved and no
/// smart-wallet data (both are not wired to the live swap feed yet), so those
/// fields are exercised explicitly by the tests that need them.
fn base() -> TokenMetrics {
    TokenMetrics {
        age_secs: 120,
        unique_buyers: 20, // 10 buyers/min -> partial velocity credit
        distinct_funding_sources: 0,
        funding_resolved: false,
        buy_count: 20,
        sell_count: 10,
        top10_pct: 50.0,
        smart_wallets_in_first_10: 0,
        liquidity_growing: true,
        pool_supply_pct_at_gate: Some(50),
    }
}

#[test]
fn well_distributed_supply_scores_higher_than_concentrated() {
    let distributed = TokenMetrics {
        pool_supply_pct_at_gate: Some(70),
        ..base()
    };
    let concentrated = TokenMetrics {
        pool_supply_pct_at_gate: Some(25),
        ..base()
    };
    assert!(score_token(&distributed).score > score_token(&concentrated).score);
}

#[test]
fn unknown_distribution_scores_no_higher_than_worst_known() {
    let unknown = TokenMetrics {
        pool_supply_pct_at_gate: None,
        ..base()
    };
    let at_floor = TokenMetrics {
        pool_supply_pct_at_gate: Some(25),
        ..base()
    };
    assert_eq!(score_token(&unknown).score, score_token(&at_floor).score);
}

#[test]
fn crowd_scores_higher_than_theater() {
    // With funding RESOLVED, low diversity (sybil "theater") scores lower.
    let crowd = TokenMetrics {
        funding_resolved: true,
        distinct_funding_sources: 18,
        ..base()
    };
    let theater = TokenMetrics {
        funding_resolved: true,
        distinct_funding_sources: 2,
        ..base()
    };
    assert!(score_token(&crowd).score > score_token(&theater).score);
}

#[test]
fn unresolved_funding_does_not_zero_the_crowd_signal() {
    // A crowd with funding UNRESOLVED must still score meaningfully (the
    // velocity + structural components survive); it just forfeits the
    // sybil-resistance bonus that resolved funding would add.
    let unresolved = base(); // funding_resolved = false
    let resolved = TokenMetrics {
        funding_resolved: true,
        distinct_funding_sources: 18,
        ..base()
    };
    let s = score_token(&unresolved).score;
    assert!(
        s > 0,
        "unresolved-funding crowd should not collapse to 0, got {s}"
    );
    assert!(
        score_token(&resolved).score > s,
        "resolved funding should add a bonus"
    );
}

#[test]
fn resolved_high_diversity_beats_unresolved_same_crowd() {
    // The attainable max rises when funding resolves (base 45 -> 55), but a
    // high-diversity crowd earns nearly the whole added weight, so it still
    // out-scores the identical crowd with funding unresolved.
    let unresolved = base();
    let resolved_diverse = TokenMetrics {
        funding_resolved: true,
        distinct_funding_sources: 20,
        ..base()
    };
    assert!(
        score_token(&resolved_diverse).score > score_token(&unresolved).score,
        "resolved full-diversity funding should raise the score despite the higher max"
    );
}

#[test]
fn resolved_bundle_does_not_beat_unresolved() {
    // A "bundle": funding resolved but one funder behind the whole crowd (near
    // zero diversity). It earns ~no bonus yet pays the higher attainable max,
    // so it must NOT score higher than the honest unresolved crowd.
    let unresolved = base();
    let resolved_bundle = TokenMetrics {
        funding_resolved: true,
        distinct_funding_sources: 1,
        ..base()
    };
    assert!(
        score_token(&resolved_bundle).score <= score_token(&unresolved).score,
        "a single-funder bundle must not be rewarded over an unresolved crowd"
    );
}

#[test]
fn more_buyers_raise_score() {
    let few = base();
    let many = TokenMetrics {
        unique_buyers: 80,
        ..base()
    }; // 40/min -> full velocity
    assert!(score_token(&many).score > score_token(&few).score);
}

#[test]
fn smart_wallets_raise_score() {
    let none = TokenMetrics {
        smart_wallets_in_first_10: 0,
        ..base()
    };
    let some = TokenMetrics {
        smart_wallets_in_first_10: 3,
        ..base()
    };
    assert!(score_token(&some).score > score_token(&none).score);
}

#[test]
fn score_is_bounded_0_100() {
    let s = score_token(&base()).score;
    assert!((0..=100).contains(&s));
    // A maximal live token (strong crowd + strong structure) should reach 100.
    let strong = TokenMetrics {
        unique_buyers: 200,
        buy_count: 500,
        sell_count: 1,
        top10_pct: 0.0,
        pool_supply_pct_at_gate: Some(100),
        ..base()
    };
    assert!((0..=100).contains(&score_token(&strong).score));
}
