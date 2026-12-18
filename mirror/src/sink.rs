//! One thread owns every file the engine writes. The recv loop, send thread and
//! exit sidecar only `push`; nothing they do can wait on a disk.
//!
//! The channel is unbounded on purpose: a slow disk must back up memory on this
//! thread, never a frame on the fire path. Rows from one thread stay in order.

use crate::replay::write_tape_jsonl;
use crate::state::DeskState;
use crate::tape::TapeRow;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;

enum IoMsg {
    Rows(Vec<TapeRow>),
    State(DeskState),
}

/// Cheap to clone. `push` never blocks and never touches a file.
#[derive(Clone)]
pub struct IoSink {
    tx: Option<Sender<IoMsg>>,
}

impl IoSink {
    /// No tape, no state file. Every push is a no-op.
    pub fn disabled() -> Self {
        Self { tx: None }
    }

    pub fn tape(&self, row: TapeRow) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(IoMsg::Rows(vec![row]));
        }
    }

    pub fn tape_all(&self, rows: Vec<TapeRow>) {
        if rows.is_empty() {
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(IoMsg::Rows(rows));
        }
    }

    pub fn state(&self, state: &DeskState) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(IoMsg::State(state.clone()));
        }
    }
}

/// Spawn the writer. Returns the sink and the thread handle; the thread exits
/// once every `IoSink` clone is dropped and the queue is drained.
pub fn spawn_io(
    tape_path: Option<&Path>,
    state_path: Option<&Path>,
) -> io::Result<(IoSink, JoinHandle<()>)> {
    let tape: Option<BufWriter<File>> = match tape_path {
        Some(p) => Some(BufWriter::new(
            OpenOptions::new().create(true).append(true).open(p)?,
        )),
        None => None,
    };
    let state_path: Option<PathBuf> = state_path.map(Path::to_path_buf);
    let (tx, rx) = mpsc::channel::<IoMsg>();
    let handle = std::thread::spawn(move || {
        let mut tape = tape;
        while let Ok(msg) = rx.recv() {
            match msg {
                IoMsg::Rows(rows) => {
                    if let Some(w) = tape.as_mut() {
                        let _ = write_tape_jsonl(&rows, &mut *w);
                        let _ = w.flush();
                    }
                }
                IoMsg::State(mut state) => {
                    if let Some(p) = &state_path {
                        let _ = state.save(p);
                    }
                }
            }
        }
        if let Some(w) = tape.as_mut() {
            let _ = w.flush();
        }
    });
    Ok((IoSink { tx: Some(tx) }, handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roster::Decision;
    use crate::types::FeedTx;
    use alloy::primitives::{Address, B256};

    fn row(tag: u8, n: u64) -> TapeRow {
        let mut b = [0u8; 32];
        b[0] = tag;
        b[24..].copy_from_slice(&n.to_be_bytes());
        TapeRow::miss(
            &FeedTx {
                tx_hash: B256::from(b),
                from: Address::ZERO,
                to: Address::ZERO,
                value: Default::default(),
                input: Default::default(),
            },
            &Decision::WouldFire,
        )
    }

    #[test]
    fn rows_from_three_threads_land_in_per_thread_order() {
        let dir = tempfile::tempdir().unwrap();
        let tape = dir.path().join("tape.jsonl");
        let (sink, handle) = spawn_io(Some(&tape), None).unwrap();
        let mut joins = Vec::new();
        for tag in 1u8..=3 {
            let s = sink.clone();
            joins.push(std::thread::spawn(move || {
                for n in 0..200u64 {
                    s.tape(row(tag, n));
                }
            }));
        }
        for j in joins {
            j.join().unwrap();
        }
        drop(sink);
        handle.join().unwrap();
        let text = std::fs::read_to_string(&tape).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 600);
        for tag in 1u8..=3 {
            let prefix = format!("\"tx_hash\":\"0x{tag:02x}");
            let mut expect = 0u64;
            for l in &lines {
                if l.contains(&prefix) {
                    let want = format!("{:016x}\"", expect);
                    assert!(
                        l.contains(&want),
                        "thread {tag} out of order at {expect}: {l}"
                    );
                    expect += 1;
                }
            }
            assert_eq!(expect, 200);
        }
    }

    #[test]
    fn push_does_not_block_while_writer_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let tape = dir.path().join("tape.jsonl");
        let (sink, handle) = spawn_io(Some(&tape), None).unwrap();
        let t0 = std::time::Instant::now();
        let big: Vec<TapeRow> = (0..20_000u64).map(|n| row(9, n)).collect();
        sink.tape_all(big);
        for n in 0..1000u64 {
            sink.tape(row(1, n));
        }
        let pushed_in = t0.elapsed();
        drop(sink);
        handle.join().unwrap();
        assert!(
            pushed_in < std::time::Duration::from_millis(200),
            "push must not wait on the writer: {pushed_in:?}"
        );
        let text = std::fs::read_to_string(&tape).unwrap();
        assert_eq!(text.lines().count(), 21_000);
    }

    #[test]
    fn state_snapshot_is_saved_by_the_io_thread() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("state.json");
        let (sink, handle) = spawn_io(None, Some(&state_path)).unwrap();
        let mut s = DeskState::new();
        s.paused = false;
        s.shadow = false;
        s.mark_seen(B256::repeat_byte(0x42));
        sink.state(&s);
        drop(sink);
        handle.join().unwrap();
        let loaded = DeskState::load(&state_path).unwrap();
        assert!(!loaded.paused && !loaded.shadow);
        assert!(loaded.seen.contains(&B256::repeat_byte(0x42)));
    }

    #[test]
    fn disabled_sink_swallows_everything() {
        let sink = IoSink::disabled();
        sink.tape(row(1, 1));
        sink.tape_all(vec![row(1, 2)]);
        sink.state(&DeskState::new());
    }

    #[test]
    fn engine_threads_do_not_own_the_tape_file() {
        let bin = include_str!("bin/mirror-detect.rs");
        let worker = bin
            .split("let worker = std::thread::spawn")
            .nth(1)
            .expect("worker")
            .split("WorkerOut {")
            .next()
            .expect("worker end");
        for needle in [
            "BufWriter<File>",
            "write_tape_jsonl",
            ".flush()",
            "OpenOptions",
        ] {
            assert!(
                !worker.contains(needle),
                "engine threads must push to IoSink, not write the tape: {needle}"
            );
        }
    }
}
