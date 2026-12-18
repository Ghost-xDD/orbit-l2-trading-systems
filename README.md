# Arbitrum Orbit L2 Trading Systems: From Launch Scanner to Sub-100ms Sequencer-Feed Engine

Full-stack research and execution monorepo built on **Robinhood Chain** (`chain_id = 4663`, an Arbitrum Orbit L2 with **~100 ms blocks** and FCFS ordering) and **Solana**.

This repository chronicles a complete three-stage engineering progression—starting from a `revm`-powered launch scanner, running an honest statistical post-mortem on 12,147 launches to prove why generic token scoring fails, pivoting into cross-chain deployer/bridge microstructure desks, and culminating in **`mirror`**: a sub-millisecond (`351 µs` median hot path) Arbitrum Nitro sequencer-feed N+1 copy engine with **EIP-7702 EOA delegation**.

> [!WARNING]
> **Educational & Research Software — Use at Your Own Risk.**
> Every service in this repository boots **paused / disarmed / shadow-only** by default and contains no live keys, active wallet rosters, or production endpoints. On-chain execution in illiquid markets carries extreme risk of total loss from smart-contract bugs, honeypots, slippage, and adversarial order flow. Nothing here is financial advice.

---

## System Evolution (The Three Acts)

The public chronology is three windows. Act I is July 2026, in Virginia: the `revm` scanner, then the Phantom PnL reconciliation. Act II is 1–25 August 2026: one desk per actor, including the LiFi/Relay hopper pre-arm and the Pons sleeper. Act III is 26–30 August 2026: `mirror` in `use2-az2` on the raw Nitro broadcast, the zero-RPC decoders, and EIP-7702, with fills landing in block N+1.

```mermaid
flowchart TD
    subgraph Act1["Act I — July 2026: Token Discovery"]
        R1["PoolCreated / Swap WS"] --> R2["core: In-process revm<br/>Buy → Peer Transfer → Sell Gate"]
        R2 --> R3["Launch-Block Supply Pin<br/>+ Pending Liquidity Watcher"]
        R3 --> R4["terminal: Next.js Scanner<br/>+ Telegram Bot + Postgres"]
    end

    subgraph Act2["Act II — 1–25 Aug 2026: Actor Desks"]
        D1["sniper / pump / pons-grad<br/>Industrial & Graduation Desks"]
        D2["dafc / desk<br/>Cross-Chain LiFi & Relay<br/>Bridge Hopper Pre-Arming"]
        D3["sleeper (Python + coincurve)<br/>& baton (Solana gRPC + Jito)"]
    end

    subgraph Act3["Act III — 26–30 Aug 2026: N+1 Engine"]
        M1["Arbitrum Nitro Broadcast Feed<br/>(sequenceNumber + base64 l2Msg)"] --> M2["mirror: Claimed Filter +<br/>Rayon Parallel ECDSA (~351 µs p50)"]
        M2 --> M3["13 Zero-RPC Calldata &<br/>Bytecode Grammar Decoders"]
        M3 --> M4["EIP-7702 Delegated EOA<br/>or MirrorSwapper + DualPath Send (N+1)"]
        M3 --> M5["echo-fire: Block Echo<br/>Scorer & 5-Block Timer"]
    end

    Act1 -->|"Post-mortem on 12,147 launches:<br/>token scoring saturates; actor provenance wins"| Act2
    Act2 -->|"FCFS 100ms block race:<br/>eliminate RPC lag & approval nonces"| Act3
```

---

## Repository Map

### Act III — Flagship Sequencer-Feed N+1 Engines
| Path | Stack | Description |
| :--- | :--- | :--- |
| [`mirror/`](./mirror) | Rust + Python | **Flagship N+1 copy engine.** Raw Nitro broadcast envelope parser, CPU-pinned `rayon` parallel ECDSA recovery, 13 zero-RPC router/grammar decoders (`Universal Router`, `V4`, `x39`, `Sigma`, `Axiom`, `GMGN`, `Pons`, `Instant`), DualPath send, and **EIP-7702 EOA delegation**. |
| [`echo-fire/`](./echo-fire) | Rust | Sequencer-feed multi-wallet echo scorer and automated single-bag, 5-block timer executor built on `mirror`. |

