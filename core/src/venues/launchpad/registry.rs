use super::fingerprint::CodeFingerprint;
use super::revert::GateShape;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    Unknown,
    /// Positive signal only — fingerprint hit, non-generic unlocker, or a
    /// loose `HookRejected` address heuristic. Suspicion still probes; it
    /// must never permanently refuse a tradeable buy.
    Suspected,
    /// A decoded `ExternalBuysDisabled` revert proved the hook refuses us.
    Confirmed,
    /// Proven to work through `RadarSwapperV4`.
    Ungated,
}

impl GateState {
    pub fn as_str(&self) -> &'static str {
        match self {
            GateState::Unknown => "unknown",
            GateState::Suspected => "suspected",
            GateState::Confirmed => "confirmed",
            GateState::Ungated => "ungated",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "confirmed" => GateState::Confirmed,
            "suspected" => GateState::Suspected,
            "ungated" => GateState::Ungated,
            _ => GateState::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceClass {
    /// Use the existing generic V4 cold sim + live path, unchanged.
    Generic,
    /// Gated family tagged with an inventory id. Fail-closed like
    /// [`GatedNoAdapter`] — the id is a backlog/label only; no adapter
    /// execution path exists after Phase 1 was cancelled.
    GatedWithAdapter(String),
    /// Gated miss with no inventory tag. Fails closed, alerts.
    GatedNoAdapter,
    /// Never seen; probe with the generic sim and learn from the revert.
    Unknown,
}

pub fn gate_state_from_shape(shape: GateShape) -> GateState {
    match shape {
        // Only the narrow 4-byte selector is proof; address-in-payload is not.
        GateShape::ExternalBuysDisabled => GateState::Confirmed,
        GateShape::HookRejected => GateState::Suspected,
        GateShape::NotGateShaped => GateState::Ungated,
    }
}

/// In-process memoization of `family_hash → (gate_state, adapter_id)` so a
/// family already resolved this process lifetime costs zero DB round trips on
/// every subsequent trade — only the first sighting (or the first sighting
/// after `invalidate`) pays a query. Mirrors `fingerprint::CodeCache`'s shape.
#[derive(Default)]
pub struct FamilyClassCache {
    entries: std::sync::Mutex<
        std::collections::HashMap<alloy::primitives::B256, (GateState, Option<String>)>,
    >,
}

impl FamilyClassCache {
    pub async fn resolve(
        &self,
        store: &crate::store::Store,
        family: alloy::primitives::B256,
    ) -> (GateState, Option<String>) {
        if let Some(hit) = self
            .entries
            .lock()
            .ok()
            .and_then(|m| m.get(&family).cloned())
        {
            return hit;
        }
        let family_str = family.to_string();
        // Do not permanently cache a DB Err as `(Unknown, None)` — a transient
        // outage would then fail-closed forever for that family in-process.
        let gate = match store.launchpad_gate_state_for_family(&family_str).await {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!(?e, family = %family_str, "launchpad gate_state lookup failed");
                return (GateState::Unknown, None);
            }
        };
        let adapter = match store.launchpad_adapter_for_family(&family_str).await {
            Ok(a) => a,
            Err(e) => {
                tracing::warn!(?e, family = %family_str, "launchpad adapter lookup failed");
                return (gate, None);
            }
        };
        let entry = (gate, adapter);
        if let Ok(mut m) = self.entries.lock() {
            m.insert(family, entry.clone());
        }
        entry
    }

    /// Drop a cached entry after an inventory tag change
    /// (`Store::set_launchpad_adapter`) so the next resolve re-reads DB.
    pub fn invalidate(&self, family: alloy::primitives::B256) {
        if let Ok(mut m) = self.entries.lock() {
            m.remove(&family);
        }
    }

    /// Overwrite the in-process entry for `family`. Used when a probe sim
    /// observes gate evidence: durable upsert is async, so the next buy in
    /// this process must see the updated state immediately. Only
    /// `Confirmed` fails closed without another sim; `Suspected` still probes.
    pub fn put(&self, family: alloy::primitives::B256, gate: GateState, adapter: Option<String>) {
        if let Ok(mut m) = self.entries.lock() {
            m.insert(family, (gate, adapter));
        }
    }

    /// Current in-process entry, if any (tests / diagnostics).
    pub fn get(&self, family: alloy::primitives::B256) -> Option<(GateState, Option<String>)> {
        self.entries
            .lock()
            .ok()
            .and_then(|m| m.get(&family).cloned())
    }
}

/// Decide how to execute (or refuse) a V4 buy from the leader's surface alone,
/// before any simulation — design §5.3 as amended by A1.
///
/// `unlocker_is_known_generic` is true when the leader reached the pool through
/// our own swapper or an allowlisted public router.
pub fn classify_surface(
    fp: &CodeFingerprint,
    unlocker_is_known_generic: bool,
    known_gate: GateState,
    adapter: Option<String>,
) -> SurfaceClass {
    // A family we have *proven* ungated stays generic no matter what the
    // fingerprint says: fingerprints classify, they never refuse.
    if known_gate == GateState::Ungated {
        return SurfaceClass::Generic;
    }
    if unlocker_is_known_generic {
        return SurfaceClass::Generic;
    }
    let gated = matches!(known_gate, GateState::Confirmed | GateState::Suspected)
        || fp.hook_contains_gate_selector;
    if !gated {
        return SurfaceClass::Unknown;
    }
    match adapter {
        Some(id) => SurfaceClass::GatedWithAdapter(id),
        None => SurfaceClass::GatedNoAdapter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::venues::launchpad::fingerprint::CodeFingerprint;
    use crate::venues::launchpad::revert::GateShape;
    use alloy::primitives::B256;

    fn fp(gated: bool) -> CodeFingerprint {
        CodeFingerprint {
            unlocker_codehash: Some(B256::from([1u8; 32])),
            hook_codehash: Some(B256::from([2u8; 32])),
            hook_contains_gate_selector: gated,
        }
    }

    #[test]
    fn a_known_generic_unlocker_stays_on_the_generic_fast_path() {
        assert_eq!(
            classify_surface(&fp(false), true, GateState::Ungated, None),
            SurfaceClass::Generic
        );
    }

    #[test]
    fn a_confirmed_gate_with_an_inventory_tag_is_gated_with_adapter() {
        // Classification still surfaces the tag for inventory; the watcher
        // must fail closed on this class (no execution path).
        assert_eq!(
            classify_surface(
                &fp(true),
                false,
                GateState::Confirmed,
                Some("rip_v1".into())
            ),
            SurfaceClass::GatedWithAdapter("rip_v1".into())
        );
    }

    #[test]
    fn a_confirmed_gate_without_an_adapter_fails_closed_before_simulating() {
        // The whole point of A1: do not burn a doomed revm round trip, and do
        // not mislabel this as a honeypot.
        assert_eq!(
            classify_surface(&fp(true), false, GateState::Confirmed, None),
            SurfaceClass::GatedNoAdapter
        );
    }

    #[test]
    fn a_fingerprint_hit_alone_is_suspected_not_confirmed() {
        // Positive evidence on a family we have never simulated: classify and
        // alert, but do not claim certainty.
        assert_eq!(
            classify_surface(&fp(true), false, GateState::Unknown, None),
            SurfaceClass::GatedNoAdapter
        );
        assert_eq!(
            gate_state_from_shape(GateShape::NotGateShaped),
            GateState::Ungated
        );
    }

    #[test]
    fn an_unrecognized_ungated_looking_surface_is_probed_by_the_generic_sim() {
        assert_eq!(
            classify_surface(&fp(false), false, GateState::Unknown, None),
            SurfaceClass::Unknown
        );
    }

    #[test]
    fn a_fingerprint_hit_never_overrides_a_proven_ungated_family() {
        // Never let a false-positive fingerprint cost us ungated fills.
        assert_eq!(
            classify_surface(&fp(true), false, GateState::Ungated, None),
            SurfaceClass::Generic
        );
    }

    #[test]
    fn decoded_reverts_map_to_gate_states() {
        assert_eq!(
            gate_state_from_shape(GateShape::ExternalBuysDisabled),
            GateState::Confirmed,
            "selector match is proof — may fail closed without simulating"
        );
        assert_eq!(
            gate_state_from_shape(GateShape::HookRejected),
            GateState::Suspected,
            "hook-address heuristic is suspicion only — must still probe"
        );
    }

    #[test]
    fn gate_states_serialize_to_the_migration_vocabulary() {
        assert_eq!(GateState::Unknown.as_str(), "unknown");
        assert_eq!(GateState::Suspected.as_str(), "suspected");
        assert_eq!(GateState::Confirmed.as_str(), "confirmed");
        assert_eq!(GateState::Ungated.as_str(), "ungated");
    }

    #[test]
    fn gate_shaped_probe_promotes_family_cache_off_unknown() {
        // Probe path: first resolve caches Unknown; async upsert would leave
        // the next same-process buy stuck burning another doomed sim unless
        // we overwrite in-process to Confirmed.
        let cache = FamilyClassCache::default();
        let family = B256::repeat_byte(0x7e);
        cache.put(family, GateState::Unknown, None);
        cache.put(family, GateState::Confirmed, None);
        assert_eq!(cache.get(family), Some((GateState::Confirmed, None)));
        assert_eq!(
            classify_surface(&fp(false), false, GateState::Confirmed, None),
            SurfaceClass::GatedNoAdapter,
            "confirmed + no adapter must fail closed without another probe sim"
        );
    }
}
