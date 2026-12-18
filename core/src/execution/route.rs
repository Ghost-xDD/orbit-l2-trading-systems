//! Verified position route boundary — the single place manager/executor
//! work resolves a position into venue-specific custody and (for V4) a
//! `RoutePlan` that has already passed `RoutePlan::verify()`.

use crate::config::Config;
use crate::detector::WETH;
use crate::store::Store;
use crate::types::Position;
use crate::venues::pool_key::parse_pool_manager;
use crate::venues::route_plan::{RoutePlan, RoutePlanRecord, ROUTE_PLAN_SCHEMA_VERSION};
use alloy::primitives::Address;
use anyhow::{anyhow, bail, ensure, Context};

#[derive(Debug, Clone)]
pub enum PositionRoute {
    V2 {
        pool: Address,
        token: Address,
        weth: Address,
        weth_is_token0: bool,
        /// Trading fee in basis points (Uniswap V2 canonical = 30).
        fee_bps: u64,
    },
    V3 {
        pool: Address,
        token: Address,
        weth: Address,
        weth_is_token0: bool,
    },
    V4 {
        pool_manager: Address,
        token: Address,
        record: RoutePlanRecord,
    },
}

/// Canonical Uniswap V2 fee when `venue_registry.fee_tier` is unset.
pub const DEFAULT_V2_FEE_BPS: u64 = 30;

impl PositionRoute {
    pub async fn from_position(
        cfg: &Config,
        store: &Store,
        position: &Position,
    ) -> anyhow::Result<Self> {
        match position.route_venue.as_str() {
            "v4" => Self::from_v4(cfg, position),
            "v3" => Self::from_v3(store, position).await,
            "v2" => Self::from_v2(store, position).await,
            other => bail!("unsupported route_venue {other:?}"),
        }
    }

    pub fn buy_plan(&self) -> Option<&RoutePlan> {
        match self {
            Self::V2 { .. } | Self::V3 { .. } => None,
            Self::V4 { record, .. } => Some(&record.plan),
        }
    }

    pub fn sell_plan(&self) -> Option<RoutePlan> {
        match self {
            Self::V2 { .. } | Self::V3 { .. } => None,
            Self::V4 { record, .. } => Some(record.plan.reversed()),
        }
    }

    pub fn custody_address(&self, cfg: &Config) -> anyhow::Result<Address> {
        match self {
            Self::V2 { .. } => parse_swapper(&cfg.swapper_v2_address, "SWAPPER_V2_ADDRESS"),
            Self::V3 { .. } => parse_swapper(&cfg.swapper_address, "SWAPPER_ADDRESS"),
            Self::V4 { .. } => parse_swapper(&cfg.swapper_v4_address, "SWAPPER_V4_ADDRESS"),
        }
    }

    async fn from_v2(store: &Store, position: &Position) -> anyhow::Result<Self> {
        let route = store
            .get_venue_registry_by_venue(&position.token_address, "v2")
            .await?
            .ok_or_else(|| {
                anyhow!(
                    "no v2 venue_registry row for position token {}",
                    position.token_address
                )
            })?;
        let pool_str = route.pool_address.as_ref().ok_or_else(|| {
            anyhow!(
                "v2 venue_registry row for {} missing pool_address",
                position.token_address
            )
        })?;
        let pool: Address = pool_str.parse().context("unparseable v2 pool_address")?;
        let token: Address = position
            .token_address
            .parse()
            .context("unparseable position token_address")?;
        let weth: Address = WETH.parse().context("WETH constant unparseable")?;
        let weth_is_token0 = route.weth_is_token0.ok_or_else(|| {
            anyhow!(
                "v2 venue_registry row for {} missing weth_is_token0",
                position.token_address
            )
        })?;
        // `fee_tier` on V2 rows is fee bps when set; otherwise Uniswap V2 canonical 30.
        let fee_bps = route
            .fee_tier
            .map(|f| f as u64)
            .unwrap_or(DEFAULT_V2_FEE_BPS);
        Ok(Self::V2 {
            pool,
            token,
            weth,
            weth_is_token0,
            fee_bps,
        })
    }

