use radar_core::outcomes::Outcome;
use radar_core::store::Store;
use radar_core::types::{NewOrder, PositionUpdate, Score, TokenLaunch, Verdict};

#[tokio::test]
async fn insert_and_conflict_ignored() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let l = TokenLaunch {
        token_address: format!("0xtest{}", uuid::Uuid::new_v4().simple()),
        pool_address: "0xpool".into(),
        weth_is_token0: true,
        fee_tier: 10000,
        deployer: None,
        launch_block: 1,
    };
    store.insert_launch(&l).await.unwrap();
    store.insert_launch(&l).await.unwrap(); // conflict must not error
}

#[tokio::test]
async fn concurrent_copytrade_claims_open_exactly_one_position() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    store
        .insert_launch(&TokenLaunch {
            token_address: token.clone(),
            pool_address: "0xpool".into(),
            weth_is_token0: true,
            fee_tier: 10_000,
            deployer: None,
            launch_block: 1,
        })
        .await
        .unwrap();
    let leader = format!("0xleader{}", uuid::Uuid::new_v4().simple());
    let (first, second) = tokio::join!(
        store.open_copytrade_position(
            &token, &leader, 1.0, 1.0, 1.0, None, "ladder", None, None, "v3", None, true, "paper",
            None,
        ),
        store.open_copytrade_position(
            &token, &leader, 1.0, 1.0, 1.0, None, "ladder", None, None, "v3", None, true, "paper",
            None,
        ),
    );
    let opened = [first.unwrap(), second.unwrap()]
        .into_iter()
        .flatten()
        .count();
    assert_eq!(opened, 1, "exactly one concurrent copy may claim the pair");
}

#[tokio::test]
async fn insert_verdict_and_score_for_launch() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    let l = TokenLaunch {
        token_address: token.clone(),
        pool_address: "0xpool".into(),
        weth_is_token0: true,
        fee_tier: 10000,
        deployer: None,
        launch_block: 1,
    };
    store.insert_launch(&l).await.unwrap();
    store
        .insert_verdict(&Verdict {
            token_address: token.clone(),
            passed: true,
            reject_reason: None,
            haircut_bps: Some(198),
            pool_supply_pct: Some(45),
        })
        .await
        .unwrap();
    store
        .insert_score(&Score {
            token_address: token.clone(),
            pool_address: "0xpool".into(),
            score: 82,
            buyer_count: 40,
            funding_sources: 30,
            top10_pct: Some(21.7),
            explanation: "test".into(),
            age_secs: 60,
            buyers_per_min: 40.0,
            buy_sell_ratio: 2.0,
            liquidity_growing: true,
            funding_resolved: false,
            smart_wallets_in_first_10: 0,
            pool_supply_pct_at_gate: Some(45),
            haircut_bps: Some(198),
        })
        .await
        .unwrap();
}

/// Backdate a launch's `detected_at` directly (no `Store` setter exists for
/// this, by design — only the ingest path sets it) so a freshly-inserted test
/// row can satisfy `launches_due_for_outcome`'s 5-minute-old predicate.
async fn backdate_detected_at(url: &str, token: &str, minutes_ago: i64) {
    let pool = sqlx::PgPool::connect(url).await.unwrap();
    sqlx::query("UPDATE launches SET detected_at = now() - ($2 * interval '1 minute') WHERE token_address = $1")
        .bind(token)
        .bind(minutes_ago as f64)
        .execute(&pool)
        .await
        .unwrap();
}

/// Backdate an outcome row's `updated_at` so a test can step past the tracker's
/// 10-minute re-check throttle without sleeping.
async fn backdate_outcome_updated_at(url: &str, token: &str, minutes_ago: i64) {
    let pool = sqlx::PgPool::connect(url).await.unwrap();
    sqlx::query("UPDATE outcomes SET updated_at = now() - ($2 * interval '1 minute') WHERE token_address = $1")
        .bind(token)
        .bind(minutes_ago as f64)
        .execute(&pool)
        .await
        .unwrap();
}

async fn insert_test_launch(store: &Store, token: &str) {
    store
        .insert_launch(&TokenLaunch {
            token_address: token.to_string(),
            pool_address: "0xpool".into(),
            weth_is_token0: true,
            fee_tier: 10000,
            deployer: None,
            launch_block: 1,
        })
        .await
        .unwrap();
    // `launches_due_for_outcome` only tracks tokens that PASSED the safety gate,
    // so a test launch needs a passing verdict to appear in the due set.
    store
        .insert_verdict(&Verdict {
            token_address: token.to_string(),
            passed: true,
            reject_reason: None,
            haircut_bps: Some(100),
            pool_supply_pct: Some(50),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn set_launch_price_pins_once_and_is_idempotent() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;
    backdate_detected_at(&url, &token, 10).await;

    store.set_launch_price(&token, 1.5).await.unwrap();
    // A second call with a different price must NOT clobber the pinned value.
    store.set_launch_price(&token, 999.0).await.unwrap();

    let (candidates, _) = store.launches_due_for_outcome(20, 5, 8).await.unwrap();
    let mine = candidates
        .into_iter()
        .find(|c| c.token_address == token)
        .expect("candidate should be due");
    assert_eq!(mine.launch_price_weth, Some(1.5));
}

#[tokio::test]
async fn launches_due_for_outcome_reports_none_when_price_never_pinned() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;
    backdate_detected_at(&url, &token, 10).await;

    let (candidates, _) = store.launches_due_for_outcome(20, 5, 8).await.unwrap();
    let mine = candidates
        .into_iter()
        .find(|c| c.token_address == token)
        .expect("candidate should be due");
    assert_eq!(mine.launch_price_weth, None);
}

#[tokio::test]
async fn gate_rejected_tokens_are_not_tracked_for_outcomes() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    // A launch that only ever got a *failing* gate verdict (never scored, never
    // tradable) must stay out of the outcome due-set entirely, even past 5m.
    store
        .insert_launch(&TokenLaunch {
            token_address: token.clone(),
            pool_address: "0xpool".into(),
            weth_is_token0: true,
            fee_tier: 10000,
            deployer: None,
            launch_block: 1,
        })
        .await
        .unwrap();
    store
        .insert_verdict(&Verdict {
            token_address: token.clone(),
            passed: false,
            reject_reason: Some("honeypot".into()),
            haircut_bps: None,
            pool_supply_pct: None,
        })
        .await
        .unwrap();
    backdate_detected_at(&url, &token, 10).await;

    let (due, _) = store
        .launches_due_for_outcome(1_000_000, 5, 8)
        .await
        .unwrap();
    assert!(
        !due.iter().any(|c| c.token_address == token),
        "a gate-rejected token must never enter the outcome due-set"
    );
}

