# sleeper — Pons V2 Sleeper-Copy Desk (Python + FastAPI)

Event-driven **Pons V2 bonding-curve sleeper-copy desk** for Robinhood Chain (`chain_id = 4663`).

Tracks dormant/pre-funded operator clusters ("sleepers") discovered via historical spray loops, consumes a local Arbitrum Nitro sequencer feed relay (`ws://127.0.0.1:9642/feed`), and manages shadow or live entries plus multi-stage exit lifecycles.

> **Why `coincurve` matters (`pyproject.toml`):** On a 100 ms Arbitrum Orbit chain, pure-Python ECDSA sender recovery (`eth-keys` default backend) costs **~3.99 ms per transaction** — slower than block production during active bursts. Linking `coincurve` (`libsecp256k1`) drops recovery to **~0.128 ms/tx** (~31x faster), allowing an `asyncio` Python loop to drain live Nitro frames in real time (`tools/bench_drain.py`).

## Safety Defaults

- **Shadow by default:** `SLEEPER_LIVE` defaults to `false` (records simulated raw transactions to `dry_sends` without broadcasting).
- **Loopback-only feed guard:** `require_local_feed_url` refuses to connect to non-loopback `ws://` relays.
- **Authenticated control surface:** Mutating HTTP endpoints on `127.0.0.1:8788` require `SLEEPER_CONTROL_TOKEN`.

## Quick Start & Tests

```bash
cd sleeper
python3 -m venv .venv
source .venv/bin/activate
pip install -e ".[dev]"

# Run the offline unit & replay test suite
pytest -q
```

## Running Locally

```bash
cp .env.example .env
uvicorn app:create_runtime_app --factory --host 127.0.0.1 --port 8788
```