    async fn from_v3(store: &Store, position: &Position) -> anyhow::Result<Self> {
        let launch = store
            .get_launch(&position.token_address)
            .await?
            .ok_or_else(|| {
                anyhow!(
                    "no launch recorded for V3 position token {}",
                    position.token_address
                )
            })?;
        let pool: Address = launch
            .pool_address
            .parse()
            .context("unparseable launch pool_address")?;
        let token: Address = position
            .token_address
            .parse()
            .context("unparseable position token_address")?;
        let weth: Address = WETH.parse().context("WETH constant unparseable")?;
        Ok(Self::V3 {
            pool,
            token,
            weth,
            weth_is_token0: launch.weth_is_token0,
        })
    }

    fn from_v4(cfg: &Config, position: &Position) -> anyhow::Result<Self> {
        let value = position
            .route_plan_json
            .clone()
            .ok_or_else(|| anyhow!("live V4 position missing route_plan_json"))?;
        let token: Address = position
            .token_address
            .parse()
            .context("unparseable position token_address")?;
        let record = decode_v4_route_plan(value, token)?;
        let pool_manager = parse_pool_manager(cfg).ok_or_else(|| {
            anyhow!("V4_POOL_MANAGER not set / invalid; cannot resolve V4 position route")
        })?;
        Ok(Self::V4 {
            pool_manager,
            token,
            record,
        })
    }
}

fn decode_v4_route_plan(
    value: serde_json::Value,
    token: Address,
) -> anyhow::Result<RoutePlanRecord> {
    let record: RoutePlanRecord = serde_json::from_value(value)?;
    ensure!(
        record.schema_version == ROUTE_PLAN_SCHEMA_VERSION,
        "unsupported route plan schema {}",
        record.schema_version
    );
    record
        .plan
        .verify()
        .map_err(|e| anyhow!("stored route plan failed verification: {e}"))?;
    ensure!(
        record.plan.plan_hash() == record.plan_hash,
        "stored route plan hash mismatch"
    );
    ensure!(
        record.plan.hop_count() == 1,
        "live V4 supports exactly one hop"
    );
    ensure!(
        record.plan.input_currency().is_zero(),
        "live V4 requires native ETH input"
    );
    ensure!(
        record.plan.output_token() == token,
        "stored route output does not match position token"
    );
    Ok(record)
}