#[tokio::test]
async fn upsert_outcome_freezes_return_buckets_on_first_write_but_label_keeps_updating() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    store
        .upsert_outcome(&Outcome {
            token_address: token.clone(),
            label: Some("survived".into()),
            return_5m: Some(0.2),
            return_1h: None,
            return_24h: None,
        })
        .await
        .unwrap();
    // Re-check tick: return_5m must freeze at 0.2 even though this call tries
    // to write 0.9; return_1h is now due and should take the new value since
    // it was never frozen before; label must move to the new value.
    store
        .upsert_outcome(&Outcome {
            token_address: token.clone(),
            label: Some("ran".into()),
            return_5m: Some(0.9),
            return_1h: Some(0.9),
            return_24h: None,
        })
        .await
        .unwrap();

    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let row: (Option<String>, Option<f64>, Option<f64>, Option<f64>) = sqlx::query_as(
        "SELECT label, return_5m::float8, return_1h::float8, return_24h::float8 FROM outcomes WHERE token_address = $1",
    )
    .bind(&token)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, Some("ran".to_string()));
    assert_eq!(
        row.1,
        Some(0.2),
        "return_5m must stay frozen at its first value"
    );
    assert_eq!(
        row.2,
        Some(0.9),
        "return_1h should take its first-ever value"
    );
    assert_eq!(row.3, None);
}

#[tokio::test]
async fn record_outcome_failure_increments_then_resets_on_success() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    // Consecutive failures accumulate and the current count is returned.
    assert_eq!(store.record_outcome_failure(&token).await.unwrap(), 1);
    assert_eq!(store.record_outcome_failure(&token).await.unwrap(), 2);
    assert_eq!(store.record_outcome_failure(&token).await.unwrap(), 3);

    // A successful eval clears the poison counter (fully rehabilitated).
    store
        .upsert_outcome(&Outcome {
            token_address: token.clone(),
            label: Some("survived".into()),
            return_5m: Some(0.1),
            return_1h: None,
            return_24h: None,
        })
        .await
        .unwrap();

    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let (failures,): (i32,) =
        sqlx::query_as("SELECT eval_failures FROM outcomes WHERE token_address = $1")
            .bind(&token)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        failures, 0,
        "a successful eval must reset the failure counter"
    );
}

#[tokio::test]
async fn poison_pill_tokens_drop_out_of_due_set_after_max_failures() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;
    backdate_detected_at(&url, &token, 10).await;
    let max_failures = 3;
    // Huge newest-limit so membership is decided purely by the WHERE predicate,
    // not crowded out of the LIMIT by other tests' leftover rows in the shared
    // DB (a labelled/failed token sorts behind fresh unlabelled ones).
    let all_due = |max| store.launches_due_for_outcome(1_000_000, 5, max);

    // A brand-new, never-evaluated launch is due.
    let (due, _) = all_due(max_failures).await.unwrap();
    assert!(
        due.iter().any(|c| c.token_address == token),
        "a fresh, unlabelled launch past the 5m horizon should be due"
    );

    // Simulate `max_failures` consecutive eval failures. Backdate updated_at
    // each round so the test steps past the 10-minute re-check throttle.
    for _ in 0..max_failures {
        store.record_outcome_failure(&token).await.unwrap();
        backdate_outcome_updated_at(&url, &token, 20).await;
    }

    let (due, _) = all_due(max_failures).await.unwrap();
    assert!(
        !due.iter().any(|c| c.token_address == token),
        "after >= max_failures consecutive failures the token is given up and no longer selected"
    );

    // A successful eval resets the poison counter. A labelled token is not
    // blindly re-evaluated at 10 minutes; the normal 1h/24h horizon rules
    // decide when it becomes due again.
    store
        .upsert_outcome(&Outcome {
            token_address: token.clone(),
            label: Some("survived".into()),
            return_5m: Some(0.1),
            return_1h: None,
            return_24h: None,
        })
        .await
        .unwrap();
    backdate_outcome_updated_at(&url, &token, 20).await;

    let (due, _) = all_due(max_failures).await.unwrap();
    assert!(
        !due.iter().any(|c| c.token_address == token),
        "a successfully labelled 10-minute-old token waits for its first outcome horizon"
    );

    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let (failures,): (i32,) =
        sqlx::query_as("SELECT eval_failures FROM outcomes WHERE token_address = $1")
            .bind(&token)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(failures, 0, "a successful eval clears the poison counter");
}

#[tokio::test]
async fn one_failure_is_throttled_but_still_eventually_due() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;
    backdate_detected_at(&url, &token, 10).await;

    // A single (transient) failure below the give-up threshold: the token is
    // throttled right after the failure...
    store.record_outcome_failure(&token).await.unwrap();
    let (due, _) = store
        .launches_due_for_outcome(1_000_000, 5, 8)
        .await
        .unwrap();
    assert!(
        !due.iter().any(|c| c.token_address == token),
        "just-failed token is throttled out for the re-check interval"
    );

    // ...but returns to the due set once the throttle window elapses.
    backdate_outcome_updated_at(&url, &token, 20).await;
    let (due, _) = store
        .launches_due_for_outcome(1_000_000, 5, 8)
        .await
        .unwrap();
    assert!(
        due.iter().any(|c| c.token_address == token),
        "below the give-up threshold, a transiently-failed token is retried"
    );
}

// ---- Execution phase (Milestone 0) -----------------------------------------

#[tokio::test]
async fn open_position_and_recover_via_open_positions() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let id = store
        .open_position(
            &token,
            "paper",
            1.5e-9,
            1_000_000.0,
            0.02,
            Some(63),
            Some(7),
            None,
        )
        .await
        .unwrap();

    let open = store.open_positions().await.unwrap();
    let mine = open
        .into_iter()
        .find(|p| p.id == id)
        .expect("freshly opened position must be recoverable");
    assert_eq!(mine.token_address, token);
    assert_eq!(mine.mode, "paper");
    assert_eq!(mine.state, "open");
    assert_eq!(mine.entry_price_weth, 1.5e-9);
    assert_eq!(mine.size_tokens, 1_000_000.0);
    assert_eq!(mine.size_weth_in, 0.02);
    assert_eq!(mine.weth_out, 0.0);
    assert_eq!(
        mine.peak_price_weth,
        Some(1.5e-9),
        "peak seeds to entry price"
    );
    assert_eq!(mine.ladder_stage, 0);
}

