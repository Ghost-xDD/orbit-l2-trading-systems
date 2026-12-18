# Engineering Documentation & Architecture Specs

Full technical post-mortems, empirical benchmarks, and architecture design documents behind **Memecoin Radar** (`core/`), the specialized microstructure desks (`desk/`, `sleeper/`, `sniper/`, `pump/`, `dafc/`, `pons-grad/`, `baton/`), and **`mirror`** (`mirror/`, `echo-fire/`).

The docs follow the same three acts as the write-up:

- **Act I, July 2026.** Virginia. Launch scanner, pending-liquidity watcher, launch-block supply pin, Phantom PnL. `STATUS.md`, `EDGE-ANALYSIS.md`, `BUGS.md`, `DEPLOYMENT.md`.
- **Act II, 1–25 August 2026.** Isolated desks and LiFi/Relay hopper pre-arming. Specs 01 and 02.
- **Act III, 26–30 August 2026.** `mirror` in `use2-az2` on the raw Nitro broadcast, zero-RPC decoders, EIP-7702. Fills land in block N+1. Specs 03 through 08.

> All production IP addresses, AWS instance/account IDs, API keys, and personal wallet/contract addresses have been sanitized.

---

## Core Engineering Reports & Post-Mortems

| Document | Lines | Summary |
| :--- | :---: | :--- |
| [`EDGE-ANALYSIS.md`](./EDGE-ANALYSIS.md) | 1,112 | Statistical audit of **12,147 launches** and **221 live trades** after fixing Phantom PnL: feature saturation (`top10_pct`, `haircut_bps`), sub-$5k MC negative EV (`-0.566 WETH`, $p \approx 9 \times 10^{-12}$), and why deployer provenance beats token scoring. |
| [`STATUS.md`](./STATUS.md) | 823 | Live-validation findings on Robinhood Chain: `revm` vs. Foundry parity (`~198 bps` baseline haircut), one-sided 0-WETH LP mints, launch-block `pool_supply_pct` pinning (`87%` vs `13%`), and scoring calibration. |
| [`BUGS.md`](./BUGS.md) | 660 | Production incident log: `rug_liquidity` false-positive early exits, escalating slippage rungs (`Slippage()` -> `10000 bps`), Phantom PnL attribution (`55%` -> `42.5%`), and Uniswap V4 `WrappedError` inner-selector scanning. |
| [`DEPLOYMENT.md`](./DEPLOYMENT.md) | 369 | AWS region/AZ latency probes (`us-east-1` `3.81 ms` Alchemy TCP), Docker Compose co-located Postgres, SSM-only administration, and liveness-aware `/health` checks. |
| [`COPYTRADE-OBSERVABILITY.md`](./COPYTRADE-OBSERVABILITY.md) | 224 | Copy-trade telemetry schema, leader-to-fill latency attribution, and on-chain receipt reconciliation. |

---

## Architecture & Low-Latency Specs (`specs/`)

| Spec | Act | Summary |
| :--- | :--- | :--- |
| [`01-rotating-desk-bridge-hopper.md`](./specs/01-rotating-desk-bridge-hopper.md) | II, 13 Aug | Unwrapping LiFi `BridgeData.receiver` (`Permit2Proxy`) and Relay bridge payloads to pre-arm rotating deployer hoppers before block 0 (`desk/`). |
| [`02-pons-sleeper-copy-desk.md`](./specs/02-pons-sleeper-copy-desk.md) | II, 22 Aug | Pons V2 sleeper-copy desk architecture on a local Nitro feed relay (`sleeper/`). |
| [`03-mirror-n1-copytrade-architecture.md`](./specs/03-mirror-n1-copytrade-architecture.md) | III, 30 Aug | Core `mirror` N+1 architecture: hot-path isolation, zero-RPC decoding, `WalletPool` nonces, and DualPath send. |
| [`04-universal-router-decoder.md`](./specs/04-universal-router-decoder.md) | III, 28 Aug | Deterministic Universal Router V2/V3/V4 command decoding and `CREATE2` pool derivation. |
| [`05-ohio-colocation-n1-latency.md`](./specs/05-ohio-colocation-n1-latency.md) | III, 26 Aug | Virginia `N+2`/`N+3` scoreboard, then the Ohio cutover onto the raw Nitro broadcast. Alchemy `newHeads` sits 31 ms behind that feed. |
| [`06-sigma-bytecode-grammar-decoder.md`](./specs/06-sigma-bytecode-grammar-decoder.md) | III, 28 Aug | Reverse-engineered `Sigma` router command-stream grammar and receipt-oracle verification. |
| [`07-nitro-direct-frame-assembly.md`](./specs/07-nitro-direct-frame-assembly.md) | III, 26 Aug | Raw TLS record timing on Nitro broadcast frames (`25-56 µs` `<16 KB`, `0.9-2.1 ms` CWND stall), `rayon` `recover_claimed()` (`351 µs` p50 `detect_ns`), and the `use2-az2` move (`0.22 ms` feeder TCP). Graded book: 38 of 40 fills at N+1. |
| [`08-eip7702-eoa-delegation.md`](./specs/08-eip7702-eoa-delegation.md) | III, 29 Aug | Type-4 EIP-7702 EOA delegation (`0xef0100 \|\| MirrorSwapper`) so live fires are type-2 self-calls, with no `ERC20.approve()` nonce and no custody hop. |
