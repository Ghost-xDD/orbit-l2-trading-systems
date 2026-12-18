use crate::detect::{
    classify_launch, classify_relay_intent, decode_lifi_dest, decode_relay_dest,
    decode_size_shooters, feed_match, is_helper_creator, is_never_arm,
    native_hopper_promotes_candidate, observe_helper_from_size, observe_hopper_relay_deposit,
    observe_leftover_hopper, observe_native_hopper, observe_smash, Candidate, DumpBurst,
    DumpTracker, FeedToAddrs, FeedWatch, LaunchClass, PointerState, RelayArm, RelayIntent,
};
use crate::feed::FeedTx;
use crate::runtime::RuntimeState;
use crate::types::{DetectSource, HopperSource, PointerRole, Venue};
use alloy::primitives::{Address, Bytes, B256, U256};
use chrono::Utc;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Arm {
        addr: Address,
        source: HopperSource,
    },
    Smash(Candidate),
    Launch(LaunchSignal),
    V2Watch {
        hopper: Address,
        tx_hash: B256,
    },
    Dump(DumpBurst),
    Add {
        shooter: Address,
        token: Address,
        timestamp: u64,
    },
    StealthPending,
    RelayLookup {
        hash: B256,
    },
    PromotePointer {
        role: PointerRole,
        addr: Address,
    },
    BundleConfirm {
        hopper: Address,
        wei: U256,
    },
    HelperCreate {
        tx_hash: B256,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSignal {
    pub hopper: Address,
    pub venue: Venue,
    pub tx: FeedTx,
    pub detect_source: DetectSource,
    pub observed_at: Instant,
}

#[derive(Debug, Clone, Copy)]
pub struct WatcherConfig {
    pub liquidity_launcher: Address,
    pub instant_strategy: Address,
    pub pons_v1_factory: Address,
    pub pons_v2_factory: Address,
    pub universal_router: Address,
    pub lifi_diamond: Address,
    pub permit2_proxy: Address,
    pub relay_depository: Address,
    pub f70d: Address,
    pub multicall3: Address,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            liquidity_launcher: "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
                .parse()
                .unwrap(),
            instant_strategy: "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
                .parse()
                .unwrap(),
            pons_v1_factory: crate::detect::pons_v1_factory(),
            pons_v2_factory: crate::detect::pons_v2_factory(),
            universal_router: "0x8876789976dEcBfCbBbe364623C63652db8C0904"
                .parse()
                .unwrap(),
            lifi_diamond: "0xb477751b76cf82d00a686a1232f5fcd772414af3"
                .parse()
                .unwrap(),
            permit2_proxy: "0x8eABB4E117fB70b346592e013855f6d825F50af1"
                .parse()
                .unwrap(),
            relay_depository: "0x4cd00e387622c35bddb9b4c962c136462338bc31"
                .parse()
                .unwrap(),
            f70d: "0xf70da97812cb96acdf810712aa562db8dfa3dbef"
                .parse()
                .unwrap(),
            multicall3: "0xca11bde05977b3631167028862be2a173976ca11"
                .parse()
                .unwrap(),
        }
    }
}

pub fn build_feed_filter(
    runtime: &RuntimeState,
    cfg: &WatcherConfig,
) -> Arc<dyn Fn(Address, Option<Address>) -> bool + Send + Sync> {
    let runtime = runtime.clone();
    let to_addrs = FeedToAddrs {
        launcher: cfg.liquidity_launcher,
        strategy: cfg.instant_strategy,
        multicall3: cfg.multicall3,
        pons_v1: cfg.pons_v1_factory,
        pons_v2: cfg.pons_v2_factory,
        lifi: cfg.lifi_diamond,
        relay: cfg.relay_depository,
    };
    Arc::new(move |from, to| {
        let snap = runtime.snapshot();
        let unix = Utc::now().timestamp();
        let watch = FeedWatch {
            treasury: snap.pointers.treasury,
            operator: snap.pointers.operator,
            helper: snap.pointers.helper,
            candidate: snap.pointers.candidate.as_ref().map(|c| c.addr),
            hoppers: snap.hot_set.watch_from(unix, snap.defaults.ttl_secs),
            shooters: snap.shooters.clone(),
        };
        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from,
            to,
            input: Bytes::new(),
            value: U256::ZERO,
            timestamp: None,
        };
        feed_match(&tx, &watch, &to_addrs)
    })
}