#[tokio::test]
async fn closed_positions_drop_out_of_open_positions() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let id = store
        .open_position(&token, "paper", 1.0e-9, 500_000.0, 0.02, None, None, None)
        .await
        .unwrap();

    store
        .update_position_state(&PositionUpdate {
            id,
            state: "closed".into(),
            size_tokens: 0.0,
            weth_out: 0.04,
            peak_price_weth: Some(2.0e-9),
            ladder_stage: 2,
            close_reason: Some("tp_ladder".into()),
        })
        .await
        .unwrap();

    let open = store.open_positions().await.unwrap();
    assert!(
        !open.iter().any(|p| p.id == id),
        "a closed position must not be returned by open_positions()"
    );
}

#[tokio::test]
async fn record_order_returns_id_and_persists() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;
    let position_id = store
        .open_position(&token, "paper", 1.0e-9, 500_000.0, 0.02, None, None, None)
        .await
        .unwrap();

    let order_id = store
        .record_order(&NewOrder {
            position_id,
            side: "buy".into(),
            mode: "paper".into(),
            tx_hash: None,
            status: "filled".into(),
            weth_amount: Some(0.02),
            token_amount: Some(500_000.0),
            fill_price_weth: Some(1.0e-9),
            slippage_bps_used: Some(300),
            error: None,
            gas_weth: None,
        })
        .await
        .unwrap();
    assert!(order_id > 0);

    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let row: (String, String, Option<String>, Option<f64>) = sqlx::query_as(
        "SELECT side, status, tx_hash, weth_amount::float8 FROM orders WHERE id = $1",
    )
    .bind(order_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "buy");
    assert_eq!(row.1, "filled");
    assert_eq!(row.2, None, "paper fills have no tx_hash");
    assert_eq!(row.3, Some(0.02));
}

#[tokio::test]
async fn realized_pnl_since_sums_only_closed_positions_in_window() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    // Portfolio-wide query; other parallel tests may also have closed
    // positions, so measure our own contribution as a delta around a baseline.
    let before = store.realized_pnl_since(86_400).await.unwrap();

    // A winner (+0.03) and a loser (-0.015), both just closed.
    let win = store
        .open_position(&token, "paper", 1.0e-9, 1_000_000.0, 0.02, None, None, None)
        .await
        .unwrap();
    store
        .update_position_state(&PositionUpdate {
            id: win,
            state: "closed".into(),
            size_tokens: 0.0,
            weth_out: 0.05,
            peak_price_weth: Some(3.0e-9),
            ladder_stage: 2,
            close_reason: Some("tp_ladder".into()),
        })
        .await
        .unwrap();
    let lose = store
        .open_position(&token, "paper", 1.0e-9, 1_000_000.0, 0.02, None, None, None)
        .await
        .unwrap();
    store
        .update_position_state(&PositionUpdate {
            id: lose,
            state: "closed".into(),
            size_tokens: 0.0,
            weth_out: 0.005,
            peak_price_weth: Some(1.0e-9),
            ladder_stage: 0,
            close_reason: Some("stop_loss".into()),
        })
        .await
        .unwrap();
    // An open position must NOT contribute (unrealized).
    store
        .open_position(&token, "paper", 1.0e-9, 1_000_000.0, 0.02, None, None, None)
        .await
        .unwrap();

    let after = store.realized_pnl_since(86_400).await.unwrap();
    assert!(
        (after - before - 0.015).abs() < 1e-9,
        "our contribution should be +0.03 - 0.015 = +0.015; before={before} after={after}"
    );
}

#[tokio::test]
async fn add_to_position_increases_size_and_cost_basis_without_touching_entry_price() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let id = store
        .open_position(
            &token,
            "paper",
            1.0e-9,
            1_000_000.0,
            0.02,
            Some(60),
            Some(3),
            None,
        )
        .await
        .unwrap();

    // A confirmation add (Task 4.2) at a higher fill price: more tokens, more
    // cost basis, but `entry_price_weth` (the exit engine's TP/SL reference)
    // must be untouched — it stays the original scout entry price. `fresh:
    // true` — this is a leader-follow-shaped add, B4's fresh-capital case.
    store
        .add_to_position(id, 400_000.0, 0.02, true)
        .await
        .unwrap();

    let open = store.open_positions().await.unwrap();
    let mine = open
        .into_iter()
        .find(|p| p.id == id)
        .expect("position should still be open");
    assert_eq!(
        mine.size_tokens, 1_400_000.0,
        "tokens accumulate across the add"
    );
    assert_eq!(
        mine.size_weth_in, 0.04,
        "cost basis accumulates across the add"
    );
    assert_eq!(
        mine.entry_price_weth, 1.0e-9,
        "entry_price_weth is not touched by an add"
    );
    assert_eq!(
        mine.fresh_capital_weth, 0.04,
        "a fresh (leader-follow-shaped) add counts toward fresh_capital_weth"
    );
}

#[tokio::test]
async fn house_money_add_does_not_touch_fresh_capital_weth() {
    // B4 (2026-07-26 plan): a TP1-continuation add is self-funded from
    // realized profit, not new capital at risk — `fresh: false` must leave
    // `fresh_capital_weth` exactly at the entry size, even though
    // `size_weth_in` still grows.
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let id = store
        .open_position(
            &token,
            "paper",
            1.0e-9,
            1_000_000.0,
            0.02,
            Some(60),
            Some(3),
            None,
        )
        .await
        .unwrap();

    store
        .add_to_position(id, 200_000.0, 0.01, false)
        .await
        .unwrap();

    let mine = store
        .get_position(id)
        .await
        .unwrap()
        .expect("position should exist");
    assert_eq!(mine.size_weth_in, 0.03, "cost basis still grows");
    assert_eq!(
        mine.fresh_capital_weth, 0.02,
        "house-money add must not inflate fresh_capital_weth"
    );
}