### Act II — Specialized Operator & Cross-Chain Microstructure Desks
| Path | Stack | Description |
| :--- | :--- | :--- |
| [`desk/`](./desk) | Rust (Axum/SQLite) | Tracks rotating operator treasuries and decodes **LiFi `BridgeData.receiver`** (`Permit2Proxy`) + **Relay** cross-chain bridge destinations to pre-arm fresh deployer hoppers before block 0 (`:8083`). |
| [`dafc/`](./dafc) | Rust + Solidity | Distributor-funded hopper tracker across Base and Robinhood Chain with dedicated `DafcHopperSwapperV4` (`:8082`). |
| [`sniper/`](./sniper) | Rust + Solidity | Industrial `Instant` (`pools.trade`) deployer sniper with isolated N-wallet pool and escalating exit ladders (`:8080`). |
| [`pump/`](./pump) | Rust | Dormant-pump fat-buy copier with direct sequencer broadcast (skipping `estimateGas` to save 5–6 L2 blocks) and `scalp`/`hybrid`/`trim` modes (`:8081`). |
| [`pons-grad/`](./pons-grad) | Rust | Pons V2 bonding-curve graduation (`createGraduatedPool`) detector and V4 execution desk (`:8084`). |
| [`sleeper/`](./sleeper) | Python (FastAPI) | Pons V2 dormant sleeper-copy desk consuming local Nitro feed relay; uses `coincurve` (`libsecp256k1`) for `0.128 ms/tx` ECDSA sender recovery (`:8788`). |
| [`baton/`](./baton) | Rust | Solana crossover desk: **Yellowstone gRPC** subscription $\to$ arm on DBC create $\to$ **Jito** / PumpSwap `CreatePool` buy $\to$ metronome exit & `Withdraw` flatten (`:8085`). |

### Act I — Launch Discovery, Simulation & Smart Contracts
| Path | Stack | Description |
| :--- | :--- | :--- |
| [`core/`](./core) | Rust (Tokio/revm) | Launch ingestion, in-process `revm` buy$\to$transfer$\to$sell honeypot simulator, launch-block supply pinning, pending-liquidity swap watcher, and V2/V3/V4 execution foundation. |
| [`terminal/`](./terminal) | Next.js 15 / TS | Real-time scanner table, token drill-down, paper burn-in monitor, and in-place-editing Telegram alert bot (`grammy`). |
| [`validation/`](./validation) | Solidity (Foundry) | Custom execution contracts (`MirrorSwapper.sol`, `RadarSwapperV4.sol`, `RadarSwapperV2.sol`, `RadarSwapper.sol`) and fork-test harnesses. |

### Engineering Deep-Dives & On-Chain Research
- **Engineering Reports & Specs ([`docs/`](./docs/README.md) — ~60,000 words):**
  - [`docs/EDGE-ANALYSIS.md`](./docs/EDGE-ANALYSIS.md) — Full 12,147-launch statistical post-mortem on why generic launch scoring saturates after fixing Phantom PnL.
  - [`docs/STATUS.md`](./docs/STATUS.md) & [`docs/BUGS.md`](./docs/BUGS.md) — Live-validation findings (`revm` vs. Foundry parity, one-sided LP mints, launch-block supply pinning) and production incident post-mortems.
  - [`docs/DEPLOYMENT.md`](./docs/DEPLOYMENT.md) & [`docs/COPYTRADE-OBSERVABILITY.md`](./docs/COPYTRADE-OBSERVABILITY.md) — AWS latency probes, SSM-only ops, and receipt-level telemetry.
  - [`docs/specs/`](./docs/README.md#architecture--low-latency-specs-specs) — 8 full architecture & benchmark specs covering LiFi/Relay bridge-hopper pre-arming, Ohio AZ colocation (`use2-az2`), raw Nitro TLS frame assembly (`351 µs` p50), Universal Router & Sigma bytecode grammar decoders, and EIP-7702 EOA delegation.
- **Research Pipelines ([`research/`](./research)):** 40+ Dune SQL queries, FIFO leg reconstructors, router-partitioned consistent-winner discovery methodologies (Robinhood Chain & Solana), and within-block `tx_index` census tools.

---

## Verify Locally in 60 Seconds (100% Offline)

Every crate bundles offline binary calldata fixtures and golden replay tapes so you can verify the decoders, state machines, nonces, and EIP-7702 logic **without an RPC key, database, or wallet**:

```bash
# 1. Flagship N+1 sequencer-feed engine (decoders, 7d golden UR/x39 replays, EIP-7702 delegation)
cd mirror && cargo test --lib && python3 test_dash.py && cd ..

# 2. Echo-scoring engine + historical block replay
cd echo-fire && cargo test && cd ..

# 3. Specialized Rust execution desks (offline unit suites)
for crate in core sniper pump dafc desk pons-grad baton; do
  (cd "$crate" && cargo test --lib)
done

# 4. Python Pons V2 sleeper desk
cd sleeper && pip install -e ".[dev]" && pytest -q && cd ..

# 5. Solidity swapper contracts (if Foundry is installed)
cd validation && forge build && cd ..
```

---

## License

Released under the [MIT License](./LICENSE).
