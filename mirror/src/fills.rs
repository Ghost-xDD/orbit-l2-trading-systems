use alloy::primitives::{Address, B256};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct FillLine {
    pub ts: u64,
    pub token: Address,
    pub leader: Address,
    pub our_hash: B256,
    pub entry_delta: Option<i64>,
    pub tx_hash: Option<B256>,
}

pub fn fills_path_beside_state(state: &Path) -> PathBuf {
    state.with_file_name("fills.jsonl")
}

fn hash_key(h: B256) -> String {
    format!("{h:#x}")
}

fn existing_hashes(path: &Path) -> std::io::Result<std::collections::HashSet<String>> {
    let mut out = std::collections::HashSet::new();
    if !path.exists() {
        return Ok(out);
    }
    for line in fs::read_to_string(path)?.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(h) = v.get("our_hash").and_then(|x| x.as_str()) {
            out.insert(h.to_ascii_lowercase());
        }
    }
    Ok(out)
}

pub fn append_our_fill(path: &Path, line: &FillLine) -> std::io::Result<()> {
    let key = hash_key(line.our_hash);
    if existing_hashes(path)?.contains(&key) {
        return Ok(());
    }
    let mut obj = json!({
        "ts": line.ts,
        "token": format!("{:#x}", line.token),
        "leader": format!("{:#x}", line.leader),
        "our_hash": key,
    });
    if let Some(d) = line.entry_delta {
        obj["entry_delta"] = json!(d);
    }
    if let Some(tx) = line.tx_hash.filter(|h| *h != B256::ZERO) {
        obj["tx_hash"] = json!(format!("{tx:#x}"));
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{obj}")?;
    Ok(())
}

pub fn try_append_our_fill(path: &Path, line: &FillLine) {
    let _ = append_our_fill(path, line);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_our_fill_writes_one_line_and_dedups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fills.jsonl");
        let h = alloy::primitives::B256::repeat_byte(0xab);
        let line = FillLine {
            ts: 7,
            token: alloy::primitives::Address::repeat_byte(0x11),
            leader: alloy::primitives::Address::repeat_byte(0x22),
            our_hash: h,
            entry_delta: Some(1),
            tx_hash: None,
        };
        append_our_fill(&path, &line).unwrap();
        append_our_fill(&path, &line).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("\"entry_delta\":1"));
        assert!(text.contains(&format!("{h:#x}")));
    }

    #[test]
    fn try_append_our_fill_fail_open_when_parent_is_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("blocked");
        std::fs::write(&parent, b"x").unwrap();
        let path = parent.join("fills.jsonl");
        let line = FillLine {
            ts: 1,
            token: alloy::primitives::Address::repeat_byte(0x11),
            leader: alloy::primitives::Address::repeat_byte(0x22),
            our_hash: alloy::primitives::B256::repeat_byte(0xcd),
            entry_delta: None,
            tx_hash: None,
        };
        try_append_our_fill(&path, &line);
    }
}