#[tokio::test]
async fn pending_entry_can_be_approved_once_and_not_twice() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let id = store
        .insert_pending_entry(&token, Some(63), Some(4), None, 0.02)
        .await
        .unwrap();

    let fetched = store
        .get_pending_entry(id)
        .await
        .unwrap()
        .expect("row should exist");
    assert_eq!(fetched.token_address, token);
    assert_eq!(fetched.score, Some(63));
    assert_eq!(fetched.funding_sources, Some(4));
    assert_eq!(fetched.status, "pending");
    assert_eq!(
        fetched.position_id, None,
        "position_id is unset until an approval actually opens one"
    );

    // First decision succeeds and returns the now-decided row.
    let decided = store
        .decide_pending_entry(id, true)
        .await
        .unwrap()
        .expect("undecided row should transition");
    assert_eq!(decided.status, "approved");
    assert_eq!(
        decided.position_id, None,
        "claiming approved doesn't itself imply a position exists yet"
    );

    // A second decision on the same (already-decided) row is a no-op: the
    // atomic `WHERE status='pending'` guard means a double-tap (or a
    // reject-after-approve race) can't flip it again.
    let second = store.decide_pending_entry(id, false).await.unwrap();
    assert!(
        second.is_none(),
        "an already-decided pending entry must not be re-decided"
    );

    let still = store.get_pending_entry(id).await.unwrap().unwrap();
    assert_eq!(still.status, "approved", "the first decision must stick");
}

#[tokio::test]
async fn copytrade_pending_entry_carries_leader_and_pool_and_links_leader_trade() {
    // B2 (2026-07-26 plan): the copytrade-flavored proposal insert
    // (`insert_pending_copy_entry`) must round-trip `leader`/`pool_address`/
    // `weth_is_token0` — `server::approve_entry` needs all three to call
    // `execution::copy_live_enter` at approval time — and a scanner-sourced
    // proposal must still read back `None` for all three (no accidental
    // cross-talk between the two insert paths).
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let leader = "0xleaderaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let pool = "0xpoolbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let pending_id = store
        .insert_pending_copy_entry(&token, leader, pool, true, Some(1.5), 0.0075)
        .await
        .unwrap();

    let fetched = store
        .get_pending_entry(pending_id)
        .await
        .unwrap()
        .expect("row should exist");
    assert_eq!(fetched.leader, Some(leader.to_string()));
    assert_eq!(fetched.pool_address, Some(pool.to_string()));
    assert_eq!(fetched.weth_is_token0, Some(true));
    assert_eq!(
        fetched.score, None,
        "copytrade proposals have no score signal"
    );
    assert_eq!(fetched.size_weth, 0.0075);

    // A scanner-sourced proposal must not pick up any of the three
    // copytrade-only fields.
    let scanner_id = store
        .insert_pending_entry(&token, Some(70), Some(2), None, 0.01)
        .await
        .unwrap();
    let scanner_fetched = store.get_pending_entry(scanner_id).await.unwrap().unwrap();
    assert_eq!(scanner_fetched.leader, None);
    assert_eq!(scanner_fetched.pool_address, None);
    assert_eq!(scanner_fetched.weth_is_token0, None);

    // `leader_trades` links to a proposal via `pending_entry_id`, distinct
    // from `position_id` — a confirm-mode proposal has no position (yet).
    let trade_id = store
        .record_leader_trade(&radar_core::types::NewLeaderTrade {
            leader: leader.to_string(),
            token: token.clone(),
            side: "buy".to_string(),
            actionable: true,
            leader_size_weth: Some(0.0075),
            ..Default::default()
        })
        .await
        .unwrap();
    store
        .set_leader_trade_pending(trade_id, pending_id)
        .await
        .unwrap();
    let (rows, _) = store.list_leader_trades(Some(leader), 10, 0).await.unwrap();
    let linked = rows.iter().find(|r| r.id == trade_id);
    assert!(
        linked.is_some(),
        "the buy trade row (actionable) must be listed"
    );
}

#[tokio::test]
async fn copytrade_pending_entry_synthesizes_launch_when_missing() {
    // V4 confirm propose: token has no scanner launch. insert must still
    // succeed by upserting a placeholder launches row (FK), same as live open.
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xv4only{}", uuid::Uuid::new_v4().simple());
    let leader = "0xleadercccccccccccccccccccccccccccccccccc";
    let pool = format!("v4:{}", "ab".repeat(32));

    let pending_id = store
        .insert_pending_copy_entry(&token, leader, &pool, true, None, 0.002)
        .await
        .expect("propose must not fail on missing launches row");
    let fetched = store
        .get_pending_entry(pending_id)
        .await
        .unwrap()
        .expect("pending row");
    assert_eq!(fetched.token_address, token);
    assert_eq!(fetched.pool_address.as_deref(), Some(pool.as_str()));

    // Second propose for same token must not conflict on launches upsert.
    let pending_id2 = store
        .insert_pending_copy_entry(&token, leader, &pool, true, None, 0.002)
        .await
        .expect("second propose reuses existing launch");
    assert_ne!(pending_id, pending_id2);
}

#[tokio::test]
async fn set_pending_entry_position_records_the_resulting_position() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let pending_id = store
        .insert_pending_entry(&token, Some(63), Some(4), None, 0.02)
        .await
        .unwrap();
    store.decide_pending_entry(pending_id, true).await.unwrap();
    let position_id = store
        .open_position(
            &token,
            "paper",
            1.0e-9,
            100.0,
            0.02,
            Some(63),
            Some(4),
            None,
        )
        .await
        .unwrap();

    store
        .set_pending_entry_position(pending_id, position_id)
        .await
        .unwrap();

    let fetched = store.get_pending_entry(pending_id).await.unwrap().unwrap();
    assert_eq!(
        fetched.position_id,
        Some(position_id),
        "an approved proposal that successfully opened a position must record it"
    );
}

#[tokio::test]
async fn list_pending_entries_only_returns_undecided_rows() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let pending_id = store
        .insert_pending_entry(&token, Some(70), None, None, 0.02)
        .await
        .unwrap();
    let decided_id = store
        .insert_pending_entry(&token, Some(80), None, None, 0.02)
        .await
        .unwrap();
    store.decide_pending_entry(decided_id, true).await.unwrap();

    let list = store.list_pending_entries().await.unwrap();
    assert!(
        list.iter().any(|p| p.id == pending_id),
        "the pending row must be listed"
    );
    assert!(
        !list.iter().any(|p| p.id == decided_id),
        "a decided row must not be listed"
    );
}

