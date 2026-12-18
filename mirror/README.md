# mirror — Sub-100ms Arbitrum Nitro Sequencer-Feed N+1 Copy Engine

Low-latency copy-trading engine for **Robinhood Chain** (`chain_id = 4663`, an Arbitrum Orbit L2 with ~100 ms blocks and FCFS ordering).

Instead of polling JSON-RPC or waiting on `eth_subscribe("newHeads")` (~30–45 ms slower), `mirror` consumes the **raw Arbitrum Nitro sequencer broadcast feed** (via a local Nitro feed relay or direct WebSocket stream), recovers sender addresses only on router-claimed payloads in parallel via `rayon`, decodes heterogeneous multi-hop DEX/router calldata without touching RPC on the hot path, and dispatches pre-signed EIP-1559 transactions over dual execution paths (`sequencer.mainnet.chain.robinhood.com` + execution RPC / BlockRazor) to land in block **N+1**.

> **Safety default:** `DeskState` boots **paused** (`state.paused = true`) unless explicitly unpaused, and refuses non-local unencrypted relay URLs (`require_local_feed_url`). Without `MIRROR_WALLET_KEY`, `mirror-detect` runs strictly in read-only / shadow-tape mode (`WouldFire`).

---

## Architecture & Hot Path (`detect_ns` p50 ≈ 351 µs)

```mermaid
flowchart LR
    Feed["Nitro Broadcast Envelope<br/>(base64 l2Msg batch)"] --> Frame["feed.rs / feed_reader.rs<br/>L2 batch unpack"]
    Frame --> Claim["recover.rs<br/>Claimed-tx filter + Rayon ECDSA"]
    Claim --> Classify["classify.rs + WarmIndex<br/>13 Venue Decoders (0 RPC)"]
    Classify --> Guards["roster.rs + phase2_guards.rs<br/>Sizing, Quorum, Dedupe, Caps"]
    Guards --> Encode["encode.rs + delegate.rs<br/>MirrorSwapper or EIP-7702 Self-Call"]
    Encode --> Send["send.rs / seq_http.rs<br/>DualPath Raw POST (N+1)"]
    Send -.-> Reconcile["reconcile.rs / mark.rs<br/>Sidecar Receipts, Approvals & Exits"]
```

### Key Subsystems (`src/`)

- **Feed & Parallel Recovery (`feed.rs`, `feed_reader.rs`, `recover.rs`, `blocks.rs`, `affinity.rs`):**
  - Unpacks raw Nitro broadcast envelopes (`sequenceNumber` + base64 `l2Msg` batch frames).
  - Filters transactions by destination/selector *before* ECDSA recovery (`recover_claimed`), running `secp256k1` sender recovery across a CPU-pinned `rayon` worker pool while pinning the hot detection loop to CPU 0.
  - Optional `blocks::run_race` races execution-RPC block heads against the feed socket and deduplicates by L2 sequence height.
- **Zero-RPC Calldata & Bytecode Grammar Decoders (`ur.rs`, `x39.rs`, `sigma.rs`, `sigma_grammar.rs`, `axiom.rs`, `gmgn.rs`, `pons.rs`, `instant.rs`, `e492.rs`, `ff49.rs`, `v2_router.rs`, `vault.rs`, `create2.rs`):**
  - Decodes Uniswap Universal Router (V2/V3/V4 multi-hop + open-delta + deadline-omitted commands), `0x39ecce49` (`x39`) hop arrays, custom bytecode VM grammars (`Sigma`, `Axiom`), GMGN routers, Pons bonding curves, and Instant launchpads purely from calldata + deterministic `CREATE2` pool derivation.
- **Execution Modes — `MirrorSwapper` vs. EIP-7702 EOA Delegation (`encode.rs`, `delegate.rs`, `wallets.rs`):**
  - **Contract Mode:** Calls `MirrorSwapper` (`validation/src/MirrorSwapper.sol`), holding quote float (`ETH`/`WETH`/`USDG`) on the swapper.
  - **EIP-7702 Delegated Self-Call Mode (`MIRROR_DELEGATE`):** After a one-time type-4 authorization (`0xef0100 || implementation`), `mirror-detect` verifies `eth_getCode(fire_eoa)` at boot and aims `execute` / `executeResolve` directly at the **fire EOA** (`to == from == tx.origin`), eliminating separate token-approval transactions and contract custody hops.
- **Exit Engines (`proportion.rs`, `mark.rs`, `timer.rs`, `min_out.rs`):**
  - Supports `packed` (atomic N+1 entry + pre-signed timed sell), `mirror_proportion` (proportional copy of leader exits + TP ladders), `mirror_or_timer`, and `timer` holds.
- **Operator Dashboard (`dash.py`):**
  - Lightweight Python HTTP UI (`127.0.0.1:8790`) reading `tape.jsonl`, `fills.jsonl`, and roster state with async PnL attribution.

---

## Quick Verification (100% Offline)

All binary calldata fixtures (`testdata/*.bin`) and 7-day golden replay tapes (`ur_e90c_7d.jsonl` with 1,343 txs and `leader_80c9_sent.jsonl` with 866 txs) are bundled so the entire decoder, sizing, nonce, and delegation test suite runs offline with zero RPC keys:

```bash
cd mirror
cargo test --lib
python3 test_dash.py
python3 scripts/simulate_fire.py --self-test
```

### Optional: Pulling Full 30-Day Replay Tapes & Receipt Oracles

To keep the repository under 25 MB, the ~135 MB 30-day multi-leader `.jsonl` corpora and receipt-oracle logs (`testdata/receipts/*.jsonl`) are not committed to git (the 30-day corpus sweep tests in `coverage.rs` and `oracle.rs` automatically activate once present on disk):

```bash
export ALCHEMY_RPC="https://robinhood-mainnet.g.alchemy.com/v2/YOUR_KEY"
python3 scripts/pull_tapes.py mirror/testdata
python3 scripts/pull_receipts.py 2fd1 mirror/testdata/leader_2fd1_30d.jsonl
cargo test --lib
```

---

## Running Shadow / Live Mode

1. Copy `.env.example` to `.env` and `roster.example.json` to `roster.json`.
2. Start a local Nitro feed relay on `127.0.0.1:9642` (see `deploy/sleeper-feed.service`) or configure `MIRROR_DIRECT_TOKEN`.
3. Run a 30-second shadow pass (no `MIRROR_WALLET_KEY` required — logs `WouldFire` decisions and latency histograms):

```bash
cargo run --release --bin mirror-detect -- live \
  --seconds 30 \
  --roster roster.json \
  --tape /tmp/mirror-tape.jsonl
```