pub fn filter_rpc_txs(
    txs: impl IntoIterator<Item = FeedTx>,
    cfg: &WatcherConfig,
    runtime: &RuntimeState,
) -> Vec<FeedTx> {
    txs.into_iter()
        .filter(|tx| {
            let snap = runtime.snapshot();
            let unix = Utc::now().timestamp();
            classify_launch(
                tx,
                cfg.liquidity_launcher,
                cfg.instant_strategy,
                cfg.pons_v1_factory,
                cfg.pons_v2_factory,
            ) == LaunchClass::Instant
                && is_launch_from(
                    tx.from,
                    &snap.pointers,
                    &snap.hot_set,
                    unix,
                    snap.defaults.ttl_secs,
                )
        })
        .collect()
}

fn tx_unix(tx: &FeedTx) -> i64 {
    tx.timestamp
        .map(|t| t as i64)
        .unwrap_or_else(|| Utc::now().timestamp())
}

fn is_launch_from(
    from: Address,
    pointers: &PointerState,
    hot: &crate::detect::HotSet,
    unix: i64,
    ttl: u64,
) -> bool {
    hot.is_hot(from, unix, ttl)
        || from == pointers.treasury
        || from == pointers.operator
        || pointers.candidate.as_ref().is_some_and(|c| c.addr == from)
}

pub fn handle_feed_tx(
    tx: &FeedTx,
    runtime: &RuntimeState,
    dump: &mut DumpTracker,
    cfg: &WatcherConfig,
    detect_source: DetectSource,
) -> Vec<WatchEvent> {
    handle_feed_tx_observed(tx, runtime, dump, cfg, detect_source, Instant::now())
}

pub fn handle_feed_tx_observed(
    tx: &FeedTx,
    runtime: &RuntimeState,
    dump: &mut DumpTracker,
    cfg: &WatcherConfig,
    detect_source: DetectSource,
    observed_at: Instant,
) -> Vec<WatchEvent> {
    let mut events = Vec::new();
    let unix = tx_unix(tx);

    let snap = runtime.snapshot();
    if let Some(candidate) = observe_smash(tx, &snap.pointers) {
        runtime.note_pointer_smash(tx.from, unix);
        runtime.set_candidate(candidate.clone());
        events.push(WatchEvent::Smash(candidate));
    }

    let snap = runtime.snapshot();
    if let Some(hopper) = observe_native_hopper(tx, &snap.pointers) {
        runtime.note_pointer_hopper_fund(tx.from, unix);
        let promote = native_hopper_promotes_candidate(tx, &snap.pointers);
        runtime.arm_now(hopper, HopperSource::Native, unix);
        events.push(WatchEvent::Arm {
            addr: hopper,
            source: HopperSource::Native,
        });
        if promote {
            runtime.promote_pointer(PointerRole::Treasury, tx.from);
            events.push(WatchEvent::PromotePointer {
                role: PointerRole::Treasury,
                addr: tx.from,
            });
        }
    }

    let snap = runtime.snapshot();
    if let Some(hopper) = observe_leftover_hopper(
        tx,
        &snap.hot_set,
        &snap.pointers,
        unix,
        snap.defaults.ttl_secs,
    ) {
        runtime.arm_now(hopper, HopperSource::Leftover, unix);
        events.push(WatchEvent::Arm {
            addr: hopper,
            source: HopperSource::Leftover,
        });
    }

    let snap = runtime.snapshot();
    if let Some(to) = tx.to {
        if to == crate::config::ADD805_NEVER_ARM
            && tx.value >= crate::detect::leftover_min()
            && snap.hot_set.is_hot(tx.from, unix, snap.defaults.ttl_secs)
        {
            events.push(WatchEvent::BundleConfirm {
                hopper: tx.from,
                wei: tx.value,
            });
        }
    }

    let snap = runtime.snapshot();
    let from_is_treasury_or_operator =
        tx.from == snap.pointers.treasury || tx.from == snap.pointers.operator;
    if from_is_treasury_or_operator && tx.from != cfg.f70d {
        let lifi_to = tx.to == Some(cfg.lifi_diamond) || tx.to == Some(cfg.permit2_proxy);
        if lifi_to {
            if let Some(dest) =
                decode_lifi_dest(tx, &snap.pointers, cfg.lifi_diamond, cfg.permit2_proxy)
            {
                if !is_never_arm(dest) {
                    runtime.note_pointer_hopper_fund(tx.from, unix);
                    runtime.arm_now(dest, HopperSource::Lifi, unix);
                    events.push(WatchEvent::Arm {
                        addr: dest,
                        source: HopperSource::Lifi,
                    });
                }
            } else {
                events.push(WatchEvent::StealthPending);
            }
        }
        if tx.to == Some(cfg.relay_depository) {
            let _ = decode_relay_dest(tx, &snap.pointers, cfg.relay_depository);
            events.push(WatchEvent::StealthPending);
        }
    }

    let snap = runtime.snapshot();
    if let Some(hash) = observe_hopper_relay_deposit(
        tx,
        &snap.hot_set,
        unix,
        snap.defaults.ttl_secs,
        cfg.relay_depository,
    ) {
        events.push(WatchEvent::StealthPending);
        events.push(WatchEvent::RelayLookup { hash });
    }

    let snap = runtime.snapshot();
    if is_helper_creator(tx.from, &snap.pointers) && tx.to.is_none() {
        runtime.set_pending_helper_create(tx.tx_hash);
        events.push(WatchEvent::HelperCreate {
            tx_hash: tx.tx_hash,
        });
    }
    if let Some(helper) = observe_helper_from_size(tx, &snap.pointers) {
        events.push(apply_created_helper(runtime, helper));
    }
    let snap = runtime.snapshot();
    if let Some(targets) = decode_size_shooters(tx, snap.pointers.helper) {
        if let Some(helper) = snap.pointers.helper {
            runtime.note_pointer_ea5ef189(helper, unix);
        }
        if tx.from == snap.pointers.treasury
            || tx.from == snap.pointers.operator
            || snap.pointers.helper == Some(tx.from)
        {
            runtime.note_pointer_ea5ef189(tx.from, unix);
        }
        if !snap.open_tokens.is_empty() {
            for shooter in targets {
                for token in &snap.open_tokens {
                    dump.bind(shooter, *token, unix);
                }
                runtime.add_shooter(shooter);
            }
        }
    }

    let snap = runtime.snapshot();
    if tx.to == Some(cfg.universal_router) && dump.is_bound_shooter(tx.from, unix) {
        for token in dump.bound_tokens(tx.from, unix) {
            if !snap.open_tokens.contains(&token) {
                continue;
            }
            if let Some(burst) =
                dump.observe_ur(tx.tx_hash, tx.from, cfg.universal_router, unix, token)
            {
                runtime.block_dump(token);
                events.push(WatchEvent::Dump(burst));
                continue;
            }
            if dump.dumped_this_second(token, unix)
                || snap.added_tokens.contains(&token)
                || snap.dump_blocked.contains(&token)
            {
                continue;
            }
            events.push(WatchEvent::Add {
                shooter: tx.from,
                token,
                timestamp: unix as u64,
            });
        }
    }

    let snap = runtime.snapshot();
    let class = classify_launch(
        tx,
        cfg.liquidity_launcher,
        cfg.instant_strategy,
        cfg.pons_v1_factory,
        cfg.pons_v2_factory,
    );
    let from_ok = is_launch_from(
        tx.from,
        &snap.pointers,
        &snap.hot_set,
        unix,
        snap.defaults.ttl_secs,
    );

    match class {
        LaunchClass::PonsV2 if from_ok => {
            events.push(WatchEvent::V2Watch {
                hopper: tx.from,
                tx_hash: tx.tx_hash,
            });
        }
        LaunchClass::Instant if from_ok => {
            events.push(WatchEvent::Launch(LaunchSignal {
                hopper: tx.from,
                venue: Venue::Instant,
                tx: tx.clone(),
                detect_source,
                observed_at,
            }));
        }
        LaunchClass::PonsV1 if from_ok => {
            events.push(WatchEvent::Launch(LaunchSignal {
                hopper: tx.from,
                venue: Venue::PonsV1,
                tx: tx.clone(),
                detect_source,
                observed_at,
            }));
        }
        _ => {}
    }

    events
}

