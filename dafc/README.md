# dafc-hopper

Standalone hopper for **dafc distributors** on Base. The operator dashboard serves on `/`, arms manual hoppers through `/hoppers`, tracks RH and Base feed health, and copies RH Instant plus Pons v1 launches while watching Pons v2 without buying.

Third sibling of `sniper/` (Instant industrial) and `pump/` (dormant-pump). Independent package; does not import them.

## Run

```bash
cp .env.example .env
# fill SEQUENCER_FEED_WS, ALCHEMY_RPC, HOT_WALLET_KEYS, SWAPPER_V4, …
cargo run --bin dafc-hopper
```

Dashboard binds **`127.0.0.1:8082`** by default. `BASE_RPC` defaults to **`https://mainnet.base.org`**. Use your own hot-wallet keys; never reuse sniper senders or pump leaders.

## Dashboard

- `POST /hoppers` with `{ address, arm_bot }` powers the hero paste bar (`Watch & arm` / `Watch only`).
- `POST /arm`, `POST /kill`, `POST /unkill`, and `PUT /defaults` drive the operator controls.
- `GET /health`, `GET /control`, `GET /events`, `GET /positions`, and `GET /analytics/today` back the dashboard status word, wallets (full address + ETH/WETH), hot set, rail tape, and today strip.
- Base `79fc` arming feeds the same RH hot set with `chain = "base"` persistence, but never submits buys from the Base polling loop.

## Docker

Build context **must** be `dafc/` — never the repo root.

```bash
docker build -t dafc-hopper -f dafc/Dockerfile dafc/
docker volume create dafc-hopper-data
docker run --rm \
  -e SERVER_BIND=0.0.0.0:8082 \
  -p 8082:8082 \
  --mount type=volume,src=dafc-hopper-data,dst=/var/lib/dafc-hopper \
  --env-file dafc/.env \
  dafc-hopper
```

`SERVER_BIND` defaults to `127.0.0.1:8082`, which is correct for local `cargo run` but **not** for Docker: binding to container loopback is unreachable from the host even with `-p`. In containers, set `SERVER_BIND=0.0.0.0:8082`.

On AWS CodeBuild, set the source subdirectory to `dafc/`. Verify isolation before shipping:

```bash
./dafc/tests/dockerfile_isolation.sh
```

## Tests

```bash
cargo test --lib
./tests/dockerfile_isolation.sh
```
