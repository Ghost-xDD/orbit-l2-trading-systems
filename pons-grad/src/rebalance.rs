use alloy::primitives::{Address, B256, U256};

use crate::config::Config;
use crate::runtime::RuntimeState;
use crate::store::Store;
use crate::wallet::{GAS_FLOOR_WEI, WalletPool};
use std::future::Future;
use std::sync::Arc;

pub type RebalanceGate = Arc<tokio::sync::Mutex<()>>;

pub struct RebalanceCtx {
    pub pool: Arc<WalletPool>,
    pub store: Store,
    pub runtime: RuntimeState,
    pub cfg: Arc<Config>,
    pub gate: RebalanceGate,
}

pub struct RebalanceOutcome {
    pub from: Address,
    pub to: Address,
    pub amount_wei: U256,
    pub tx_hash: B256,
}

pub async fn try_rebalance<S, Fut>(
    ctx: &RebalanceCtx,
    send: S,
) -> Result<Option<RebalanceOutcome>, anyhow::Error>
where
    S: FnOnce(Address, Address, U256, tokio::sync::OwnedMutexGuard<()>) -> Fut,
    Fut: Future<Output = Result<B256, crate::exec::ExecError>>,
{
    let Ok(_gate) = ctx.gate.try_lock() else {
        return Ok(None);
    };

    ctx.pool.refresh_balances().await;

    let size = ctx.runtime.snapshot().size_eth;
    let Some(trigger) = trigger_wei(size) else {
        return Ok(None);
    };

    for slot in &ctx.pool.slots {
        if let Some(b) = ctx.pool.balance_wei(slot.wallet.address) {
            if b >= trigger {
                ctx.store
                    .mark_wallet_seeded(slot.wallet.address)
                    .await?;
            }
        }
    }

    if ctx.runtime.snapshot().killed {
        return Ok(None);
    }

    let wallet_rows = ctx.store.list_wallets().await?;
    let seeded_by_address: std::collections::HashMap<Address, bool> = wallet_rows
        .iter()
        .map(|row| (row.address, row.seeded))
        .collect();

    let mut snaps = Vec::new();
    for slot in &ctx.pool.slots {
        let Some(balance) = ctx.pool.balance_wei(slot.wallet.address) else {
            continue;
        };
        let seeded = seeded_by_address
            .get(&slot.wallet.address)
            .copied()
            .unwrap_or(false);
        snaps.push(SlotSnap {
            address: slot.wallet.address,
            enabled: slot.enabled.load(std::sync::atomic::Ordering::Relaxed),
            seeded,
            balance,
            nonce_stuck: slot.nonce.stuck().is_some(),
        });
    }

    let plan = plan_tick(&snaps, size);
    let RebalancePlan::Sweep {
        dest,
        amount_wei,
        donors_richest_first,
    } = plan
    else {
        if matches!(plan, RebalancePlan::None("no-donor")) {
            maybe_record_no_donor(&ctx.runtime);
        }
        return Ok(None);
    };

    let mut donor_guard = None;
    let mut donor_address = None;
    for address in donors_richest_first {
        let Some(slot) = ctx
            .pool
            .slots
            .iter()
            .find(|slot| slot.wallet.address == address)
        else {
            continue;
        };
        if slot.nonce.stuck().is_some() {
            continue;
        }
        if let Some(guard) = slot.send_lock.try_lock_owned() {
            donor_guard = Some(guard);
            donor_address = Some(address);
            break;
        }
    }

    let (donor, guard) = match (donor_address, donor_guard) {
        (Some(donor), Some(guard)) => (donor, guard),
        _ => {
            maybe_record_no_donor(&ctx.runtime);
            return Ok(None);
        }
    };

    let tx_hash = match send(donor, dest, amount_wei, guard).await {
        Ok(hash) => hash,
        Err(err) => {
            tracing::warn!(role = "send", method = "eth_sendRawTransaction", %donor, %dest, "rebalance send failed");
            return Err(err.into());
        }
    };

    ctx.pool.apply_cached_native_transfer(donor, dest, amount_wei);
    ctx.pool.refresh_slot(donor).await;
    ctx.pool.refresh_slot(dest).await;

    let amount_eth = amount_wei.to::<u128>() as f64 / 1e18;
    ctx.runtime
        .record_skip(&format!("rebalance {donor} -> {dest} {amount_eth} {tx_hash}"));

    Ok(Some(RebalanceOutcome {
        from: donor,
        to: dest,
        amount_wei,
        tx_hash,
    }))
}

