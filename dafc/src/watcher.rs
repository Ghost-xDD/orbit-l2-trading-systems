use crate::detect::{
    arm_candidates_collect, arm_candidates_native_dist, classify_launch, decode_collect_native,
    decode_native_dist, feed_match, FadeBurst, FadeTracker, LaunchClass,
};
use crate::detect::{dafc_addr, pons_v1_factory, pons_v2_factory};
use crate::feed::FeedTx;
use crate::runtime::RuntimeState;
use crate::types::{DetectSource, HopperSource, Venue};
use alloy::primitives::{Address, B256};
use chrono::Utc;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Arm { addr: Address, reason: &'static str },
    Fade(FadeBurst),
    Launch(LaunchSignal),
    V2Watch { hopper: Address, tx_hash: B256 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSignal {
    pub hopper: Address,
    pub venue: Venue,
    pub tx: FeedTx,
    pub detect_source: DetectSource,
}

#[derive(Debug, Clone, Copy)]
pub struct WatcherConfig {
    pub dafc: Address,
    pub pons_v1_factory: Address,
    pub pons_v2_factory: Address,
    pub liquidity_launcher: Address,
    pub instant_strategy: Address,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            dafc: dafc_addr(),
            pons_v1_factory: pons_v1_factory(),
            pons_v2_factory: pons_v2_factory(),
            liquidity_launcher: "0x0000ffffbe8efe702c8703ae3477ff5de3d319c0"
                .parse()
                .unwrap(),
            instant_strategy: "0x23f8209572b4a1c2ad88a42749e830791fb027f1"
                .parse()
                .unwrap(),
        }
    }
}

pub fn build_feed_filter(
    runtime: &RuntimeState,
    dafc: Address,
    v1: Address,
    v2: Address,
) -> Arc<dyn Fn(Address, Option<Address>) -> bool + Send + Sync> {
    let runtime = runtime.clone();
    Arc::new(move |from, to| {
        let hot = &runtime.snapshot().hot;
        to == Some(dafc) || to == Some(v1) || to == Some(v2) || hot.contains(&from)
    })
}

pub fn filter_rpc_txs(
    txs: impl IntoIterator<Item = FeedTx>,
    dafc: Address,
    v1: Address,
    v2: Address,
    runtime: &RuntimeState,
) -> Vec<FeedTx> {
    txs.into_iter()
        .filter(|tx| {
            let hot = &runtime.snapshot().hot;
            feed_match(tx, dafc, v1, v2, hot)
        })
        .collect()
}

fn tx_unix(tx: &FeedTx) -> i64 {
    tx.timestamp
        .map(|t| t as i64)
        .unwrap_or_else(|| Utc::now().timestamp())
}

