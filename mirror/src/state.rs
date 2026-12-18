use alloy::primitives::B256;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

/// A `seen` array larger than this was the full-chain feed, not leader hashes.
/// Drop it on load so we never rewrite the 516k JSON blob.
pub const SEEN_LOAD_MAX: usize = 10_000;

/// Persisted desk flags and leader-tx dedup set (`mirror-state.json` by default).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeskState {
    pub paused: bool,
    pub shadow: bool,
    /// From `control.json`. Default false. Gates send only (Task 7); detect still WouldFire.
    #[serde(default, skip_serializing)]
    pub patched_copy: bool,
    pub seen: HashSet<B256>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster: Option<serde_json::Value>,
    #[serde(skip)]
    persist_dirty: bool,
}

impl DeskState {
    pub fn new() -> Self {
        Self {
            paused: true,
            shadow: true,
            patched_copy: false,
            seen: HashSet::new(),
            roster: None,
            persist_dirty: false,
        }
    }

    /// Returns `true` on first insert, `false` if `h` was already seen.
    pub fn mark_seen(&mut self, h: B256) -> bool {
        if self.seen.insert(h) {
            self.persist_dirty = true;
            true
        } else {
            false
        }
    }

    pub fn note_dirty(&mut self) {
        self.persist_dirty = true;
    }

    /// Dashboard writes sibling `control.json`. Detect never writes it.
    /// Boot-time apply; the live loop reads a [`ControlFlag`] the watcher thread fills.
    pub fn apply_control_file(&mut self, persist: Option<&Path>) {
        if let Some(p) = read_control_paused(persist) {
            self.paused = p;
        }
        if let Some(p) = read_control_patched(persist) {
            self.patched_copy = p;
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.persist_dirty, false)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(contents) => {
                let mut s: Self = serde_json::from_str(&contents)?;
                if s.seen.len() > SEEN_LOAD_MAX {
                    s.seen.clear();
                    s.persist_dirty = true;
                }
                Ok(s)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::new()),
            Err(e) => Err(e),
        }
    }

    /// Crash-safe write: tmp file in the same directory, then rename.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("mirror-state.json")
        ));
        let json = serde_json::to_string(&*self)?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)?;
        self.persist_dirty = false;
        Ok(())
    }
}

impl Default for DeskState {
    fn default() -> Self {
        Self::new()
    }
}

/// `paused` from sibling `control.json`, `None` when absent or unparseable.
pub fn read_control_paused(persist: Option<&Path>) -> Option<bool> {
    read_control_bool(persist, "paused")
}

/// `patched_copy` from sibling `control.json`, `None` when absent or unparseable.
pub fn read_control_patched(persist: Option<&Path>) -> Option<bool> {
    read_control_bool(persist, "patched_copy")
}

fn read_control_bool(persist: Option<&Path>, key: &str) -> Option<bool> {
    let ctl = persist?.with_file_name("control.json");
    let text = fs::read_to_string(ctl).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    v.get(key).and_then(|x| x.as_bool())
}

/// The dashboard's `paused` / `patched_copy` verdicts, published by a watcher
/// thread and read by the recv loop with atomic loads. No file touches the fire path.
#[derive(Debug, Default)]
pub struct ControlFlag {
    paused: AtomicU8,
    patched: AtomicU8,
}

fn pack_flag(v: Option<bool>) -> u8 {
    match v {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }
}

