use alloy::primitives::Address;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Default, Clone)]
pub struct Burns {
    pub by_leader: HashMap<Address, HashSet<Address>>,
}

impl Burns {
    pub fn load(path: Option<&Path>) -> Self {
        let Some(path) = path else {
            return Self::default();
        };
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        match serde_json::from_str::<HashMap<String, Vec<String>>>(&text) {
            Ok(raw) => Self::from_raw(raw),
            Err(_) => {
                eprintln!("burns.json corrupt; starting empty");
                Self::default()
            }
        }
    }

    fn from_raw(raw: HashMap<String, Vec<String>>) -> Self {
        let mut by_leader = HashMap::new();
        for (ls, ts) in raw {
            let Ok(leader) = ls.parse::<Address>() else {
                continue;
            };
            let set = ts
                .into_iter()
                .filter_map(|t| t.parse::<Address>().ok())
                .filter(|t| !t.is_zero())
                .collect::<HashSet<_>>();
            if !set.is_empty() {
                by_leader.insert(leader, set);
            }
        }
        Self { by_leader }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("burns.json")
        ));
        let mut raw: HashMap<String, Vec<String>> = HashMap::new();
        for (leader, tokens) in &self.by_leader {
            let mut list: Vec<String> = tokens.iter().map(|t| format!("{t:#x}")).collect();
            list.sort();
            raw.insert(format!("{leader:#x}"), list);
        }
        fs::write(&tmp, serde_json::to_string(&raw).map_err(io::Error::other)?)?;
        fs::rename(&tmp, path)
    }

    pub fn insert(&mut self, leader: Address, token: Address) -> bool {
        if token.is_zero() {
            return false;
        }
        self.by_leader.entry(leader).or_default().insert(token)
    }

    pub fn contains(&self, leader: Address, token: Address) -> bool {
        self.by_leader
            .get(&leader)
            .is_some_and(|s| s.contains(&token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roster::{decide, LeaderCfg, Roster};
    use crate::types::{ExitMode, LeaderTrade, MinOutBasis, Route, VenueId};
    use alloy::primitives::{Address, B256, U256};

    fn trade(leader: Address, token: Address) -> LeaderTrade {
        LeaderTrade {
            tx_hash: B256::repeat_byte(0x11),
            leader,
            venue: VenueId::E492,
            token,
            amount_in: U256::from(1),
            amount_out_min: U256::from(1),
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        }
    }

    #[test]
    fn burns_path_is_sibling_of_book() {
        let state = std::path::Path::new("/var/lib/mirror/state.json");
        assert_eq!(
            crate::book::burns_path_beside_state(state),
            std::path::PathBuf::from("/var/lib/mirror/burns.json")
        );
    }

    #[test]
    fn missing_or_corrupt_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!Burns::load(None).contains(Address::repeat_byte(0xaa), Address::repeat_byte(0x11)));
        assert!(Burns::load(Some(&dir.path().join("nope.json")))
            .by_leader
            .is_empty());
        let bad = dir.path().join("burns.json");
        std::fs::write(&bad, "not-json").unwrap();
        assert!(Burns::load(Some(&bad)).by_leader.is_empty());
    }

    #[test]
    fn save_round_trip_and_keeps_removed_leader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("burns.json");
        let leader = Address::repeat_byte(0xaa);
        let token = Address::repeat_byte(0x11);
        let mut b = Burns::default();
        assert!(b.insert(leader, token));
        b.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert!(text.contains("0x1111111111111111111111111111111111111111"));
        let loaded = Burns::load(Some(&path));
        assert!(loaded.contains(leader, token));
        assert!(!loaded.contains(leader, Address::repeat_byte(0x22)));
        assert!(!loaded.contains(Address::repeat_byte(0xbb), token));
    }

    #[test]
    fn apply_burns_blocks_decide_and_forget_does_not_rewrite_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("burns.json");
        let leader = Address::repeat_byte(0xaa);
        let token = Address::repeat_byte(0x11);
        let mut b = Burns::default();
        b.insert(leader, token);
        b.save(&path).unwrap();
        let mut roster = Roster::default();
        let mut cfg = LeaderCfg::default();
        cfg.exit_mode = ExitMode::MirrorOrTimer;
        cfg.first_buy_wins = true;
        roster.upsert(leader, cfg);
        roster.apply_burns(&Burns::load(Some(&path)));
        assert_eq!(
            decide(&roster, &trade(leader, token), false, false),
            crate::roster::Decision::Skip(crate::roster::SkipReason::AlreadyHeld)
        );
        roster.forget_token(leader, token);
        assert_eq!(
            decide(&roster, &trade(leader, token), false, false),
            crate::roster::Decision::WouldFire
        );
        assert!(Burns::load(Some(&path)).contains(leader, token));
    }

    #[test]
    fn burns_zero_is_not_seen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("burns.json");
        let leader = Address::repeat_byte(0xaa);
        let mut b = Burns::default();
        assert!(!b.insert(leader, Address::ZERO));
        assert!(!b.contains(leader, Address::ZERO));
        std::fs::write(
            &path,
            r#"{"0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa":["0x0000000000000000000000000000000000000000"]}"#,
        )
        .unwrap();
        let loaded = Burns::load(Some(&path));
        assert!(!loaded.contains(leader, Address::ZERO));
        let mut roster = Roster::default();
        roster.upsert(leader, LeaderCfg::default());
        roster.apply_burns(&loaded);
        assert_eq!(
            decide(&roster, &trade(leader, Address::ZERO), false, false),
            crate::roster::Decision::WouldFire
        );
    }
}