fn parse_swapper(raw: &str, key: &str) -> anyhow::Result<Address> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "{key} not set / invalid");
    trimmed
        .parse::<Address>()
        .map_err(|_| anyhow!("{key} not set / invalid"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::route_plan::{PlanHop, NATIVE};
    use crate::venues::PoolKey;
    use alloy::primitives::B256;

    const CARCAT: &str = "0xf12d7850fdfacb3aef433b96a76774a62353cccc";
    const REFERENCE_POOL_ID: &str =
        "0x2c343fdc3fda51591e87151c2c072e7debbc24b923b9a92a7475fb8ee105cb03";
    const HOOK: &str = "0x31200554eca1eff6d130dbec7975afa1234b60cc";
    const POOL_MANAGER: &str = "0x8366a39cc670b4001a1121b8f6a443a643e40951";
    const SWAPPER_V3: &str = "0x1111111111111111111111111111111111111111";
    const SWAPPER_V2: &str = "0x3333333333333333333333333333333333333333";
    const SWAPPER_V4: &str = "0x2222222222222222222222222222222222222222";

    fn min_cfg() -> Config {
        let vars = [
            ("DATABASE_URL", "postgres://x"),
            ("ALCHEMY_WS", ""),
            ("ALCHEMY_RPC", ""),
            ("SEQUENCER_FEED_WS", ""),
            ("PUBLIC_RPC", ""),
            ("SERVER_BIND", "127.0.0.1:8080"),
            ("V4_POOL_MANAGER", POOL_MANAGER),
            ("SWAPPER_ADDRESS", SWAPPER_V3),
            ("SWAPPER_V2_ADDRESS", SWAPPER_V2),
            ("SWAPPER_V4_ADDRESS", SWAPPER_V4),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()));
        envy::from_iter(vars).expect("envy should deserialize with required fields")
    }

    async fn test_store() -> Option<Store> {
        let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
            return None;
        };
        if url.trim().is_empty() {
            return None;
        }
        Some(Store::connect(&url).await.expect("connect radar_test"))
    }

    fn sample_record() -> RoutePlanRecord {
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
        RoutePlanRecord::new(plan, 20250727, B256::repeat_byte(0xab), Some(1_000))
    }

    fn unique_token() -> String {
        let id = uuid::Uuid::new_v4();
        let mut bytes = [0u8; 20];
        bytes[0..16].copy_from_slice(id.as_bytes());
        // Tag remaining 4 bytes so addresses stay unique across UUID collision
        // windows and never collide with well-known constants used elsewhere.
        bytes[16..20].copy_from_slice(&[0xb0, 0xe7, 0xe3, 0x00]);
        format!("{:#x}", Address::from(bytes))
    }

    fn v4_position(route_plan_json: Option<serde_json::Value>) -> Position {
        Position {
            id: 1,
            token_address: CARCAT.to_string(),
            mode: "live".into(),
            state: "open".into(),
            entry_price_weth: 1e-9,
            size_tokens: 100.0,
            size_weth_in: 0.01,
            weth_out: 0.0,
            peak_price_weth: Some(1e-9),
            ladder_stage: 0,
            close_reason: None,
            opened_at_unix: 0,
            exit_policy: "ladder".into(),
            personal_tp_mult: None,
            personal_tp_pct: None,
            route_venue: "v4".into(),
            max_hold_secs: None,
            stop_loss_enabled: true,
            fresh_capital_weth: 0.01,
            pool_id: Some(REFERENCE_POOL_ID.to_string()),
            route_plan_json,
        }
    }

    fn v3_position(token: &str) -> Position {
        Position {
            id: 2,
            token_address: token.to_string(),
            mode: "paper".into(),
            state: "open".into(),
            entry_price_weth: 1e-9,
            size_tokens: 100.0,
            size_weth_in: 0.01,
            weth_out: 0.0,
            peak_price_weth: Some(1e-9),
            ladder_stage: 0,
            close_reason: None,
            opened_at_unix: 0,
            exit_policy: "ladder".into(),
            personal_tp_mult: None,
            personal_tp_pct: None,
            route_venue: "v3".into(),
            max_hold_secs: None,
            stop_loss_enabled: true,
            fresh_capital_weth: 0.01,
            pool_id: None,
            route_plan_json: None,
        }
    }

    fn v2_position(token: &str) -> Position {
        Position {
            id: 3,
            token_address: token.to_string(),
            mode: "live".into(),
            state: "open".into(),
            entry_price_weth: 1e-9,
            size_tokens: 100.0,
            size_weth_in: 0.01,
            weth_out: 0.0,
            peak_price_weth: Some(1e-9),
            ladder_stage: 0,
            close_reason: None,
            opened_at_unix: 0,
            exit_policy: "ladder".into(),
            personal_tp_mult: None,
            personal_tp_pct: None,
            route_venue: "v2".into(),
            max_hold_secs: None,
            stop_loss_enabled: true,
            fresh_capital_weth: 0.01,
            pool_id: None,
            route_plan_json: None,
        }
    }

    #[tokio::test]
    async fn v2_resolves_through_venue_registry() {
        let Some(store) = test_store().await else {
            return;
        };
        let token = unique_token();
        let pool = "0x4444444444444444444444444444444444444444";
        let route = crate::venues::RouteDescriptor::v2(
            pool.into(),
            Some(true),
            crate::venues::ResolveSource::Receipt,
        );
        store.upsert_venue_registry(&token, &route).await.unwrap();

        let cfg = min_cfg();
        let pos = v2_position(&token);
        let resolved = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect("V2 should resolve via venue_registry");
        match resolved {
            PositionRoute::V2 {
                pool: p,
                token: t,
                weth_is_token0,
                fee_bps,
                ..
            } => {
                assert_eq!(p, pool.parse::<Address>().unwrap());
                assert_eq!(t, token.parse::<Address>().unwrap());
                assert!(weth_is_token0);
                assert_eq!(fee_bps, DEFAULT_V2_FEE_BPS);
            }
            other => panic!("expected V2 route, got {other:?}"),
        }
        let custody = resolved.custody_address(&cfg).unwrap();
        assert_eq!(custody, SWAPPER_V2.parse::<Address>().unwrap());
    }

    #[tokio::test]
    async fn v3_resolves_through_a_launch() {
        let Some(store) = test_store().await else {
            return;
        };
        let token = unique_token();
        let pool = "0x3333333333333333333333333333333333333333";
        store
            .insert_launch(&crate::types::TokenLaunch {
                token_address: token.clone(),
                pool_address: pool.into(),
                weth_is_token0: true,
                fee_tier: 10000,
                deployer: None,
                launch_block: 1,
            })
            .await
            .unwrap();

        let cfg = min_cfg();
        let pos = v3_position(&token);
        let route = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect("V3 should resolve via launch");
        match route {
            PositionRoute::V3 {
                pool: p,
                token: t,
                weth,
                weth_is_token0,
            } => {
                assert_eq!(p, pool.parse::<Address>().unwrap());
                assert_eq!(t, token.parse::<Address>().unwrap());
                assert_eq!(weth, WETH.parse::<Address>().unwrap());
                assert!(weth_is_token0);
            }
            other => panic!("expected V3 route, got {other:?}"),
        }
        let custody = route.custody_address(&cfg).unwrap();
        assert_eq!(custody, SWAPPER_V3.parse::<Address>().unwrap());
    }

    #[tokio::test]
    async fn v4_rejects_missing_json() {
        let Some(store) = test_store().await else {
            return;
        };
        let cfg = min_cfg();
        let pos = v4_position(None);
        let err = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect_err("missing route_plan_json must fail");
        assert!(
            err.to_string().contains("route_plan_json"),
            "error should name missing JSON: {err}"
        );
    }

    #[tokio::test]
    async fn v4_rejects_malformed_schema_version() {
        let Some(store) = test_store().await else {
            return;
        };
        let cfg = min_cfg();
        let mut record = sample_record();
        record.schema_version = 99;
        let pos = v4_position(Some(serde_json::to_value(&record).unwrap()));
        let err = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect_err("bad schema version must fail");
        assert!(
            err.to_string().contains("unsupported route plan schema"),
            "error: {err}"
        );
    }

    #[tokio::test]
    async fn v4_rejects_plan_hash_mismatch() {
        let Some(store) = test_store().await else {
            return;
        };
        let cfg = min_cfg();
        let mut record = sample_record();
        record.plan_hash = B256::repeat_byte(0xff);
        let pos = v4_position(Some(serde_json::to_value(&record).unwrap()));
        let err = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect_err("hash mismatch must fail");
        assert!(err.to_string().contains("hash mismatch"), "error: {err}");
    }

    #[tokio::test]
    async fn v4_rejects_plan_failing_verify() {
        let Some(store) = test_store().await else {
            return;
        };
        let cfg = min_cfg();
        let key = PoolKey {
            currency0: "0x0000000000000000000000000000000000000000".to_string(),
            currency1: CARCAT.to_string(),
            fee: 0,
            tick_spacing: 200,
            hooks: HOOK.to_string(),
        };
        // Wrong pool_id → verify() fails (anti-hardcode invariant).
        let bad_id = B256::repeat_byte(0x11);
        let hop = PlanHop::v4(NATIVE, CARCAT.parse().unwrap(), &key, bad_id).unwrap();
        let plan = RoutePlan::new(vec![hop]).unwrap();
        let record = RoutePlanRecord::new(plan, 20250727, B256::ZERO, Some(1));
        let pos = v4_position(Some(serde_json::to_value(&record).unwrap()));
        let err = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect_err("unverified plan must fail");
        assert!(
            err.to_string().contains("failed verification"),
            "error: {err}"
        );
    }

    #[tokio::test]
    async fn v4_rejects_multi_hop_plan() {
        let Some(store) = test_store().await else {
            return;
        };
        let cfg = min_cfg();
        let mid: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        // Two contiguous V3 hops pass verify(); live V4 still rejects hop_count != 1.
        let plan = RoutePlan::new(vec![
            PlanHop::v3(NATIVE, mid, v3_pool),
            PlanHop::v3(mid, CARCAT.parse().unwrap(), v3_pool),
        ])
        .expect("contiguous two-hop plan");
        let record = RoutePlanRecord::new(plan, 20250727, B256::ZERO, Some(1));
        let pos = v4_position(Some(serde_json::to_value(&record).unwrap()));
        let err = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect_err("multi-hop plan must fail");
        assert!(err.to_string().contains("exactly one hop"), "error: {err}");
    }

    #[tokio::test]
    async fn v4_rejects_non_native_input() {
        let Some(store) = test_store().await else {
            return;
        };
        let cfg = min_cfg();
        let weth: Address = WETH.parse().unwrap();
        let v3_pool: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        // Single-hop WETH→token passes verify(); live V4 still requires Address::ZERO input.
        let plan = RoutePlan::new(vec![PlanHop::v3(weth, CARCAT.parse().unwrap(), v3_pool)])
            .expect("single-hop WETH plan");
        assert!(!plan.input_currency().is_zero());
        let record = RoutePlanRecord::new(plan, 20250727, B256::ZERO, Some(1));
        let pos = v4_position(Some(serde_json::to_value(&record).unwrap()));
        let err = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect_err("non-native input must fail");
        assert!(err.to_string().contains("native ETH input"), "error: {err}");
    }

    #[tokio::test]
    async fn sell_plan_equals_reversed_buy_plan() {
        let Some(store) = test_store().await else {
            return;
        };
        let cfg = min_cfg();
        let record = sample_record();
        let expected_sell = record.plan.reversed();
        let pos = v4_position(Some(serde_json::to_value(&record).unwrap()));
        let route = PositionRoute::from_position(&cfg, &store, &pos)
            .await
            .expect("valid V4 plan should resolve");
        let sell = route.sell_plan().expect("V4 exposes sell_plan");
        assert_eq!(sell, expected_sell);
        assert_eq!(route.buy_plan().unwrap(), &record.plan);
        let custody = route.custody_address(&cfg).unwrap();
        assert_eq!(custody, SWAPPER_V4.parse::<Address>().unwrap());
    }

    #[test]
    fn custody_errors_name_the_config_key() {
        let mut cfg = min_cfg();
        let record = sample_record();
        let v2 = PositionRoute::V2 {
            pool: Address::repeat_byte(0x22),
            token: Address::repeat_byte(0x33),
            weth: WETH.parse().unwrap(),
            weth_is_token0: true,
            fee_bps: DEFAULT_V2_FEE_BPS,
        };
        let v3 = PositionRoute::V3 {
            pool: Address::repeat_byte(0x33),
            token: Address::repeat_byte(0x44),
            weth: WETH.parse().unwrap(),
            weth_is_token0: true,
        };
        let v4 = PositionRoute::V4 {
            pool_manager: POOL_MANAGER.parse().unwrap(),
            token: CARCAT.parse().unwrap(),
            record,
        };

        cfg.swapper_v2_address.clear();
        let err = v2.custody_address(&cfg).unwrap_err();
        assert!(
            err.to_string().contains("SWAPPER_V2_ADDRESS"),
            "error: {err}"
        );

        cfg.swapper_address.clear();
        let err = v3.custody_address(&cfg).unwrap_err();
        assert!(err.to_string().contains("SWAPPER_ADDRESS"), "error: {err}");

        cfg.swapper_v4_address.clear();
        let err = v4.custody_address(&cfg).unwrap_err();
        assert!(
            err.to_string().contains("SWAPPER_V4_ADDRESS"),
            "error: {err}"
        );
    }
}
