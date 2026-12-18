# echo-fire — Sequencer-Feed Echo Scoring & Fixed-Horizon Execution

Sibling Rust engine built on top of [`mirror`](../mirror) that detects **isolated prints and multi-wallet echoes** directly off the Robinhood Chain (`chain_id = 4663`) sequencer feed, ranks candidate pools that clear liquidity gates, and executes a single-bag, 5-block timed hold through `MirrorSwapper`.

> **Safety default:** `echo-fire` runs in shadow mode unless `ECHO_LIVE=1` is explicitly exported alongside wallet & swapper credentials.

## What It Does

1. **Feed Decoding (`engine.rs`, `live.rs`):** Reuses `mirror`'s Nitro broadcast-frame unpacker, router decoders, and DualPath sender while maintaining per-pool last-swap liquidity and block-level echo counts.
2. **Scoring & Presets (`presets.rs`, `clip.rs`):** Scores isolated prints vs. follow-on echoes, enforces one open bag at a time, and schedules deterministic 5-block timer exits.
3. **Live Scoreboard (`page.rs`, `src/bin/echo-fire.rs`):** Serves an embedded live HTML card UI on `ECHO_BIND` (default `127.0.0.1:8787`) and persists tape events to `ECHO_TAPE`.

## Verification (Offline Tests)

Includes unit tests and a historical block-replay regression test (`tests/replay.rs` against `fixtures/w44-replay.json`):

```bash
cd echo-fire
cargo test
```

## Run

```bash
cd echo-fire
cp .env.example .env
cargo run --release --bin echo-fire
```