fn maybe_record_no_donor(runtime: &RuntimeState) {
    if runtime.snapshot().skip_tape.first().map(String::as_str) != Some("rebalance-no-donor") {
        runtime.record_skip("rebalance-no-donor");
    }
}

pub fn rebalance_ctx(
    pool: Arc<WalletPool>,
    store: Store,
    runtime: RuntimeState,
    cfg: Arc<Config>,
    gate: RebalanceGate,
) -> RebalanceCtx {
    RebalanceCtx {
        pool,
        store,
        runtime,
        cfg,
        gate,
    }
}

pub fn spawn_try_rebalance_live(ctx: RebalanceCtx) {
    tokio::spawn(async move {
        if let Err(_err) = try_rebalance_live(&ctx).await {
            tracing::warn!("rebalance failed");
        }
    });
}

pub async fn try_rebalance_live(ctx: &RebalanceCtx) -> anyhow::Result<Option<RebalanceOutcome>> {
    let cfg = Arc::clone(&ctx.cfg);
    let runtime = ctx.runtime.clone();
    let pool = Arc::clone(&ctx.pool);
    try_rebalance(ctx, move |from, to, amount_wei, held| {
        let slot = pool
            .slots
            .iter()
            .find(|s| s.wallet.address == from)
            .expect("donor in pool")
            .clone();
        let cfg = Arc::clone(&cfg);
        let runtime = runtime.clone();
        async move {
            crate::exec::transfer_native_eth(
                cfg.as_ref(),
                &slot.wallet,
                slot.nonce.as_ref(),
                &slot.send_lock,
                Some(held),
                &runtime,
                to,
                amount_wei,
                runtime.snapshot().gas_gwei,
            )
            .await
        }
    })
    .await
}

pub fn trigger_wei(size_eth: f64) -> Option<U256> {
    if !size_eth.is_finite() || size_eth <= 0.0 {
        return None;
    }
    let size_wei = (size_eth * 1e18).round() as u128;
    Some(U256::from(size_wei + GAS_FLOOR_WEI))
}