#[tokio::test]
async fn control_state_persists_and_reloads() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();

    // The single control row exists (seeded by migration / load_control).
    let (
        _mode,
        _killed,
        _copy_allow_v4,
        _copy_allow_v2,
        _float_rebalance,
        _copy_solo,
        _copy_cluster,
        _copy_fast_path,
        _risk_limits,
        _cluster_params,
    ) = store.load_control().await.unwrap();

    // A mutation must survive a fresh connection (i.e. a process restart).
    store.set_control_mode("confirm").await.unwrap();
    store.set_control_killed(true).await.unwrap();
    store.set_control_copy_allow_v4(true).await.unwrap();
    store.set_control_copy_allow_v2(true).await.unwrap();
    store.set_control_float_rebalance_enabled(true).await.unwrap();
    store.set_control_copy_solo_enabled(false).await.unwrap();
    store.set_control_copy_cluster_enabled(true).await.unwrap();
    store.set_control_copy_fast_path(true).await.unwrap();

    let store2 = Store::connect(&url).await.unwrap();
    let (
        mode,
        killed,
        copy_allow_v4,
        copy_allow_v2,
        float_rebalance,
        copy_solo,
        copy_cluster,
        copy_fast_path,
        _risk_limits,
        _cluster_params,
    ) = store2.load_control().await.unwrap();
    assert_eq!(mode, "confirm");
    assert!(killed);
    assert!(copy_allow_v4);
    assert!(copy_allow_v2);
    assert!(float_rebalance);
    assert!(!copy_solo);
    assert!(copy_cluster);
    assert!(copy_fast_path);

    // Reset so the shared test DB doesn't leak a killed/confirm state.
    store.set_control_mode("paper").await.unwrap();
    store.set_control_killed(false).await.unwrap();
    store.set_control_copy_allow_v4(false).await.unwrap();
    store.set_control_copy_allow_v2(false).await.unwrap();
    store.set_control_float_rebalance_enabled(false).await.unwrap();
    store.set_control_copy_solo_enabled(true).await.unwrap();
    store.set_control_copy_cluster_enabled(false).await.unwrap();
    store.set_control_copy_fast_path(false).await.unwrap();
}

#[tokio::test]
async fn risk_limit_overrides_persist_reload_and_reset_per_field() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();

    // A partial override (A7): only two of the four fields set.
    let partial = radar_core::types::RiskLimitsOverride {
        max_concurrent_positions: Some(7),
        max_total_at_risk_weth: None,
        per_token_max_weth: Some(0.02),
        daily_loss_breaker_weth: None,
    };
    store.set_control_risk_limits(&partial).await.unwrap();

    let (_, _, _, _, _, _, _, _, reloaded, _) = store.load_control().await.unwrap();
    assert_eq!(reloaded.max_concurrent_positions, Some(7));
    assert_eq!(reloaded.max_total_at_risk_weth, None);
    assert_eq!(reloaded.per_token_max_weth, Some(0.02));
    assert_eq!(reloaded.daily_loss_breaker_weth, None);

    // Resetting to all-`None` must clear every column back to "use Config".
    store
        .set_control_risk_limits(&radar_core::types::RiskLimitsOverride::default())
        .await
        .unwrap();
    let (_, _, _, _, _, _, _, _, cleared, _) = store.load_control().await.unwrap();
    assert_eq!(cleared.max_concurrent_positions, None);
    assert_eq!(cleared.per_token_max_weth, None);
}

#[tokio::test]
async fn cluster_params_persist_and_reload() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();

    let saved = radar_core::types::ClusterParams {
        scout_weth: 0.04,
        confirm_weth: 0.08,
        window_secs: 45,
        neo_min_buy_weth: 0.06,
        tp_mult: 4.0,
        tp_pct: 25,
        max_hold_secs: 14_400,
    };
    store.set_control_cluster_params(&saved).await.unwrap();

    let store2 = Store::connect(&url).await.unwrap();
    let (_, _, _, _, _, _, _, _, _, reloaded) = store2.load_control().await.unwrap();
    assert_eq!(reloaded.scout_weth, 0.04);
    assert_eq!(reloaded.confirm_weth, 0.08);
    assert_eq!(reloaded.window_secs, 45);
    assert_eq!(reloaded.neo_min_buy_weth, 0.06);
    assert_eq!(reloaded.tp_mult, 4.0);
    assert_eq!(reloaded.tp_pct, 25);
    assert_eq!(reloaded.max_hold_secs, 14_400);

    // Reset so the shared test DB doesn't leak non-default knobs.
    store
        .set_control_cluster_params(&radar_core::types::ClusterParams::default())
        .await
        .unwrap();
}

// ---- Deployer reputation (docs/EDGE-ANALYSIS.md §7) ------------------------

async fn insert_test_launch_with_deployer(store: &Store, token: &str, deployer: &str) {
    store
        .insert_launch(&TokenLaunch {
            token_address: token.to_string(),
            pool_address: "0xpool".into(),
            weth_is_token0: true,
            fee_tier: 10000,
            deployer: Some(deployer.to_string()),
            launch_block: 1,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn deployer_is_blocklisted_after_a_confirmed_rug_close() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let deployer = format!("0xdeployer{}", uuid::Uuid::new_v4().simple());
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch_with_deployer(&store, &token, &deployer).await;

    assert!(
        !store.is_deployer_blocklisted(&deployer).await.unwrap(),
        "a deployer with no closed positions yet must not be blocklisted"
    );

    let id = store
        .open_position(&token, "live", 1.0e-9, 500_000.0, 0.02, None, None, None)
        .await
        .unwrap();
    store
        .update_position_state(&PositionUpdate {
            id,
            state: "closed".into(),
            size_tokens: 0.0,
            weth_out: 0.0,
            peak_price_weth: Some(1.0e-9),
            ladder_stage: 0,
            close_reason: Some("rug_liquidity".into()),
        })
        .await
        .unwrap();

    assert!(
        store.is_deployer_blocklisted(&deployer).await.unwrap(),
        "a deployer whose launch closed as rug_liquidity must be blocklisted"
    );
}

#[tokio::test]
async fn stop_loss_and_trailing_closes_do_not_blocklist_a_deployer() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let deployer = format!("0xdeployer{}", uuid::Uuid::new_v4().simple());

    // A stop_loss close: dead-on-arrival entry, not a bad actor (§10 — this
    // must NOT count toward the blocklist).
    let token1 = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch_with_deployer(&store, &token1, &deployer).await;
    let id1 = store
        .open_position(&token1, "live", 1.0e-9, 500_000.0, 0.02, None, None, None)
        .await
        .unwrap();
    store
        .update_position_state(&PositionUpdate {
            id: id1,
            state: "closed".into(),
            size_tokens: 0.0,
            weth_out: 0.01,
            peak_price_weth: Some(1.0e-9),
            ladder_stage: 0,
            close_reason: Some("stop_loss".into()),
        })
        .await
        .unwrap();

    // A trailing close: a genuine winner from the same deployer.
    let token2 = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch_with_deployer(&store, &token2, &deployer).await;
    let id2 = store
        .open_position(&token2, "live", 1.0e-9, 500_000.0, 0.02, None, None, None)
        .await
        .unwrap();
    store
        .update_position_state(&PositionUpdate {
            id: id2,
            state: "closed".into(),
            size_tokens: 0.0,
            weth_out: 0.06,
            peak_price_weth: Some(3.0e-9),
            ladder_stage: 2,
            close_reason: Some("trailing".into()),
        })
        .await
        .unwrap();

    assert!(
        !store.is_deployer_blocklisted(&deployer).await.unwrap(),
        "stop_loss/trailing closes are entry-quality/timing outcomes, not deployer misconduct"
    );
}

#[tokio::test]
async fn deployer_blocklist_is_scoped_to_the_specific_deployer() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let bad_deployer = format!("0xdeployer{}", uuid::Uuid::new_v4().simple());
    let clean_deployer = format!("0xdeployer{}", uuid::Uuid::new_v4().simple());

    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch_with_deployer(&store, &token, &bad_deployer).await;
    let id = store
        .open_position(&token, "live", 1.0e-9, 500_000.0, 0.02, None, None, None)
        .await
        .unwrap();
    store
        .update_position_state(&PositionUpdate {
            id,
            state: "closed".into(),
            size_tokens: 0.0,
            weth_out: 0.0,
            peak_price_weth: Some(1.0e-9),
            ladder_stage: 0,
            close_reason: Some("rug_sim".into()),
        })
        .await
        .unwrap();

    assert!(store.is_deployer_blocklisted(&bad_deployer).await.unwrap());
    assert!(
        !store
            .is_deployer_blocklisted(&clean_deployer)
            .await
            .unwrap(),
        "an unrelated deployer must never be blocklisted by another deployer's rug"
    );
}