pub fn handle_feed_tx(
    tx: &FeedTx,
    runtime: &RuntimeState,
    fade: &mut FadeTracker,
    last_burst: &mut Option<FadeBurst>,
    cfg: &WatcherConfig,
    detect_source: DetectSource,
) -> Vec<WatchEvent> {
    let mut events = Vec::new();
    let unix = tx_unix(tx);

    if let Some(dist) = decode_native_dist(tx) {
        for addr in arm_candidates_native_dist(&dist) {
            runtime.arm_now(addr, HopperSource::Rail, unix);
            events.push(WatchEvent::Arm {
                addr,
                reason: "native_dist",
            });
        }
    }

    if let Some(collect) = decode_collect_native(tx) {
        for addr in arm_candidates_collect(&collect) {
            runtime.arm_now(addr, HopperSource::Rail, unix);
            events.push(WatchEvent::Arm {
                addr,
                reason: "collect_native",
            });
        }
        if let Some(burst) = fade.observe_collect(tx.tx_hash, collect.from, unix) {
            *last_burst = Some(burst.clone());
            events.push(WatchEvent::Fade(burst));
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
    let is_hot = snap.hot_set.is_hot(tx.from, unix, snap.defaults.ttl_secs);
    let fade_blocked = fade.blocked(tx.from, unix);

    match class {
        LaunchClass::PonsV2 if is_hot => {
            events.push(WatchEvent::V2Watch {
                hopper: tx.from,
                tx_hash: tx.tx_hash,
            });
        }
        LaunchClass::Instant if is_hot && !fade_blocked => {
            events.push(WatchEvent::Launch(LaunchSignal {
                hopper: tx.from,
                venue: Venue::Instant,
                tx: tx.clone(),
                detect_source,
            }));
        }
        LaunchClass::PonsV1 if is_hot && !fade_blocked => {
            events.push(WatchEvent::Launch(LaunchSignal {
                hopper: tx.from,
                venue: Venue::PonsV1,
                tx: tx.clone(),
                detect_source,
            }));
        }
        _ => {}
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::{COLLECT_NATIVE, NATIVE_DIST, PONS_V2_LAUNCH};
    use crate::store::Store;
    use alloy::primitives::{Bytes, U256};

    fn feed(
        to: Address,
        from: Address,
        selector: [u8; 4],
        tail: Vec<u8>,
        timestamp: Option<u64>,
    ) -> FeedTx {
        let mut input = selector.to_vec();
        input.extend(tail);
        FeedTx {
            tx_hash: B256::from([from.as_slice()[0]; 32]),
            from,
            to: Some(to),
            input: Bytes::from(input),
            value: U256::ZERO,
            timestamp,
        }
    }

    async fn test_runtime() -> RuntimeState {
        let store = Store::open_temp().await.unwrap();
        RuntimeState::load_from_store(&store).await.unwrap()
    }

    fn handle(
        tx: &FeedTx,
        runtime: &RuntimeState,
        fade: &mut FadeTracker,
        last_burst: &mut Option<FadeBurst>,
    ) -> Vec<WatchEvent> {
        handle_feed_tx(
            tx,
            runtime,
            fade,
            last_burst,
            &WatcherConfig::default(),
            DetectSource::Feed,
        )
    }

    #[tokio::test]
    async fn native_dist_does_not_emit_launch() {
        let runtime = test_runtime().await;
        let mut fade = FadeTracker::new(5, 60);
        let mut last_burst = None;

        let dafc = dafc_addr();
        let caller: Address = "0xa307efe348e836ac45c2acba0bfd2d8146573c1a"
            .parse()
            .unwrap();
        let recip: Address = "0x900a2351c8cde743153eca10ea2565c74885a628"
            .parse()
            .unwrap();
        runtime.arm_now(caller, HopperSource::Rail, 1_700_000_000);

        let mut tail = vec![0u8; 32 * 6];
        tail[31] = 0x40;
        tail[63] = 0x80;
        tail[95] = 0x01;
        tail[108..128].copy_from_slice(recip.as_slice());
        tail[159] = 0x01;
        U256::from(105_000_000_000_000_000u128)
            .to_be_bytes::<32>()
            .iter()
            .enumerate()
            .for_each(|(i, b)| tail[160 + i] = *b);

        let tx = feed(dafc, caller, NATIVE_DIST, tail, Some(1_700_000_000));
        let events = handle(&tx, &runtime, &mut fade, &mut last_burst);

        assert!(events.iter().any(|e| matches!(e, WatchEvent::Arm { .. })));
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Launch(_))));
        assert!(!events
            .iter()
            .any(|e| matches!(e, WatchEvent::V2Watch { .. })));
    }

    #[tokio::test]
    async fn hot_hopper_pons_v2_emits_v2watch_not_launch() {
        let runtime = test_runtime().await;
        let mut fade = FadeTracker::new(5, 60);
        let mut last_burst = None;

        let hopper: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        runtime.arm_now(hopper, HopperSource::Rail, 1_700_000_000);

        let v2 = pons_v2_factory();
        let mut input = PONS_V2_LAUNCH.to_vec();
        input.extend_from_slice(&[0u8; 64]);
        let tx = FeedTx {
            tx_hash: B256::from([2u8; 32]),
            from: hopper,
            to: Some(v2),
            input: Bytes::from(input),
            value: U256::from(500_000_000_000_000u64),
            timestamp: Some(1_700_000_000),
        };

        let events = handle(&tx, &runtime, &mut fade, &mut last_burst);

        assert!(events.iter().any(|e| matches!(
            e,
            WatchEvent::V2Watch { hopper: h, .. } if *h == hopper
        )));
        assert!(!events.iter().any(|e| matches!(e, WatchEvent::Launch(_))));
    }

    #[tokio::test]
    async fn hot_hopper_v1_launch_emits_launch() {
        let runtime = test_runtime().await;
        let mut fade = FadeTracker::new(5, 60);
        let mut last_burst = None;

        let hopper: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        runtime.arm_now(hopper, HopperSource::Rail, 1_700_000_000);

        let tx = FeedTx {
            tx_hash: B256::from([3u8; 32]),
            from: hopper,
            to: Some(pons_v1_factory()),
            input: Bytes::from(vec![0, 0, 0, 0]),
            value: U256::ZERO,
            timestamp: Some(1_700_000_000),
        };

        let events = handle(&tx, &runtime, &mut fade, &mut last_burst);

        let launch = events
            .iter()
            .find_map(|e| match e {
                WatchEvent::Launch(sig) => Some(sig),
                _ => None,
            })
            .expect("launch event");
        assert_eq!(launch.hopper, hopper);
        assert_eq!(launch.venue, Venue::PonsV1);
        assert_eq!(launch.detect_source, DetectSource::Feed);
    }

    #[tokio::test]
    async fn fade_still_arms_dest() {
        let runtime = test_runtime().await;
        let mut fade = FadeTracker::new(5, 60);
        let mut last_burst = None;

        let dafc = dafc_addr();
        let sink: Address = "0x9d09d20b9a0a2e3110f49c28baaf7cf7efe6c6ac"
            .parse()
            .unwrap();
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(sink.as_slice());

        let mut fade_seen = false;
        let mut armed_sink = false;
        for i in 1..=5u8 {
            let from = Address::from([i; 20]);
            let tx = feed(
                dafc,
                from,
                COLLECT_NATIVE,
                word.to_vec(),
                Some(1_700_000_000),
            );
            let events = handle(&tx, &runtime, &mut fade, &mut last_burst);
            if events.iter().any(|e| matches!(e, WatchEvent::Fade(_))) {
                fade_seen = true;
            }
            if events.iter().any(|e| {
                matches!(
                    e,
                    WatchEvent::Arm { addr, reason: "collect_native" } if *addr == sink
                )
            }) {
                armed_sink = true;
            }
        }

        assert!(fade_seen, "expected Fade burst on fifth collect");
        assert!(armed_sink, "expected sink armed on every collect");
        assert!(runtime.snapshot().hot.contains(&sink));
    }

    #[test]
    fn filter_rpc_txs_matches_feed_predicate() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let runtime = rt.block_on(test_runtime());
        let dafc = dafc_addr();
        let v1 = pons_v1_factory();
        let v2 = pons_v2_factory();
        let hot_addr = Address::from([9u8; 20]);
        runtime.arm_now(hot_addr, HopperSource::Rail, 1_700_000_000);

        let hot_from = FeedTx {
            tx_hash: B256::ZERO,
            from: hot_addr,
            to: Some(Address::from([1u8; 20])),
            input: Bytes::new(),
            value: U256::ZERO,
            timestamp: None,
        };
        let dafc_to = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::from([1u8; 20]),
            to: Some(dafc),
            input: Bytes::new(),
            value: U256::ZERO,
            timestamp: None,
        };
        let unrelated = FeedTx {
            tx_hash: B256::ZERO,
            from: Address::from([2u8; 20]),
            to: Some(Address::from([3u8; 20])),
            input: Bytes::new(),
            value: U256::ZERO,
            timestamp: None,
        };

        let matched = filter_rpc_txs(
            [hot_from.clone(), dafc_to.clone(), unrelated],
            dafc,
            v1,
            v2,
            &runtime,
        );
        assert_eq!(matched.len(), 2);
        assert!(matched.contains(&hot_from));
        assert!(matched.contains(&dafc_to));
    }

    #[tokio::test]
    async fn feed_filter_reads_live_hot_after_arm() {
        let runtime = test_runtime().await;
        let dafc = dafc_addr();
        let v1 = pons_v1_factory();
        let v2 = pons_v2_factory();
        let multicall3: Address = "0xca11bde05977b3631167028862be2a173976ca11"
            .parse()
            .unwrap();
        let hopper: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();

        let filter = build_feed_filter(&runtime, dafc, v1, v2);
        assert!(!filter(hopper, Some(multicall3)));

        runtime.arm_now(hopper, HopperSource::Rail, 1_700_000_000);
        assert!(filter(hopper, Some(multicall3)));
    }

    #[tokio::test]
    async fn filter_rpc_txs_reads_live_hot_after_arm() {
        let runtime = test_runtime().await;
        let dafc = dafc_addr();
        let v1 = pons_v1_factory();
        let v2 = pons_v2_factory();
        let multicall3: Address = "0xca11bde05977b3631167028862be2a173976ca11"
            .parse()
            .unwrap();
        let hopper: Address = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();

        let tx = FeedTx {
            tx_hash: B256::ZERO,
            from: hopper,
            to: Some(multicall3),
            input: Bytes::new(),
            value: U256::ZERO,
            timestamp: None,
        };

        assert!(filter_rpc_txs([tx.clone()], dafc, v1, v2, &runtime).is_empty());

        runtime.arm_now(hopper, HopperSource::Rail, 1_700_000_000);
        assert_eq!(filter_rpc_txs([tx], dafc, v1, v2, &runtime).len(), 1);
    }
}