fn unpack_flag(v: u8) -> Option<bool> {
    match v {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

impl ControlFlag {
    pub fn publish(&self, paused: Option<bool>) {
        self.paused.store(pack_flag(paused), Ordering::Release);
    }

    pub fn get(&self) -> Option<bool> {
        unpack_flag(self.paused.load(Ordering::Acquire))
    }

    pub fn publish_patched(&self, patched: Option<bool>) {
        self.patched.store(pack_flag(patched), Ordering::Release);
    }

    pub fn get_patched(&self) -> Option<bool> {
        unpack_flag(self.patched.load(Ordering::Acquire))
    }
}

/// Persist worker state only after a successful join. A panicked worker
/// must not wipe `state.json` with a fresh `DeskState::new()`.
pub fn state_to_persist<E>(join_result: Result<DeskState, E>) -> Option<DeskState> {
    join_result.ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn h() -> B256 {
        B256::repeat_byte(0x42)
    }

    fn tempfile() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn boot_is_shadow_and_paused() {
        let s = DeskState::new();
        assert!(s.shadow);
        assert!(s.paused);
    }

    #[test]
    fn duplicate_tx_hash_is_deduped() {
        let mut s = DeskState::new();
        assert!(s.mark_seen(h()));
        assert!(!s.mark_seen(h()));
    }

    #[test]
    fn round_trip_file() {
        let dir = tempfile();
        let mut s = DeskState::new();
        s.mark_seen(h());
        s.save(&dir.path().join("state.json")).unwrap();
        let mut loaded = DeskState::load(&dir.path().join("state.json")).unwrap();
        assert!(!loaded.mark_seen(h()));
        assert!(loaded.paused && loaded.shadow);
    }

    #[test]
    fn save_is_compact_not_pretty() {
        let dir = tempfile();
        let path = dir.path().join("state.json");
        let mut s = DeskState::new();
        s.mark_seen(h());
        s.save(&path).unwrap();
        let txt = fs::read_to_string(&path).unwrap();
        assert!(
            !txt.contains('\n'),
            "pretty-print puts persist on the worker: {txt:?}"
        );
    }

    #[test]
    fn oversized_seen_is_dropped_on_load() {
        let dir = tempfile();
        let path = dir.path().join("state.json");
        let mut hashes = Vec::with_capacity(SEEN_LOAD_MAX + 1);
        for i in 0..=SEEN_LOAD_MAX {
            let mut b = [0u8; 32];
            b[24..].copy_from_slice(&(i as u64).to_be_bytes());
            hashes.push(format!("0x{}", hex::encode(b)));
        }
        let json = format!(
            r#"{{"paused":true,"shadow":false,"seen":[{}]}}"#,
            hashes
                .iter()
                .map(|h| format!("\"{h}\""))
                .collect::<Vec<_>>()
                .join(",")
        );
        fs::write(&path, json).unwrap();
        let mut loaded = DeskState::load(&path).unwrap();
        assert!(loaded.seen.is_empty());
        assert!(!loaded.shadow);
        assert!(loaded.paused);
        assert!(loaded.take_dirty());
    }

    #[test]
    fn mark_seen_sets_dirty_and_save_clears_it() {
        let dir = tempfile();
        let path = dir.path().join("state.json");
        let mut s = DeskState::new();
        assert!(!s.take_dirty());
        assert!(s.mark_seen(h()));
        assert!(s.take_dirty());
        assert!(!s.take_dirty());
        s.mark_seen(h());
        assert!(!s.take_dirty());
        assert!(s.mark_seen(B256::repeat_byte(0x43)));
        s.save(&path).unwrap();
        assert!(!s.take_dirty());
    }

    #[test]
    fn apply_control_file_overrides_paused() {
        let dir = tempfile();
        let state_path = dir.path().join("state.json");
        let mut s = DeskState::new();
        s.paused = false;
        s.shadow = false;
        fs::write(dir.path().join("control.json"), r#"{"paused":true}"#).unwrap();
        s.apply_control_file(Some(&state_path));
        assert!(s.paused);
        assert!(!s.shadow);
        fs::write(dir.path().join("control.json"), r#"{"paused":false}"#).unwrap();
        s.apply_control_file(Some(&state_path));
        assert!(!s.paused);
        assert!(!s.patched_copy);
        fs::write(
            dir.path().join("control.json"),
            r#"{"paused":false,"patched_copy":true}"#,
        )
        .unwrap();
        s.apply_control_file(Some(&state_path));
        assert!(s.patched_copy);
    }

    #[test]
    fn control_flag_round_trips_the_dashboard_verdict() {
        let dir = tempfile();
        let state_path = dir.path().join("state.json");
        let flag = ControlFlag::default();
        assert_eq!(flag.get(), None);
        flag.publish(read_control_paused(Some(&state_path)));
        assert_eq!(
            flag.get(),
            None,
            "no control.json: leave state.paused alone"
        );
        fs::write(dir.path().join("control.json"), r#"{"paused":true}"#).unwrap();
        flag.publish(read_control_paused(Some(&state_path)));
        assert_eq!(flag.get(), Some(true));
        fs::write(dir.path().join("control.json"), r#"{"paused":false}"#).unwrap();
        flag.publish(read_control_paused(Some(&state_path)));
        assert_eq!(flag.get(), Some(false));
        fs::write(dir.path().join("control.json"), "garbage").unwrap();
        flag.publish(read_control_paused(Some(&state_path)));
        assert_eq!(flag.get(), None);
    }

    #[test]
    fn control_flag_round_trips_patched_copy() {
        let dir = tempfile();
        let state_path = dir.path().join("state.json");
        let flag = ControlFlag::default();
        assert_eq!(flag.get_patched(), None);
        flag.publish_patched(read_control_patched(Some(&state_path)));
        assert_eq!(flag.get_patched(), None);
        fs::write(
            dir.path().join("control.json"),
            r#"{"paused":false,"patched_copy":true}"#,
        )
        .unwrap();
        flag.publish_patched(read_control_patched(Some(&state_path)));
        assert_eq!(flag.get_patched(), Some(true));
        fs::write(
            dir.path().join("control.json"),
            r#"{"paused":false,"patched_copy":false}"#,
        )
        .unwrap();
        flag.publish_patched(read_control_patched(Some(&state_path)));
        assert_eq!(flag.get_patched(), Some(false));
        fs::write(dir.path().join("control.json"), r#"{"paused":false}"#).unwrap();
        flag.publish_patched(read_control_patched(Some(&state_path)));
        assert_eq!(flag.get_patched(), None);
    }

    #[test]
    fn missing_file_is_fresh_paused_shadow() {
        let s = DeskState::load(&PathBuf::from("/no/such/mirror-state.json")).unwrap();
        assert!(s.paused && s.shadow);
    }

    #[test]
    fn state_to_persist_keeps_joined_state() {
        let mut s = DeskState::new();
        s.mark_seen(h());
        let kept = state_to_persist(Ok::<_, ()>(s.clone()));
        assert_eq!(kept.as_ref(), Some(&s));
    }

    #[test]
    fn state_to_persist_drops_join_err() {
        assert!(state_to_persist::<()>(Err(())).is_none());
    }
}