pub fn fill_to_wei(size_eth: f64) -> Option<U256> {
    trigger_wei(size_eth).map(|trigger| trigger * U256::from(2u64))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSnap {
    pub address: Address,
    pub enabled: bool,
    pub seeded: bool,
    pub balance: U256,
    pub nonce_stuck: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebalancePlan {
    None(&'static str),
    Sweep {
        dest: Address,
        amount_wei: U256,
        donors_richest_first: Vec<Address>,
    },
}

pub fn plan_tick(slots: &[SlotSnap], size_eth: f64) -> RebalancePlan {
    if slots.len() < 2 {
        return RebalancePlan::None("n=1");
    }

    let Some(trigger) = trigger_wei(size_eth) else {
        return RebalancePlan::None("size-invalid");
    };
    let Some(fill_to) = fill_to_wei(size_eth) else {
        return RebalancePlan::None("size-invalid");
    };

    let dest = slots
        .iter()
        .filter(|slot| slot.enabled && slot.seeded && slot.balance < trigger)
        .min_by(|a, b| a.balance.cmp(&b.balance));
    let Some(dest) = dest else {
        return RebalancePlan::None("no-dest");
    };

    let amount = fill_to - dest.balance;
    if amount.is_zero() {
        return RebalancePlan::None("amount-zero");
    }

    let min_donor_balance = amount + trigger;
    let mut donors: Vec<&SlotSnap> = slots
        .iter()
        .filter(|slot| {
            slot.address != dest.address
                && slot.enabled
                && !slot.nonce_stuck
                && slot.balance >= min_donor_balance
        })
        .collect();
    if donors.is_empty() {
        return RebalancePlan::None("no-donor");
    }

    donors.sort_by(|a, b| b.balance.cmp(&a.balance));
    let donors_richest_first = donors.iter().map(|slot| slot.address).collect();

    RebalancePlan::Sweep {
        dest: dest.address,
        amount_wei: amount,
        donors_richest_first,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wallet::GAS_FLOOR_WEI;
    use alloy::primitives::{Address, U256};

    fn addr(n: u8) -> Address {
        Address::from([n; 20])
    }

    fn snap(n: u8, enabled: bool, seeded: bool, eth: f64, stuck: bool) -> SlotSnap {
        SlotSnap {
            address: addr(n),
            enabled,
            seeded,
            balance: U256::from(((eth * 1e18).round()) as u128),
            nonce_stuck: stuck,
        }
    }

    #[test]
    fn watermarks_follow_size_eth_not_pump_copy() {
        let t = trigger_wei(0.003).unwrap();
        let f = fill_to_wei(0.003).unwrap();
        assert_eq!(t, U256::from(3_000_000_000_000_000u128 + GAS_FLOOR_WEI));
        assert_eq!(f, t * U256::from(2u64));
        assert_eq!(t, U256::from(4_000_000_000_000_000u128));
        assert_eq!(f, U256::from(8_000_000_000_000_000u128));
        let t2 = trigger_wei(0.010).unwrap();
        assert_eq!(t2, U256::from(11_000_000_000_000_000u128));
        assert_eq!(fill_to_wei(0.010).unwrap(), U256::from(22_000_000_000_000_000u128));
        assert!(trigger_wei(0.0).is_none());
        assert!(trigger_wei(f64::NAN).is_none());
    }

    #[test]
    fn unseeded_zero_is_ignored() {
        let slots = [
            snap(1, true, true, 0.20, false),
            snap(2, true, false, 0.0, false),
        ];
        assert!(matches!(plan_tick(&slots, 0.003), RebalancePlan::None("no-dest")));
    }

    #[test]
    fn seeded_dry_plus_rich_donor_sends_fill_minus_dest() {
        let dest_eth = 0.001;
        let slots = [
            snap(1, true, true, 0.20, false),
            snap(2, true, true, dest_eth, false),
        ];
        let RebalancePlan::Sweep {
            dest,
            amount_wei,
            donors_richest_first,
        } = plan_tick(&slots, 0.003)
        else {
            panic!("expected sweep");
        };
        assert_eq!(dest, addr(2));
        let fill = fill_to_wei(0.003).unwrap();
        let dest_wei = U256::from(((dest_eth * 1e18).round()) as u128);
        assert_eq!(amount_wei, fill - dest_wei);
        assert_eq!(donors_richest_first, vec![addr(1)]);
    }

    #[test]
    fn donor_that_would_drop_below_trigger_is_skipped() {
        // dest 0.001 needs 0.007; donor 0.010 cannot keep trigger 0.004 after send
        let slots = [
            snap(1, true, true, 0.010, false),
            snap(2, true, true, 0.001, false),
        ];
        assert!(matches!(plan_tick(&slots, 0.003), RebalancePlan::None("no-donor")));
    }

    #[test]
    fn one_dest_per_tick_when_two_are_dry() {
        let slots = [
            snap(1, true, true, 0.40, false),
            snap(2, true, true, 0.001, false),
            snap(3, true, true, 0.002, false),
        ];
        let RebalancePlan::Sweep { dest, .. } = plan_tick(&slots, 0.003) else {
            panic!("expected sweep");
        };
        assert_eq!(dest, addr(2));
    }

    #[test]
    fn n1_is_noop() {
        let slots = [snap(1, true, true, 0.001, false)];
        assert!(matches!(plan_tick(&slots, 0.003), RebalancePlan::None("n=1")));
    }

    #[test]
    fn live_wrapper_uses_shared_transfer() {
        let src = include_str!("rebalance.rs");
        assert!(src.contains("transfer_native_eth"));
        assert!(src.contains("spawn_try_rebalance_live"));
    }

    #[tokio::test]
    async fn refresh_balances_skips_zero_swapper() {
        let pool = crate::wallet::WalletPool::from_test_slot(Address::ZERO);
        pool.set_test_swapper_wei(0, Some(U256::from(9u64)));
        pool.refresh_balances().await;
        assert_eq!(pool.slots[0].cached_swapper_wei(), Some(U256::from(9u64)));
    }

    #[test]
    fn try_rebalance_refreshes_swapper_next_to_pool_balances() {
        let wallet_prod = include_str!("wallet.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("wallet production");
        assert!(wallet_prod.contains("get_balance(slot.swapper)"));

        let rebalance_prod = include_str!("rebalance.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("rebalance production");
        assert!(rebalance_prod.contains("refresh_balances()"));
    }

    #[test]
    fn rebalance_logs_do_not_echo_rpc_errors() {
        let rebalance = include_str!("rebalance.rs");
        let prod = rebalance.split("#[cfg(test)]").next().expect("rebalance production");
        for line in prod.lines() {
            if line.contains("rebalance send failed") || line.contains("\"rebalance failed\"") {
                assert!(!line.contains("?err"), "must not log raw error: {line}");
                assert!(!line.contains("%err"), "must not log raw error: {line}");
                assert!(!line.contains("rpc_url"), "must not log rpc url: {line}");
            }
        }
        let main_src = include_str!("main.rs");
        for line in main_src.lines() {
            if line.contains("boot rebalance failed") || line.contains("rebalance ticker failed") {
                assert!(!line.contains("?err"), "must not log raw error: {line}");
                assert!(!line.contains("%err"), "must not log raw error: {line}");
                assert!(!line.contains("rpc_url"), "must not log rpc url: {line}");
            }
        }
    }

    #[test]
    fn disabled_and_stuck_cannot_donate() {
        let slots = [
            snap(1, false, true, 0.40, false),
            snap(2, true, true, 0.40, true),
            snap(3, true, true, 0.001, false),
        ];
        assert!(matches!(plan_tick(&slots, 0.003), RebalancePlan::None("no-donor")));
    }

    mod try_rebalance_tests {
        use super::*;
        use crate::rebalance::{try_rebalance, RebalanceCtx, RebalanceGate};
        use crate::runtime::RuntimeState;
        use crate::store::Store;
        use crate::wallet::WalletPool;
        use alloy::primitives::{Address, B256, U256};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        fn eth(whole: f64) -> U256 {
            U256::from(((whole * 1e18).round()) as u128)
        }

        async fn test_ctx(pool: Arc<WalletPool>) -> RebalanceCtx {
            let store = Store::open_temp().await.unwrap();
            let runtime = RuntimeState::new();
            runtime.set_size_eth(0.003);
            RebalanceCtx {
                pool,
                store,
                runtime,
                cfg: Arc::new(crate::config::test_rpc_cfg()),
                gate: Arc::new(tokio::sync::Mutex::new(())),
            }
        }

        async fn mark_seeded(store: &Store, pool: &WalletPool, indices: &[usize]) {
            for &index in indices {
                store
                    .mark_wallet_seeded(pool.slots[index].wallet.address)
                    .await
                    .unwrap();
            }
        }

        #[tokio::test]
        async fn try_rebalance_skips_when_donor_lock_held() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.40));
            pool.set_test_balance(1, eth(0.001));
            let ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[1]).await;

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);
            let _donor_lock = pool.slots[0].send_lock.try_lock_owned().unwrap();

            let result = try_rebalance(&ctx, move |_, _, _, _| {
                send_count2.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::ZERO) }
            })
            .await
            .unwrap();

            assert!(result.is_none());
            assert_eq!(send_count.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn try_rebalance_skips_stuck_donor() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.40));
            pool.set_test_balance(1, eth(0.001));
            pool.slots[0].nonce.mark_stuck(0, None, false);
            let ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[0, 1]).await;

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);

            let result = try_rebalance(&ctx, move |_, _, _, _| {
                send_count2.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::ZERO) }
            })
            .await
            .unwrap();

            assert!(result.is_none());
            assert_eq!(send_count.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn try_rebalance_skips_when_killed() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.40));
            pool.set_test_balance(1, eth(0.001));
            let ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[0, 1]).await;
            ctx.runtime.set_killed(true);

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);

            let result = try_rebalance(&ctx, move |_, _, _, _| {
                send_count2.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::ZERO) }
            })
            .await
            .unwrap();

            assert!(result.is_none());
            assert_eq!(send_count.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn try_rebalance_one_send_when_two_dry() {
            let pool = Arc::new(WalletPool::from_test_slots(3));
            pool.set_test_balance(0, eth(0.40));
            pool.set_test_balance(1, eth(0.001));
            pool.set_test_balance(2, eth(0.002));
            let ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[0, 1, 2]).await;

            let calls = Arc::new(Mutex::new(Vec::<(Address, Address, U256)>::new()));
            let calls2 = Arc::clone(&calls);

            let result = try_rebalance(&ctx, move |from, to, amount, _| {
                let calls2 = Arc::clone(&calls2);
                async move {
                    calls2.lock().unwrap().push((from, to, amount));
                    Ok(B256::from([0xab; 32]))
                }
            })
            .await
            .unwrap();

            let recorded = calls.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].0, pool.slots[0].wallet.address);
            assert_eq!(recorded[0].1, pool.slots[1].wallet.address);
            let fill = fill_to_wei(0.003).unwrap();
            assert_eq!(recorded[0].2, fill - eth(0.001));

            let outcome = result.expect("expected sweep outcome");
            assert_eq!(outcome.from, pool.slots[0].wallet.address);
            assert_eq!(outcome.to, pool.slots[1].wallet.address);
            assert_eq!(outcome.amount_wei, fill - eth(0.001));
            assert_eq!(outcome.tx_hash, B256::from([0xab; 32]));
        }

        #[tokio::test]
        async fn try_rebalance_gate_busy_skips() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.40));
            pool.set_test_balance(1, eth(0.001));
            let mut ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[0, 1]).await;

            let gate = RebalanceGate::new(tokio::sync::Mutex::new(()));
            let _held = gate.lock().await;
            ctx.gate = Arc::clone(&gate);

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);

            let result = try_rebalance(&ctx, move |_, _, _, _| {
                send_count2.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::ZERO) }
            })
            .await
            .unwrap();

            assert!(result.is_none());
            assert_eq!(send_count.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn try_rebalance_marks_seeded_at_trigger() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.20));
            pool.set_test_balance(1, eth(0.001));
            let ctx = test_ctx(Arc::clone(&pool)).await;

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);

            let result = try_rebalance(&ctx, move |_, _, _, _| {
                send_count2.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::ZERO) }
            })
            .await
            .unwrap();

            assert!(result.is_none());
            assert_eq!(send_count.load(Ordering::SeqCst), 0);

            let rich = pool.slots[0].wallet.address;
            let rows = ctx.store.list_wallets().await.unwrap();
            let rich_row = rows.iter().find(|row| row.address == rich).unwrap();
            assert!(rich_row.seeded);
            let dry = pool.slots[1].wallet.address;
            let dry_seeded = rows
                .iter()
                .find(|row| row.address == dry)
                .map(|row| row.seeded)
                .unwrap_or(false);
            assert!(!dry_seeded);
        }

        #[tokio::test]
        async fn try_rebalance_no_donor_event_debounced() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.010));
            pool.set_test_balance(1, eth(0.001));
            let ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[0, 1]).await;

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);

            for _ in 0..2 {
                let send_count3 = Arc::clone(&send_count2);
                let result = try_rebalance(&ctx, move |_, _, _, _| {
                    send_count3.fetch_add(1, Ordering::SeqCst);
                    async { Ok(B256::ZERO) }
                })
                .await
                .unwrap();
                assert!(result.is_none());
            }

            assert_eq!(send_count.load(Ordering::SeqCst), 0);
            let tape = ctx.runtime.snapshot().skip_tape;
            let no_donor = tape
                .iter()
                .filter(|msg| msg.as_str() == "rebalance-no-donor")
                .count();
            assert_eq!(no_donor, 1);
        }

        #[tokio::test]
        async fn try_rebalance_optimistic_cache_after_send() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.40));
            pool.set_test_balance(1, eth(0.001));
            let ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[0, 1]).await;

            let donor = pool.slots[0].wallet.address;
            let dest = pool.slots[1].wallet.address;
            let donor_before = pool.balance_wei(donor).unwrap();
            let dest_before = pool.balance_wei(dest).unwrap();
            let fill = fill_to_wei(0.003).unwrap();
            let amount = fill - dest_before;

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);

            let result = try_rebalance(&ctx, move |_, _, _, _| {
                send_count2.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::from([0xef; 32])) }
            })
            .await
            .unwrap();

            assert!(result.is_some());
            assert_eq!(send_count.load(Ordering::SeqCst), 1);
            assert_eq!(pool.balance_wei(donor), Some(donor_before - amount));
            assert_eq!(pool.balance_wei(dest), Some(dest_before + amount));

            let send_count3 = Arc::new(AtomicUsize::new(0));
            let send_count4 = Arc::clone(&send_count3);
            let result2 = try_rebalance(&ctx, move |_, _, _, _| {
                send_count4.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::ZERO) }
            })
            .await
            .unwrap();

            assert!(result2.is_none());
            assert_eq!(send_count3.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn try_rebalance_does_not_lock_dest() {
            let pool = Arc::new(WalletPool::from_test_slots(2));
            pool.set_test_balance(0, eth(0.40));
            pool.set_test_balance(1, eth(0.001));
            let ctx = test_ctx(Arc::clone(&pool)).await;
            mark_seeded(&ctx.store, &pool, &[0, 1]).await;

            let _dest_lock = pool.slots[1].send_lock.try_lock_owned().unwrap();

            let send_count = Arc::new(AtomicUsize::new(0));
            let send_count2 = Arc::clone(&send_count);

            let result = try_rebalance(&ctx, move |_, _, _, _| {
                send_count2.fetch_add(1, Ordering::SeqCst);
                async { Ok(B256::from([0xcd; 32])) }
            })
            .await
            .unwrap();

            assert_eq!(send_count.load(Ordering::SeqCst), 1);
            assert!(result.is_some());
        }
    }
}
