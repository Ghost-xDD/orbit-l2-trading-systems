# baton

Solana leftover DBC desk: follow a hot set, arm on DBC create, buy PumpSwap `CreatePool`, exit with `metronome`. Flatten on pool `Withdraw`.

Independent sibling package. Does not depend on `radar-core`, `instant-sniper`, `dormant-pump`, `dafc-hopper`, `desk-hopper`, or `pons-grad`.

## Before running

1. Use this box's **own `HOT_WALLET_KEY`**. Never share a key with sniper / pump / dafc / desk / pons-grad.
2. Optional `BATON_SEED` seeds the first launcher. No seed → empty hot set; dashboard still serves.
3. Boot stays **disarmed** with **dry-run on**. Arm from the dashboard when ready. Kill blocks new buys; metronome and `Withdraw` still run.
4. Do **not** deploy from this task. Boot stays **disarmed** with **dry-run on** until the operator arms.
5. Do not share this key with sniper / pump / dafc / desk / pons-grad (RH books).

The binary opens sqlite, loads the hot set (or `seed_launcher` from optional `BATON_SEED` when the db is empty), loads pin, binds the dashboard, then Yellowstone-subscribes **hot pubkeys + DBC + PumpSwap**. Hot-set change resubscribes. Stream drop reconnects and does **not** clear follow or armed. `cargo test --offline --lib` never opens Yellowstone, Jito, or mainnet sockets.

## Run

```bash
cd baton
cp .env.example .env
# Set YELLOWSTONE_ENDPOINT, RPC_URL, JITO_BLOCK_ENGINE, HOT_WALLET_KEY,
# optional BATON_SEED, DATABASE_URL, ADMIN_TOKEN
cargo run --bin baton
```

Dashboard: `http://127.0.0.1:8085` (`SERVER_BIND`, default `127.0.0.1:8085`).

Never log RPC URLs, Yellowstone tokens, Jito keys, or keypair bytes. Never print real URLs or keys here.

## Docker

Build context **must** be `baton/` — never the repo root.

```bash
docker build -t baton:latest -f baton/Dockerfile baton/
docker volume create baton-data
docker run --rm \
  -e SERVER_BIND=0.0.0.0:8085 \
  -p 8085:8085 \
  --mount type=volume,src=baton-data,dst=/var/lib/baton \
  --env-file baton/.env \
  baton:latest
```

On AWS CodeBuild, set the source subdirectory to `baton/`. Verify isolation before shipping:

```bash
./baton/tests/dockerfile_isolation.sh
```

## Tests

```bash
cd baton && cargo test --offline --lib
```
