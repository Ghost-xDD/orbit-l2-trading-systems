# On-Chain Microstructure & Wallet Discovery Research

Scripts, Dune SQL pipelines, and methodology writeups developed while profiling deployer rings, cross-chain funding bridges, and copy-tradeable wallets on **Robinhood Chain** (`chain_id = 4663`, Arbitrum Orbit L2) and **Solana**.

> **Note on data outputs:** Raw scraped JSON/CSV/HTML wallet outputs (`out/`, `*.json`, `*.csv`, `*.html`) are intentionally excluded from git to keep the repository lightweight and avoid publishing transient wallet snapshots. Every query and pipeline can be reproduced with your own `ALCHEMY_RPC`, `DUNE_API_KEY`, or `BIRDEYE_API_KEY`.

## Directory Map

| Folder | Focus |
| :--- | :--- |
| `dune/` | 40+ Dune SQL queries (FIFO leg reconstruction, router-partitioned wallet discovery, vault clock marks, forward-return calibration) + unit-tested Python rankers (`rank.py`, `fifo_lanes.py`). |
| `rh-consistent/` | End-to-end 7-day consistent-winner discovery methodology (`METHODOLOGY.md`) solving high-MC selection bias and transfer-in PnL inflation on Robinhood Chain. |
| `sol-consistent/` | Counterpart Solana 7-day copyable wallet discovery pipeline (`METHODOLOGY_SOL.md`, `pull_sol_7d.py`, `build_sol_7d.py`). |
| `c715-rotating-desk/` | Forensics on rotating EOA treasury + LiFi / Relay cross-chain bridge hopper chains (led directly to the `desk/` crate). |
| `dafc-distributor/` & `dafc-instant-select/` | Distributor-funded hopper census and launch-selection findings (led to the `dafc/` crate). |
| `instant-deployers/` & `oneoff-deployers/` | Industrial Instant / Pons deployer clustering, wave-mode timing, and dormant-pump sleeper network mapping (led to `sniper/`, `pump/`, and `sleeper/`). |
| `gmgn-copytrade/` & `cabal-8e5b/` | Co-buy graph expansion, missed-entry latency attribution, and router fingerprint mining. |
| `idx_rank_census.py` & `v4_*.py` | Within-block transaction index (`tx_index`) race census and Uniswap V4 hook / multi-leg route surveys. |

## Running the Dune Ranker Unit Tests

```bash
cd research/dune
pytest -q
```
