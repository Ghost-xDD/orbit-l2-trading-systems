use crate::detect::OpenBook;
use crate::inventory::{InventoryBook, InventoryRow};
use crate::types::Position;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

/// Full-parse ceiling. Larger files stream-stop at root `"inventory"`.
pub const BOOK_FULL_LOAD_MAX: u64 = 1_048_576;

/// Sibling of `state.json`. Never written on the detect-worker WouldFire path.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BookState {
    pub next_nonce: u64,
    #[serde(default)]
    pub positions: Vec<Position>,
    #[serde(default)]
    pub inventory: Vec<InventoryRow>,
}

impl BookState {
    pub fn from_live(next_nonce: u64, open: &OpenBook, inventory: &InventoryBook) -> Self {
        let pairs: Vec<_> = open.positions.iter().map(|p| (p.leader, p.token)).collect();
        Self {
            next_nonce,
            positions: open.positions.clone(),
            inventory: inventory.snapshot_pairs(&pairs),
        }
    }

    /// Prune live inventory to open bags, then snapshot. Caller must drop locks before `save`.
    pub fn capture(next_nonce: u64, open: &OpenBook, inventory: &mut InventoryBook) -> Self {
        let pairs: Vec<_> = open.positions.iter().map(|p| (p.leader, p.token)).collect();
        inventory.retain_pairs(&pairs);
        Self::from_live(next_nonce, open, inventory)
    }

    pub fn into_live(self) -> (u64, OpenBook, InventoryBook) {
        (
            self.next_nonce,
            OpenBook {
                positions: self.positions,
            },
            InventoryBook::restore(self.inventory),
        )
    }

    fn prune_inventory_to_positions(&mut self) {
        let keep: std::collections::HashSet<_> =
            self.positions.iter().map(|p| (p.leader, p.token)).collect();
        self.inventory
            .retain(|row| keep.contains(&(row.leader, row.token)));
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let len = file.metadata()?.len();
        if len <= BOOK_FULL_LOAD_MAX {
            let mut buf = Vec::with_capacity(len as usize);
            file.read_to_end(&mut buf)?;
            let mut loaded: Self = serde_json::from_slice(&buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            loaded.prune_inventory_to_positions();
            return Ok(loaded);
        }
        load_skipping_inventory(file)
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
                .unwrap_or("book.json")
        ));
        fs::write(
            &tmp,
            serde_json::to_string(self)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        )?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

fn load_skipping_inventory(mut file: File) -> io::Result<BookState> {
    let mut buf = Vec::with_capacity(64 * 1024);
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(cut) = root_key_cut(&buf, b"inventory") {
            buf.truncate(cut);
            while matches!(buf.last(), Some(b' ' | b'\n' | b'\r' | b'\t' | b',')) {
                buf.pop();
            }
            buf.push(b'}');
            let mut loaded: BookState = serde_json::from_slice(&buf)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            loaded.inventory.clear();
            loaded.prune_inventory_to_positions();
            return Ok(loaded);
        }
        if buf.len() > 8 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "book.json header exceeded 8MiB before inventory key",
            ));
        }
    }
    let mut loaded: BookState =
        serde_json::from_slice(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    loaded.prune_inventory_to_positions();
    Ok(loaded)
}