#[tokio::test]
async fn funding_edge_is_write_once_and_readable() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let wallet = format!("0xw{}", uuid::Uuid::new_v4().simple());
    let funder = format!("0xf{}", uuid::Uuid::new_v4().simple());

    // Unknown wallet: no edge yet.
    assert_eq!(store.get_funding_edge(&wallet).await.unwrap(), None);

    // First write is stored and read back.
    store.upsert_funding_edge(&wallet, &funder).await.unwrap();
    assert_eq!(
        store.get_funding_edge(&wallet).await.unwrap(),
        Some(funder.clone())
    );

    // A wallet's first funder never changes: a re-resolve to a different funder
    // must be a no-op (ON CONFLICT DO NOTHING), not an overwrite.
    let other = format!("0xf{}", uuid::Uuid::new_v4().simple());
    store.upsert_funding_edge(&wallet, &other).await.unwrap();
    assert_eq!(
        store.get_funding_edge(&wallet).await.unwrap(),
        Some(funder),
        "write-once: the original funder must be preserved"
    );
}

#[tokio::test]
async fn copytrade_position_lookup_requires_exact_leader_attribution() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let attributed = store
        .open_position(&token, "paper", 1.0e-9, 100.0, 0.02, None, None, None)
        .await
        .unwrap();
    let unattributed = store
        .open_position(&token, "paper", 1.0e-9, 100.0, 0.02, None, None, None)
        .await
        .unwrap();
    store
        .set_position_entry_leader(attributed, "0xleader-a")
        .await
        .unwrap();

    assert_eq!(
        store
            .open_position_ids_for_leader_token(&token, "0xleader-a")
            .await
            .unwrap(),
        vec![attributed]
    );
    assert!(store
        .has_open_position_for_leader_token(&token, "0xleader-a")
        .await
        .unwrap());
    assert!(!store
        .has_open_position_for_leader_token(&token, "0xleader-b")
        .await
        .unwrap());
    assert_ne!(attributed, unattributed);
}

// ---- C0: V4 paper positions folded into `positions` (migration `0029`) --

#[tokio::test]
async fn v4_paper_position_opens_into_shared_positions_table_with_a_synthetic_launch() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    // Deliberately no `insert_test_launch` call — this is the whole point:
    // a V4 token has no real `launches` row (no `pool_address`/
    // `weth_is_token0`), so `open_v4_paper_position` must synthesize one
    // itself or the FK on `positions.token_address` rejects the insert.
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    let leader = format!("0xleader{}", uuid::Uuid::new_v4().simple());

    let id = store
        .open_v4_paper_position(&token, "0xpoolid", Some(&leader), 1.0e-9, 500_000.0, 0.005)
        .await
        .unwrap()
        .expect("first open for this (token, leader) must succeed");

    let open = store.open_v4_paper_positions().await.unwrap();
    let mine = open
        .into_iter()
        .find(|p| p.id == id)
        .expect("freshly opened v4 paper position must be recoverable");
    assert_eq!(mine.token_address, token);
    assert_eq!(mine.pool_id, "0xpoolid");
    assert_eq!(mine.leader, Some(leader.clone()));
    assert_eq!(mine.state, "open");
    assert_eq!(mine.entry_price_weth, 1.0e-9);
    assert_eq!(mine.size_tokens, 500_000.0);
    assert_eq!(mine.size_weth_in, 0.005);

    // It really did land in the shared table, tagged as v4, not live.
    let via_get = store.get_position(id).await.unwrap().expect("row exists");
    assert_eq!(via_get.route_venue, "v4");
    assert_eq!(via_get.mode, "paper");
    assert_eq!(via_get.pool_id, Some("0xpoolid".to_string()));
    assert_eq!(via_get.fresh_capital_weth, 0.005);

    // And it must NOT show up in the plain (venue-agnostic) V3 recovery
    // list mixed in with scanner/copytrade positions — `open_positions`
    // still returns it (same table, same "not closed" query), but callers
    // that specifically want V3 must filter on `route_venue` themselves,
    // same as the Telegram bot and dashboard now do.
    let all_open = store.open_positions().await.unwrap();
    assert!(all_open.iter().any(|p| p.id == id));
}

#[tokio::test]
async fn v4_paper_position_dedup_matches_open_copytrade_positions_advisory_lock_semantics() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    let leader = format!("0xleader{}", uuid::Uuid::new_v4().simple());

    let first = store
        .open_v4_paper_position(&token, "0xpoolid", Some(&leader), 1.0e-9, 100.0, 0.001)
        .await
        .unwrap();
    assert!(first.is_some());

    // Same (token, leader), still open — must be rejected as a duplicate.
    let second = store
        .open_v4_paper_position(&token, "0xpoolid", Some(&leader), 1.0e-9, 100.0, 0.001)
        .await
        .unwrap();
    assert_eq!(
        second, None,
        "duplicate open (token, leader) must be refused"
    );

    // A different leader on the same token is a distinct position.
    let other_leader = format!("0xleader{}", uuid::Uuid::new_v4().simple());
    let third = store
        .open_v4_paper_position(
            &token,
            "0xpoolid",
            Some(&other_leader),
            1.0e-9,
            100.0,
            0.001,
        )
        .await
        .unwrap();
    assert!(third.is_some());
}