pub fn apply_relay_arms(runtime: &RuntimeState, arms: &[RelayArm], unix: i64) -> Vec<WatchEvent> {
    let mut events = Vec::new();
    for arm in arms {
        let (addr, shuttle) = match *arm {
            RelayArm::Hopper(addr) => (addr, false),
            RelayArm::Shuttle(addr) => (addr, true),
        };
        if is_never_arm(addr) {
            continue;
        }
        runtime.arm_now(addr, HopperSource::Relay, unix);
        if shuttle {
            runtime.note_relay_shuttle(addr);
        }
        events.push(WatchEvent::Arm {
            addr,
            source: HopperSource::Relay,
        });
    }
    events
}

pub fn apply_created_helper(runtime: &RuntimeState, created: Address) -> WatchEvent {
    runtime.promote_pointer(PointerRole::Helper, created);
    runtime.force_drop_hopper(created);
    WatchEvent::PromotePointer {
        role: PointerRole::Helper,
        addr: created,
    }
}

pub fn apply_relay_intents(
    runtime: &RuntimeState,
    intents: &[RelayIntent],
    unix: i64,
) -> Vec<WatchEvent> {
    let arms: Vec<RelayArm> = intents.iter().filter_map(classify_relay_intent).collect();
    apply_relay_arms(runtime, &arms, unix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::{parse_relay_requests, relay_dests_for_user};
    use alloy::primitives::{Address, Bytes, U256};

    const TS: u64 = 1_700_000_000;
    const INSTANT_WEI: u128 = 132_300_447_144_484_263;
    const HOPPER_WEI: u128 = 778_000_000_000_000_000;
    const LEFTOVER_WEI: u128 = 1_194_351_475_141_750_687;
    const SMASH_WEI: u128 = 34_444_900_000_000_000_000;

    fn seed_pointers() -> PointerState {
        PointerState {
            treasury: "0xc715f67de7644ef7BA77e9255F1dE86D7DAAB65D"
                .parse()
                .unwrap(),
            operator: "0x62A89722B96991a8cE3cF98d877aBbCcc24208E7"
                .parse()
                .unwrap(),
            helper: Some(
                "0xAC166bAf1c8b6370bcfC236778F5796B72cb7968"
                    .parse()
                    .unwrap(),
            ),
            candidate: None,
        }
    }

    fn native(from: Address, to: Address, value: U256, n: u8) -> FeedTx {
        FeedTx {
            tx_hash: B256::from([n; 32]),
            from,
            to: Some(to),
            input: Bytes::new(),
            value,
            timestamp: Some(TS),
        }
    }

    fn instant(from: Address, launcher: Address, n: u8) -> FeedTx {
        FeedTx {
            tx_hash: B256::from([n; 32]),
            from,
            to: Some(launcher),
            input: Bytes::from(vec![0; 4]),
            value: U256::from(INSTANT_WEI),
            timestamp: Some(TS),
        }
    }

    fn handle(tx: &FeedTx, runtime: &RuntimeState) -> Vec<WatchEvent> {
        let mut dump = DumpTracker::new(3);
        handle_feed_tx(
            tx,
            runtime,
            &mut dump,
            &WatcherConfig::default(),
            DetectSource::Feed,
        )
    }

    #[tokio::test]
    async fn unarmed_instant_is_not_a_launch() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let stranger = Address::from([0xab; 20]);
        let events = handle(
            &instant(stranger, WatcherConfig::default().liquidity_launcher, 1),
            &runtime,
        );
        assert!(events.is_empty());
    }

    #[tokio::test]
    async fn native_arm_then_instant_emits_launch() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let hopper = Address::from([0x40; 20]);
        let cfg = WatcherConfig::default();

        let arm_events = handle(
            &native(p.operator, hopper, U256::from(HOPPER_WEI), 1),
            &runtime,
        );
        assert!(arm_events.iter().any(|e| matches!(
            e,
            WatchEvent::Arm {
                addr,
                source: HopperSource::Native
            } if *addr == hopper
        )));
        assert!(!arm_events
            .iter()
            .any(|e| matches!(e, WatchEvent::Launch(_))));

        let launch_events = handle(&instant(hopper, cfg.liquidity_launcher, 2), &runtime);
        assert!(launch_events.iter().any(|e| matches!(
            e,
            WatchEvent::Launch(sig) if sig.hopper == hopper && sig.venue == Venue::Instant
        )));
    }

    #[tokio::test]
    async fn leftover_arm_then_instant_emits_launch() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let e220: Address = "0xe2201b8bcc7d4888b01a5df3f2583a9f41641577"
            .parse()
            .unwrap();
        let c92f: Address = "0xc92ffaa59cd5a8a7e896c827bcb38e6c58acdbf3"
            .parse()
            .unwrap();
        runtime.arm_now(e220, HopperSource::Relay, TS as i64);
        let cfg = WatcherConfig::default();

        let leftover = handle(&native(e220, c92f, U256::from(LEFTOVER_WEI), 1), &runtime);
        assert!(leftover.iter().any(|e| matches!(
            e,
            WatchEvent::Arm {
                addr,
                source: HopperSource::Leftover
            } if *addr == c92f
        )));

        let launch = handle(&instant(c92f, cfg.liquidity_launcher, 2), &runtime);
        assert!(launch.iter().any(|e| matches!(
            e,
            WatchEvent::Launch(sig) if sig.hopper == c92f && sig.venue == Venue::Instant
        )));
    }

    #[tokio::test]
    async fn empty_helper_does_not_block_instant() {
        let mut p = seed_pointers();
        p.helper = None;
        let runtime = RuntimeState::with_pointers(p.clone());
        let hopper = Address::from([0x40; 20]);
        let cfg = WatcherConfig::default();
        handle(
            &native(p.operator, hopper, U256::from(HOPPER_WEI), 1),
            &runtime,
        );
        let events = handle(&instant(hopper, cfg.liquidity_launcher, 2), &runtime);
        assert!(events.iter().any(|e| matches!(e, WatchEvent::Launch(_))));
    }

    #[tokio::test]
    async fn smash_candidate_0_778_out_arms_hopper_and_promotes_treasury() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let fresh = Address::from([0x11; 20]);
        let hopper = Address::from([0x40; 20]);

        let smash = handle(
            &native(p.operator, fresh, U256::from(SMASH_WEI), 1),
            &runtime,
        );
        assert!(smash
            .iter()
            .any(|e| matches!(e, WatchEvent::Smash(c) if c.addr == fresh)));
        assert_eq!(
            runtime.snapshot().pointers.candidate.as_ref().unwrap().addr,
            fresh
        );

        let fund = handle(&native(fresh, hopper, U256::from(HOPPER_WEI), 2), &runtime);
        assert!(fund.iter().any(|e| matches!(
            e,
            WatchEvent::Arm {
                addr,
                source: HopperSource::Native
            } if *addr == hopper
        )));
        assert!(fund.iter().any(|e| matches!(
            e,
            WatchEvent::PromotePointer {
                role: PointerRole::Treasury,
                addr
            } if *addr == fresh
        )));
        assert_eq!(runtime.snapshot().pointers.treasury, fresh);
        assert!(runtime.snapshot().pointers.candidate.is_none());
    }

    #[tokio::test]
    async fn candidate_smash_replaces_candidate_then_hopper_promotes_treasury() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let mid = Address::from([0x51; 20]);
        let next = Address::from([0x03; 20]);
        let hopper = Address::from([0x40; 20]);

        handle(&native(p.operator, mid, U256::from(SMASH_WEI), 1), &runtime);
        assert_eq!(
            runtime.snapshot().pointers.candidate.as_ref().unwrap().addr,
            mid
        );

        handle(&native(mid, next, U256::from(SMASH_WEI), 2), &runtime);
        assert_eq!(
            runtime.snapshot().pointers.candidate.as_ref().unwrap().addr,
            next
        );
        assert_ne!(runtime.snapshot().pointers.operator, next);

        let fund = handle(
            &native(next, hopper, crate::detect::eth_wei(1.763), 3),
            &runtime,
        );
        assert!(fund.iter().any(|e| matches!(
            e,
            WatchEvent::Arm { addr, source: HopperSource::Native } if *addr == hopper
        )));
        assert!(fund.iter().any(|e| matches!(
            e,
            WatchEvent::PromotePointer { role: PointerRole::Treasury, addr } if *addr == next
        )));
        assert_eq!(runtime.snapshot().pointers.treasury, next);
        assert!(runtime.snapshot().pointers.candidate.is_none());
    }

    #[tokio::test]
    async fn treasury_create_sets_pending_helper() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let mut create = native(p.treasury, Address::ZERO, U256::ZERO, 9);
        create.to = None;
        let events = handle(&create, &runtime);
        assert_eq!(
            runtime.snapshot().pending_helper_create,
            Some(create.tx_hash)
        );
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::HelperCreate { tx_hash } if *tx_hash == create.tx_hash
        )));
        assert_eq!(runtime.snapshot().pointers.helper, p.helper);
    }

    #[tokio::test]
    async fn treasury_ea5ef189_promotes_new_helper_and_drops_hopper() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let created = Address::from([0x0f; 20]);
        handle(
            &native(p.treasury, created, crate::detect::eth_wei(1.0), 1),
            &runtime,
        );
        assert!(runtime
            .snapshot()
            .hot_set
            .is_hot(created, TS as i64, 12 * 3600));

        let events = handle(
            &size_tx(created, p.treasury, Address::from([0xfa; 20]), 2),
            &runtime,
        );
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::PromotePointer { role: PointerRole::Helper, addr } if *addr == created
        )));
        assert_eq!(runtime.snapshot().pointers.helper, Some(created));
        assert!(!runtime
            .snapshot()
            .hot_set
            .is_hot(created, TS as i64, 12 * 3600));
    }

    #[tokio::test]
    async fn apply_created_helper_promotes_and_drops() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let created = Address::from([0x0f; 20]);
        handle(
            &native(p.treasury, created, crate::detect::eth_wei(1.0), 1),
            &runtime,
        );
        let event = apply_created_helper(&runtime, created);
        assert!(matches!(
            event,
            WatchEvent::PromotePointer { role: PointerRole::Helper, addr } if addr == created
        ));
        assert_eq!(runtime.snapshot().pointers.helper, Some(created));
        assert!(!runtime
            .snapshot()
            .hot_set
            .is_hot(created, TS as i64, 12 * 3600));
    }

    #[tokio::test]
    async fn candidate_create_sets_pending_helper() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let cand = Address::from([0x7b; 20]);
        handle(
            &native(p.operator, cand, U256::from(SMASH_WEI), 1),
            &runtime,
        );
        let mut create = native(cand, Address::ZERO, U256::ZERO, 2);
        create.to = None;
        handle(&create, &runtime);
        assert_eq!(
            runtime.snapshot().pending_helper_create,
            Some(create.tx_hash)
        );
        assert_eq!(runtime.snapshot().pointers.operator, p.operator);
        assert_eq!(runtime.snapshot().pointers.helper, p.helper);
    }

    #[tokio::test]
    async fn operator_self_instant_is_a_launch() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let cfg = WatcherConfig::default();
        let events = handle(&instant(p.operator, cfg.liquidity_launcher, 1), &runtime);
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::Launch(sig) if sig.hopper == p.operator && sig.venue == Venue::Instant
        )));
    }

    #[tokio::test]
    async fn smash_candidate_instant_is_a_launch() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let fresh = Address::from([0xde; 20]);
        let cfg = WatcherConfig::default();
        handle(
            &native(p.operator, fresh, U256::from(SMASH_WEI), 1),
            &runtime,
        );
        let events = handle(&instant(fresh, cfg.liquidity_launcher, 2), &runtime);
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::Launch(sig) if sig.hopper == fresh
        )));
    }

    #[tokio::test]
    async fn leftover_then_instant_same_session_sees_arm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let hopper = Address::from([0xe2; 20]);
        let next = Address::from([0xc9; 20]);
        let p = seed_pointers();
        handle(
            &native(p.operator, hopper, U256::from(HOPPER_WEI), 1),
            &runtime,
        );
        handle(&native(hopper, next, U256::from(LEFTOVER_WEI), 2), &runtime);
        let cfg = WatcherConfig::default();
        let events = handle(&instant(next, cfg.liquidity_launcher, 3), &runtime);
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::Launch(sig) if sig.hopper == next
        )));
    }

    #[tokio::test]
    async fn hoodie_2_293_leftover_then_instant_emits_launch() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let hop_a = Address::from([0x24; 20]);
        let hop_b = Address::from([0x53; 20]);
        let cfg = WatcherConfig::default();
        let fund = crate::detect::eth_wei(2.293);

        let arm_a = handle(&native(p.operator, hop_a, fund, 1), &runtime);
        assert!(arm_a.iter().any(|e| matches!(
            e,
            WatchEvent::Arm { addr, source: HopperSource::Native } if *addr == hop_a
        )));

        let arm_b = handle(&native(hop_a, hop_b, fund, 2), &runtime);
        assert!(arm_b.iter().any(|e| matches!(
            e,
            WatchEvent::Arm { addr, source: HopperSource::Leftover } if *addr == hop_b
        )));

        let launch = handle(&instant(hop_b, cfg.liquidity_launcher, 3), &runtime);
        assert!(launch.iter().any(|e| matches!(
            e,
            WatchEvent::Launch(sig) if sig.hopper == hop_b && sig.venue == Venue::Instant
        )));
    }

    #[tokio::test]
    async fn armed_hopper_one_eth_to_add805_does_not_arm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let hopper = Address::from([0x53; 20]);
        let add805: Address = "0xadd805893787ce0e7d8dd40177b01e0418871e4d"
            .parse()
            .unwrap();
        handle(
            &native(p.operator, hopper, crate::detect::eth_wei(2.293), 1),
            &runtime,
        );
        let events = handle(
            &native(hopper, add805, crate::detect::eth_wei(1.0), 2),
            &runtime,
        );
        assert!(!events.iter().any(|e| matches!(
            e,
            WatchEvent::Arm { addr, .. } if *addr == add805
        )));
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Launch(_))));
    }

    #[tokio::test]
    async fn armed_hopper_pay_add805_emits_bundle_confirm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let hopper = Address::from([0x53; 20]);
        let add805 = crate::config::ADD805_NEVER_ARM;
        handle(
            &native(p.operator, hopper, crate::detect::eth_wei(2.293), 1),
            &runtime,
        );
        let events = handle(
            &native(hopper, add805, crate::detect::eth_wei(1.0), 2),
            &runtime,
        );
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::BundleConfirm { hopper: h, wei } if *h == hopper && *wei == crate::detect::eth_wei(1.0)
        )));
        assert!(!events.iter().any(|e| matches!(
            e,
            WatchEvent::Arm { addr, .. } if *addr == add805
        )));
    }

    #[tokio::test]
    async fn unarmed_sender_pay_add805_does_not_emit_bundle_confirm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let stranger = Address::from([0xab; 20]);
        let add805 = crate::config::ADD805_NEVER_ARM;
        let events = handle(
            &native(stranger, add805, crate::detect::eth_wei(1.0), 1),
            &runtime,
        );
        assert!(!events
            .iter()
            .any(|e| matches!(e, WatchEvent::BundleConfirm { .. })));
    }

    fn encode_one_target(target: Address, amount: U256) -> Vec<u8> {
        let mut tail = vec![0u8; 32 * 6];
        tail[31] = 0x40;
        tail[63] = 0x80;
        tail[95] = 0x01;
        tail[108..128].copy_from_slice(target.as_slice());
        tail[159] = 0x01;
        amount
            .to_be_bytes::<32>()
            .iter()
            .enumerate()
            .for_each(|(i, b)| tail[160 + i] = *b);
        tail
    }

    fn size_tx(helper: Address, from: Address, target: Address, n: u8) -> FeedTx {
        let mut input = crate::detect::SIZE_SHOOTERS.to_vec();
        input.extend(encode_one_target(target, U256::from(1u8)));
        FeedTx {
            tx_hash: B256::from([n; 32]),
            from,
            to: Some(helper),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp: Some(TS),
        }
    }

    fn ur_tx(from: Address, ur: Address, n: u8) -> FeedTx {
        FeedTx {
            tx_hash: B256::from([n; 32]),
            from,
            to: Some(ur),
            input: Bytes::from(vec![0x35, 0x87, 0x91, 0xbd]),
            value: U256::ZERO,
            timestamp: Some(TS),
        }
    }

    #[tokio::test]
    async fn hopper_self_execute_does_not_add() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let hopper = Address::from([0x40; 20]);
        let token = Address::from([0xaa; 20]);
        runtime.set_open_token(token);
        handle(
            &native(p.operator, hopper, U256::from(HOPPER_WEI), 1),
            &runtime,
        );
        let cfg = WatcherConfig::default();
        let mut dump = DumpTracker::new(3);
        let events = handle_feed_tx(
            &ur_tx(hopper, cfg.universal_router, 2),
            &runtime,
            &mut dump,
            &cfg,
            DetectSource::Feed,
        );
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Add { .. })));
    }

    #[tokio::test]
    async fn add_only_while_open_and_only_once() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let token = Address::from([0xaa; 20]);
        let shooter = Address::from([0xfa; 20]);
        runtime.set_open_token(token);
        let cfg = WatcherConfig::default();
        let mut dump = DumpTracker::new(3);
        handle_feed_tx(
            &size_tx(p.helper.unwrap(), p.operator, shooter, 1),
            &runtime,
            &mut dump,
            &cfg,
            DetectSource::Feed,
        );
        let first = handle_feed_tx(
            &ur_tx(shooter, cfg.universal_router, 2),
            &runtime,
            &mut dump,
            &cfg,
            DetectSource::Feed,
        );
        assert!(first.iter().any(|e| matches!(
            e,
            WatchEvent::Add { shooter: s, token: t, .. } if *s == shooter && *t == token
        )));
        runtime.mark_added(token);
        let second = handle_feed_tx(
            &ur_tx(shooter, cfg.universal_router, 3),
            &runtime,
            &mut dump,
            &cfg,
            DetectSource::Feed,
        );
        assert!(!second.iter().any(|e| matches!(e, WatchEvent::Add { .. })));
    }

    #[tokio::test]
    async fn dump_same_second_suppresses_add_on_completing_tx() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let token = Address::from([0xaa; 20]);
        runtime.set_open_token(token);
        let cfg = WatcherConfig::default();
        let mut dump = DumpTracker::new(3);
        let mut all = Vec::new();
        for i in 1..=3u8 {
            let shooter = Address::from([i; 20]);
            handle_feed_tx(
                &size_tx(p.helper.unwrap(), p.operator, shooter, i),
                &runtime,
                &mut dump,
                &cfg,
                DetectSource::Feed,
            );
            all.extend(handle_feed_tx(
                &ur_tx(shooter, cfg.universal_router, i + 10),
                &runtime,
                &mut dump,
                &cfg,
                DetectSource::Feed,
            ));
        }
        assert!(all.iter().any(|e| matches!(e, WatchEvent::Dump(_))));
        let dump_idx = all
            .iter()
            .position(|e| matches!(e, WatchEvent::Dump(_)))
            .unwrap();
        assert!(!matches!(all.get(dump_idx), Some(WatchEvent::Add { .. })));
        assert!(!all[dump_idx..]
            .iter()
            .any(|e| matches!(e, WatchEvent::Add { .. })));
    }

    fn bridge_tx(from: Address, to: Address, input: Vec<u8>, n: u8) -> FeedTx {
        FeedTx {
            tx_hash: B256::from([n; 32]),
            from,
            to: Some(to),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp: Some(TS),
        }
    }

    #[tokio::test]
    async fn operator_to_lifi_without_decoded_dest_is_stealth_pending_not_arm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let cfg = WatcherConfig::default();
        let events = handle(
            &bridge_tx(p.operator, cfg.lifi_diamond, vec![0u8; 4], 1),
            &runtime,
        );
        assert!(events
            .iter()
            .any(|e| matches!(e, WatchEvent::StealthPending)));
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Arm { .. })));
    }

    #[tokio::test]
    async fn operator_to_relay_without_decoded_dest_is_stealth_pending_not_arm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let cfg = WatcherConfig::default();
        let events = handle(
            &bridge_tx(p.operator, cfg.relay_depository, vec![0u8; 4], 1),
            &runtime,
        );
        assert!(events
            .iter()
            .any(|e| matches!(e, WatchEvent::StealthPending)));
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Arm { .. })));
        assert!(!events
            .iter()
            .any(|e| matches!(e, WatchEvent::RelayLookup { .. })));
    }

    #[tokio::test]
    async fn operator_permit2proxy_bridge_data_arms_6ab5() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let p = seed_pointers();
        let cfg = WatcherConfig::default();
        let dest: Address = "0x6ab5eF2efCf63fd9C7DE014BC21612300E46A4Ee"
            .parse()
            .unwrap();
        let input = crate::detect::encode_test_lifi_permit2(dest);
        let events = handle(
            &FeedTx {
                tx_hash: B256::from([9; 32]),
                from: p.operator,
                to: Some(cfg.permit2_proxy),
                input,
                value: U256::ZERO,
                timestamp: Some(TS),
            },
            &runtime,
        );
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::Arm {
                addr,
                source: HopperSource::Lifi
            } if *addr == dest
        )));
        assert!(runtime
            .snapshot()
            .hot_set
            .is_hot(dest, TS as i64, 12 * 3600));
    }

    #[tokio::test]
    async fn hopper_deposit_native_emits_relay_lookup_not_arm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let hopper: Address = "0x6ab5eF2efCf63fd9C7DE014BC21612300E46A4Ee"
            .parse()
            .unwrap();
        runtime.arm_now(hopper, HopperSource::Lifi, TS as i64);
        let cfg = WatcherConfig::default();
        let hash = B256::from([0x35; 32]);
        let events = handle(
            &FeedTx {
                tx_hash: hash,
                from: hopper,
                to: Some(cfg.relay_depository),
                input: Bytes::new(),
                value: U256::from(1_058_917_265_712_767_046u128),
                timestamp: Some(TS),
            },
            &runtime,
        );
        assert!(events
            .iter()
            .any(|e| matches!(e, WatchEvent::RelayLookup { hash: h } if *h == hash)));
        assert!(events
            .iter()
            .any(|e| matches!(e, WatchEvent::StealthPending)));
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Arm { .. })));
        assert_eq!(
            runtime.snapshot().pointers.treasury,
            seed_pointers().treasury
        );
        assert_eq!(
            runtime.snapshot().pointers.operator,
            seed_pointers().operator
        );
    }

    #[tokio::test]
    async fn apply_shuttle_then_user_poll_arms_a037() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let testdata = |name: &str| {
            let path = format!("{}/tests/testdata/{}", env!("CARGO_MANIFEST_DIR"), name);
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
        };
        let leftover = parse_relay_requests(&testdata("relay_6ab5_leftover.json"));
        let events = apply_relay_intents(&runtime, &leftover, TS as i64);
        let b817: Address = "0xb8174010b74f2f4718fA1F9a3142Ecb56909678F"
            .parse()
            .unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::Arm {
                addr,
                source: HopperSource::Relay
            } if *addr == b817
        )));
        assert!(runtime.snapshot().relay_shuttles.contains(&b817));
        assert_eq!(
            runtime.snapshot().pointers.operator,
            seed_pointers().operator
        );

        let user = parse_relay_requests(&testdata("relay_b817_user.json"));
        let dests = relay_dests_for_user(&user, b817);
        let events = apply_relay_arms(&runtime, &dests, TS as i64);
        let a037: Address = "0xA037940eFC400cf39D4290CB7EA3f9eC504b7cEF"
            .parse()
            .unwrap();
        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::Arm {
                addr,
                source: HopperSource::Relay
            } if *addr == a037
        )));
        assert!(runtime
            .snapshot()
            .hot_set
            .is_hot(a037, TS as i64, 12 * 3600));
        assert_eq!(
            runtime.snapshot().pointers.treasury,
            seed_pointers().treasury
        );
        assert_eq!(
            runtime.snapshot().pointers.operator,
            seed_pointers().operator
        );
    }

    #[tokio::test]
    async fn f70d_to_lifi_does_not_stealth_pending_or_arm() {
        let runtime = RuntimeState::with_pointers(seed_pointers());
        let cfg = WatcherConfig::default();
        let events = handle(
            &bridge_tx(cfg.f70d, cfg.lifi_diamond, vec![0u8; 4], 1),
            &runtime,
        );
        assert!(!events
            .iter()
            .any(|e| matches!(e, WatchEvent::StealthPending)));
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Arm { .. })));
    }
}