/// Byte offset of the comma (or key quote if first) that starts root key `want`.
fn root_key_cut(buf: &[u8], want: &[u8]) -> Option<usize> {
    let mut depth: i32 = 0;
    let mut in_string = false;
    let mut escape = false;
    let mut expect_key = false;
    let mut i = 0;
    while i < buf.len() {
        let b = buf[i];
        if in_string {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'{' | b'[' => {
                depth += 1;
                expect_key = b == b'{' && depth == 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                expect_key = false;
            }
            b',' => {
                if depth == 1 {
                    expect_key = true;
                }
            }
            b'"' if expect_key && depth == 1 => {
                let key_at = i;
                i += 1;
                let start = i;
                while i < buf.len() {
                    let c = buf[i];
                    if escape {
                        escape = false;
                    } else if c == b'\\' {
                        escape = true;
                    } else if c == b'"' {
                        let key = &buf[start..i];
                        if key == want {
                            let mut cut = key_at;
                            while cut > 0 && matches!(buf[cut - 1], b' ' | b'\n' | b'\r' | b'\t') {
                                cut -= 1;
                            }
                            if cut > 0 && buf[cut - 1] == b',' {
                                cut -= 1;
                            }
                            return Some(cut);
                        }
                        expect_key = false;
                        in_string = false;
                        break;
                    }
                    i += 1;
                }
                if i >= buf.len() {
                    return None;
                }
            }
            b'"' => in_string = true,
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn book_path_beside_state(state: &Path) -> std::path::PathBuf {
    state.with_file_name("book.json")
}

pub fn balances_path_beside_state(state: &Path) -> std::path::PathBuf {
    state.with_file_name("balances.json")
}

pub fn burns_path_beside_state(state: &Path) -> std::path::PathBuf {
    state.with_file_name("burns.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::OpenBook;
    use crate::inventory::InventoryBook;
    use crate::types::{ExitMode, LeaderTrade, MinOutBasis, Route, VenueId, USDG};
    use alloy::primitives::{Address, B256, U256};

    #[test]
    fn round_trip_skips_instants() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.json");
        let pos = Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(50),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorProportion,
            sold: U256::from(10),
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: Some(1),
            entry_delta: Some(1),
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: Some(std::time::Instant::now()),
            seen_at: Some(std::time::Instant::now()),
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        let book = BookState {
            next_nonce: 20,
            positions: vec![pos],
            inventory: vec![InventoryRow {
                leader: Address::repeat_byte(0xaa),
                token: Address::repeat_byte(0x11),
                received: U256::from(100),
                sold: U256::from(10),
                receipt_resolved: true,
                needs_raise: false,
            }],
        };
        book.save(&path).unwrap();
        let loaded = BookState::load(&path).unwrap();
        assert_eq!(loaded.next_nonce, 20);
        assert_eq!(loaded.positions[0].amount, U256::from(50));
        assert_eq!(loaded.positions[0].sold, U256::from(10));
        assert!(loaded.positions[0].broadcast_at.is_none());
        assert!(loaded.positions[0].seen_at.is_none());
        assert_eq!(loaded.inventory[0].received, U256::from(100));
    }

    #[test]
    fn missing_pending_fills_deserializes_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.json");
        let pos = Position {
            token: Address::repeat_byte(0x11),
            amount: U256::from(10),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorProportion,
            sold: U256::ZERO,
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: vec![alloy::primitives::B256::repeat_byte(0xab)],
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: None,
            entry_delta: None,
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        };
        BookState {
            next_nonce: 1,
            positions: vec![pos],
            inventory: vec![],
        }
        .save(&path)
        .unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        v["positions"][0]
            .as_object_mut()
            .unwrap()
            .remove("pending_fills");
        v["positions"][0]
            .as_object_mut()
            .unwrap()
            .remove("pending_exit");
        v["positions"][0]
            .as_object_mut()
            .unwrap()
            .remove("pending_exit_close");
        v["positions"][0]
            .as_object_mut()
            .unwrap()
            .remove("rejected_max_fee_wei");
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        let loaded = BookState::load(&path).unwrap();
        assert!(loaded.positions[0].pending_fills.is_empty());
        assert!(loaded.positions[0].pending_exit.is_none());
        assert!(!loaded.positions[0].pending_exit_close);
        assert_eq!(loaded.positions[0].rejected_max_fee_wei, 0);
        assert_eq!(loaded.positions[0].cost, U256::ZERO);
        assert_eq!(loaded.positions[0].tp_bps, None);
        assert!(!loaded.positions[0].mark_disarmed);
    }

    #[test]
    fn missing_lane_keys_deserialize_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.json");
        BookState {
            next_nonce: 1,
            positions: vec![sample_pos(Address::repeat_byte(0x11))],
            inventory: vec![],
        }
        .save(&path)
        .unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let obj = v["positions"][0].as_object_mut().unwrap();
        for k in [
            "cost",
            "tp_bps",
            "sl_bps",
            "sell_after_blocks",
            "delayed_sell",
            "mark_disarmed",
        ] {
            obj.remove(k);
        }
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        let loaded = BookState::load(&path).unwrap();
        assert_eq!(loaded.positions[0].cost, U256::ZERO);
        assert_eq!(loaded.positions[0].tp_bps, None);
        assert_eq!(loaded.positions[0].sl_bps, None);
        assert_eq!(loaded.positions[0].sell_after_blocks, None);
        assert!(loaded.positions[0].delayed_sell.is_none());
        assert!(!loaded.positions[0].mark_disarmed);
    }

    #[test]
    fn missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = BookState::load(&dir.path().join("book.json")).unwrap();
        assert_eq!(loaded.next_nonce, 0);
        assert!(loaded.positions.is_empty());
    }

    #[test]
    fn balances_path_is_sibling_of_state() {
        let state = Path::new("/var/lib/mirror/state.json");
        assert_eq!(
            balances_path_beside_state(state),
            Path::new("/var/lib/mirror/balances.json")
        );
    }

    fn sample_pos(token: Address) -> Position {
        Position {
            token,
            amount: U256::from(50),
            funding_asset: USDG,
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            venue: VenueId::E492,
            leader: Address::repeat_byte(0xaa),
            exit_mode: ExitMode::MirrorProportion,
            sold: U256::from(10),
            carry: U256::ZERO,
            fill_known: true,
            claimed: false,
            pending: None,
            wallet_index: 0,
            our_hash: None,
            pending_fills: Vec::new(),
            adds_landed: 0,
            pending_exit: None,
            pending_exit_close: false,
            rejected_max_fee_wei: 0,
            leader_block: Some(1),
            entry_delta: Some(1),
            hold_secs: 24,
            exit_min_out: U256::from(1),
            outstanding: Vec::new(),
            exit_reverts: 0,
            settled_block: None,
            broadcast_at: None,
            seen_at: None,
            cost: U256::ZERO,
            tp_bps: None,
            sl_bps: None,
            sell_after_blocks: None,
            delayed_sell: None,
            mark_disarmed: false,
            tps: Vec::new(),
            tp_done: 0,
            pending_tp: false,
        }
    }

    fn seed_inv(book: &mut InventoryBook, token: Address, received: u64) {
        book.observe_exact(&LeaderTrade {
            tx_hash: B256::repeat_byte(0x01),
            leader: Address::repeat_byte(0xaa),
            venue: VenueId::E492,
            token,
            amount_in: U256::from(100),
            amount_out_min: U256::from(received),
            route: Route::Direct {
                to: Address::repeat_byte(0x04),
                selector: [0; 4],
            },
            min_out_basis: MinOutBasis::Implied,
            is_sell: false,
            unknown_cmd: 0,
        });
    }

    #[test]
    fn from_live_persists_only_open_bag_inventory() {
        let kept = Address::repeat_byte(0x11);
        let junk = Address::repeat_byte(0x22);
        let open = OpenBook {
            positions: vec![sample_pos(kept)],
        };
        let mut inv = InventoryBook::default();
        seed_inv(&mut inv, kept, 80);
        seed_inv(&mut inv, junk, 40);
        let book = BookState::from_live(9, &open, &inv);
        assert_eq!(book.inventory.len(), 1);
        assert_eq!(book.inventory[0].token, kept);
        assert!(inv.get(Address::repeat_byte(0xaa), junk).is_some());
        let _ = BookState::capture(9, &open, &mut inv);
        assert!(inv.get(Address::repeat_byte(0xaa), kept).is_some());
        assert!(inv.get(Address::repeat_byte(0xaa), junk).is_none());
    }

    #[test]
    fn save_writes_nonce_then_positions_then_inventory() {
        let book = BookState {
            next_nonce: 3,
            positions: vec![sample_pos(Address::repeat_byte(0x11))],
            inventory: vec![InventoryRow {
                leader: Address::repeat_byte(0xaa),
                token: Address::repeat_byte(0x11),
                received: U256::from(1),
                sold: U256::ZERO,
                receipt_resolved: false,
                needs_raise: false,
            }],
        };
        let raw = serde_json::to_string(&book).unwrap();
        let nonce = raw.find("\"next_nonce\"").unwrap();
        let pos = raw.find("\"positions\"").unwrap();
        let inv = raw.find("\"inventory\"").unwrap();
        assert!(nonce < pos && pos < inv, "{raw}");
    }

    #[test]
    fn load_skips_huge_trailing_inventory_array() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.json");
        let header = BookState {
            next_nonce: 1121,
            positions: vec![sample_pos(Address::repeat_byte(0x11))],
            inventory: vec![],
        };
        let mut raw = serde_json::to_string(&header).unwrap();
        assert!(raw.ends_with("[]}"), "{raw}");
        raw.truncate(raw.len() - 2);
        let junk = serde_json::to_string(&InventoryRow {
            leader: Address::repeat_byte(0xbb),
            token: Address::repeat_byte(0xcc),
            received: U256::from(1),
            sold: U256::ZERO,
            receipt_resolved: false,
            needs_raise: false,
        })
        .unwrap();
        while raw.len() as u64 <= BOOK_FULL_LOAD_MAX + 4096 {
            if !raw.ends_with('[') {
                raw.push(',');
            }
            raw.push_str(&junk);
        }
        raw.push_str("]}");
        assert!(raw.len() as u64 > BOOK_FULL_LOAD_MAX);
        std::fs::write(&path, raw.as_bytes()).unwrap();
        let loaded = BookState::load(&path).unwrap();
        assert_eq!(loaded.next_nonce, 1121);
        assert_eq!(loaded.positions.len(), 1);
        assert!(loaded.inventory.is_empty());
    }

    #[test]
    fn load_small_file_keeps_matching_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.json");
        let book = BookState {
            next_nonce: 4,
            positions: vec![sample_pos(Address::repeat_byte(0x11))],
            inventory: vec![
                InventoryRow {
                    leader: Address::repeat_byte(0xaa),
                    token: Address::repeat_byte(0x11),
                    received: U256::from(80),
                    sold: U256::from(10),
                    receipt_resolved: true,
                    needs_raise: false,
                },
                InventoryRow {
                    leader: Address::repeat_byte(0xaa),
                    token: Address::repeat_byte(0x22),
                    received: U256::from(1),
                    sold: U256::ZERO,
                    receipt_resolved: false,
                    needs_raise: false,
                },
            ],
        };
        book.save(&path).unwrap();
        let loaded = BookState::load(&path).unwrap();
        assert_eq!(loaded.inventory.len(), 1);
        assert_eq!(loaded.inventory[0].received, U256::from(80));
    }

    #[test]
    fn root_key_cut_finds_inventory_after_positions() {
        let buf = br#"{"next_nonce":1,"positions":[],"inventory":[]}"#;
        let cut = root_key_cut(buf, b"inventory").unwrap();
        assert_eq!(&buf[..cut], br#"{"next_nonce":1,"positions":[]"#);
        assert!(root_key_cut(br#"{"next_nonce":1,"positions":[]"#, b"inventory").is_none());
    }
}