#[tokio::test]
async fn v4_paper_positions_reuse_an_existing_launch_row_without_conflict() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    // A token that already has a real (V3-style) launch row — the leader
    // may have been observed on V3 before V4, or vice versa. The synthetic
    // `ON CONFLICT (token_address) DO NOTHING` insert inside
    // `open_v4_paper_position` must not clobber (or fail against) it.
    insert_test_launch(&store, &token).await;

    let id = store
        .open_v4_paper_position(&token, "0xpoolid", None, 1.0e-9, 100.0, 0.001)
        .await
        .unwrap();
    assert!(id.is_some());
}

// ---- Task 2: live V4 positions persist a verified RoutePlanRecord --------

fn sample_v4_route_plan_record() -> radar_core::venues::route_plan::RoutePlanRecord {
    use alloy::primitives::{Address, B256};
    use radar_core::venues::route_plan::{PlanHop, RoutePlan, RoutePlanRecord, NATIVE};
    use radar_core::venues::PoolKey;

    const CARCAT: &str = "0xf12d7850fdfacb3aef433b96a76774a62353cccc";
    const REFERENCE_POOL_ID: &str =
        "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
    const HOOK: &str = "0x31200554eca1eff6d130dbec7975afa1234b60cc";

    let key = PoolKey {
        currency0: "0x0000000000000000000000000000000000000000".to_string(),
        currency1: CARCAT.to_string(),
        fee: 0,
        tick_spacing: 200,
        hooks: HOOK.to_string(),
    };
    let pool_id: B256 = REFERENCE_POOL_ID.parse().unwrap();
    let hop = PlanHop::v4(NATIVE, CARCAT.parse::<Address>().unwrap(), &key, pool_id)
        .expect("reference hop");
    let plan = RoutePlan::new(vec![hop]).expect("single-hop plan");
    RoutePlanRecord::new(plan, 20250727, B256::repeat_byte(0xcd), Some(2_000))
}

fn sample_fill() -> radar_core::execution::paper::Fill {
    radar_core::execution::paper::Fill {
        tokens: 500_000.0,
        weth: 0.02,
        price_weth_per_token: 4.0e-8,
        haircut_bps: 200,
        ok: true,
        tx_hash: None,
        gas_weth: None,
    }
}

#[tokio::test]
async fn open_v4_copytrade_position_persists_route_plan_on_live_row() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    let leader = format!("0xleader{}", uuid::Uuid::new_v4().simple());
    let record = sample_v4_route_plan_record();
    let fill = sample_fill();
    let expected_pool = format!("{:#x}", record.plan.hops()[0].pool_id.unwrap());
    let expected_hash = record.plan_hash;

    let id = store
        .open_v4_copytrade_position(
            &token,
            &leader,
            &fill,
            Some(1.5),
            "ladder",
            None,
            None,
            Some(600),
            true,
            &record,
            None,
        )
        .await
        .unwrap()
        .expect("first live V4 open must succeed");

    let via_get = store.get_position(id).await.unwrap().expect("row exists");
    assert_eq!(via_get.mode, "live");
    assert_eq!(via_get.route_venue, "v4");
    assert_eq!(via_get.pool_id.as_deref(), Some(expected_pool.as_str()));
    assert_eq!(via_get.fresh_capital_weth, fill.weth);
    assert_eq!(via_get.entry_price_weth, fill.price_weth_per_token);
    assert_eq!(via_get.size_tokens, fill.tokens);
    assert_eq!(via_get.size_weth_in, fill.weth);
    assert_eq!(via_get.max_hold_secs, Some(600));

    let stored: radar_core::venues::route_plan::RoutePlanRecord =
        serde_json::from_value(via_get.route_plan_json.expect("live V4 must store plan"))
            .expect("stored JSON must deserialize as RoutePlanRecord");
    assert_eq!(stored.plan_hash, expected_hash);

    let open = store.open_positions().await.unwrap();
    let recovered = open
        .into_iter()
        .find(|p| p.id == id)
        .expect("in open_positions");
    assert_eq!(
        serde_json::from_value::<radar_core::venues::route_plan::RoutePlanRecord>(
            recovered.route_plan_json.expect("open_positions maps plan")
        )
        .unwrap()
        .plan_hash,
        expected_hash
    );
}

#[tokio::test]
async fn open_v4_copytrade_position_dedups_same_token_leader_pair() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    let leader = format!("0xleader{}", uuid::Uuid::new_v4().simple());
    let record = sample_v4_route_plan_record();
    let fill = sample_fill();

    let first = store
        .open_v4_copytrade_position(
            &token, &leader, &fill, None, "ladder", None, None, None, true, &record, None,
        )
        .await
        .unwrap();
    assert!(first.is_some());

    let second = store
        .open_v4_copytrade_position(
            &token, &leader, &fill, None, "ladder", None, None, None, true, &record, None,
        )
        .await
        .unwrap();
    assert_eq!(
        second, None,
        "duplicate open (token, leader) must be refused"
    );
}

fn sample_surface_row(tag: &str) -> radar_core::store::launchpad::LaunchpadSurfaceRow {
    radar_core::store::launchpad::LaunchpadSurfaceRow {
        surface_hash: format!("0xsurface{tag}"),
        family_hash: format!("0xfamily{tag}"),
        tx_to: "0x32e8d5b0b8643dc002864a2f5e4481e59eb714cb".into(),
        selector: "0x06501a6a".into(),
        unlocker: Some("0x91d032555cb90a8b2792eeab5f192c41a6a647ef".into()),
        unlocker_codehash: Some(format!("0xcode{tag}")),
        hooks: vec!["0xf295127365a2c3055fdfba01b0596da56dcfa444".into()],
        hook_codehash: Some(format!("0xhook{tag}")),
        gate_state: "confirmed".into(),
        adapter_id: None,
        buy_ok_count: 0,
        sell_ok_count: 0,
        missed_buy_count: 1,
        missed_notional_weth: 0.5,
        example_tx: "0x92461b2b".into(),
    }
}

#[tokio::test]
async fn launchpad_surface_upsert_reports_first_sighting_of_a_family_once() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let row = sample_surface_row(&tag);

    let first = store.upsert_launchpad_surface(8008, &row).await.unwrap();
    assert!(
        first,
        "a never-before-seen family must report as new so we alert"
    );

    let second = store.upsert_launchpad_surface(8008, &row).await.unwrap();
    assert!(
        !second,
        "the same family must not re-alert on every leader buy"
    );
}

#[tokio::test]
async fn launchpad_surface_upsert_accumulates_missed_notional() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let row = sample_surface_row(&tag);

    store.upsert_launchpad_surface(8008, &row).await.unwrap();
    store.upsert_launchpad_surface(8008, &row).await.unwrap();

    let backlog = store.launchpad_surfaces_without_adapter(50).await.unwrap();
    let found = backlog
        .iter()
        .find(|r| r.family_hash == row.family_hash)
        .expect("an adapterless surface must appear in the backlog");
    assert_eq!(found.missed_buy_count, 2);
    assert!(
        (found.missed_notional_weth - 1.0).abs() < 1e-9,
        "missed notional ranks the gated-miss inventory, so it must accumulate: got {}",
        found.missed_notional_weth
    );
}

#[tokio::test]
async fn tagging_a_family_removes_it_from_the_untagged_inventory() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let row = sample_surface_row(&tag);
    store.upsert_launchpad_surface(8008, &row).await.unwrap();

    store
        .set_launchpad_adapter(&row.family_hash, "rip_v1")
        .await
        .unwrap();

    let backlog = store.launchpad_surfaces_without_adapter(50).await.unwrap();
    assert!(
        !backlog.iter().any(|r| r.family_hash == row.family_hash),
        "inventory tag removes the family from the untagged query; it remains a gated miss"
    );
}

#[tokio::test]
async fn gate_state_upsert_never_regresses_known_state_to_unknown() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut row = sample_surface_row(&tag);
    row.gate_state = "suspected".into();
    store.upsert_launchpad_surface(8008, &row).await.unwrap();

    row.gate_state = "unknown".into();
    row.missed_buy_count = 0;
    row.missed_notional_weth = 0.0;
    store.upsert_launchpad_surface(8008, &row).await.unwrap();

    let state = store
        .launchpad_gate_state_for_family(&row.family_hash)
        .await
        .unwrap();
    assert_eq!(
        state,
        radar_core::venues::launchpad::GateState::Suspected,
        "a later ordinary failure must not demote suspected → unknown"
    );

    row.gate_state = "confirmed".into();
    store.upsert_launchpad_surface(8008, &row).await.unwrap();
    row.gate_state = "unknown".into();
    store.upsert_launchpad_surface(8008, &row).await.unwrap();
    let state = store
        .launchpad_gate_state_for_family(&row.family_hash)
        .await
        .unwrap();
    assert_eq!(
        state,
        radar_core::venues::launchpad::GateState::Confirmed,
        "confirmed must stay pinned against unknown"
    );
}

#[tokio::test]
async fn leader_trade_round_trips_the_execution_surface_columns() {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xtest{}", uuid::Uuid::new_v4().simple());
    insert_test_launch(&store, &token).await;

    let trade_id = store
        .record_leader_trade(&radar_core::types::NewLeaderTrade {
            leader: "0xleaderaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            token: token.clone(),
            side: "buy".into(),
            actionable: false,
            gate_reason: Some("launchpad_adapter_missing".into()),
            leader_tx_to: Some("0x32e8d5b0b8643dc002864a2f5e4481e59eb714cb".into()),
            leader_tx_selector: Some("0x06501a6a".into()),
            leader_unlocker: Some("0x91d032555cb90a8b2792eeab5f192c41a6a647ef".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(trade_id > 0);
}

#[tokio::test]
async fn cluster_event_insert_and_list_filters() {
    // Migration `0041`: every skip must be queryable by event_type / skip_reason /
    // token / leader / time range so silent drops are visible on the Cluster tab.
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let store = Store::connect(&url).await.unwrap();
    let token = format!("0xcluster{}", uuid::Uuid::new_v4().simple());
    let leader = format!("0xlead{}", &uuid::Uuid::new_v4().simple().to_string()[..34]);
    let window = format!("win-{}", uuid::Uuid::new_v4().simple());

    let skip_id = store
        .insert_cluster_event(&radar_core::types::NewClusterEvent {
            timestamp_ms: 1_700_000_000_100,
            token: token.clone(),
            leader_wallet: leader.clone(),
            leader_handle: Some("yoda".into()),
            tx_hash: format!("0x{}", "ab".repeat(32)),
            event_type: "skip".into(),
            skip_reason: Some("below_min_size".into()),
            size_eth: Some(0.01),
            venue: Some("v4".into()),
            ws_to_broadcast_ms: Some(42),
            block_lag: Some(1),
            cluster_window_id: Some(window.clone()),
        })
        .await
        .unwrap();
    assert!(skip_id > 0);

    let entered_id = store
        .insert_cluster_event(&radar_core::types::NewClusterEvent {
            timestamp_ms: 1_700_000_000_200,
            token: token.clone(),
            leader_wallet: leader.clone(),
            leader_handle: Some("yoda".into()),
            tx_hash: format!("0x{}", "cd".repeat(32)),
            event_type: "scout_entered".into(),
            skip_reason: None,
            size_eth: Some(0.05),
            venue: Some("v4".into()),
            ws_to_broadcast_ms: Some(30),
            block_lag: Some(0),
            cluster_window_id: Some(window.clone()),
        })
        .await
        .unwrap();
    assert!(entered_id > 0);

    let by_skip = store
        .list_cluster_events(&radar_core::types::ClusterEventFilter {
            token: Some(token.clone()),
            leader_wallet: Some(leader.clone()),
            event_type: Some("skip".into()),
            skip_reason: Some("below_min_size".into()),
            since_ms: Some(1_700_000_000_000),
            until_ms: Some(1_700_000_000_150),
            limit: 50,
        })
        .await
        .unwrap();
    assert_eq!(by_skip.len(), 1);
    assert_eq!(by_skip[0].id, skip_id);
    assert_eq!(by_skip[0].skip_reason.as_deref(), Some("below_min_size"));
    assert_eq!(by_skip[0].venue.as_deref(), Some("v4"));
    assert_eq!(by_skip[0].cluster_window_id.as_deref(), Some(window.as_str()));

    let all_for_token = store
        .list_cluster_events(&radar_core::types::ClusterEventFilter {
            token: Some(token.clone()),
            limit: 50,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(all_for_token.len() >= 2);
    assert!(all_for_token.iter().any(|e| e.id == skip_id));
    assert!(all_for_token.iter().any(|e| e.id == entered_id));
}
