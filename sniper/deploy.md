# instant-sniper — deploy

Operator checklist for live Robinhood Chain deployment.

## 1. Deploy swapper

1. Deploy and fund `RadarSwapperV4` on Robinhood (reference: `contracts/RadarSwapperV4.sol`).
2. Set `SWAPPER_V4` to the deployed address.

## 2. Configure env

Required:

| Variable | Purpose |
|---|---|
| `HOT_WALLET_KEY` | Signing key for entries/exits |
| `SWAPPER_V4` | Deployed V4 swapper contract |
| `SEQUENCER_FEED_WS` | Primary launch detector (Robinhood sequencer) |
| `ALCHEMY_RPC` or `PUBLIC_RPC` | Nonce/mark reads + RPC fallback |

Optional:

| Variable | Default |
|---|---|
| `DATABASE_URL` | local: `sqlite://sniper.db`; image: `sqlite:///var/lib/instant-sniper/sniper.db` |
| `SERVER_BIND` | `127.0.0.1:8080` |
| `ADMIN_TOKEN` | unset (dashboard open) |

`SERVER_BIND` defaults to `127.0.0.1:8080`, which is correct for local `cargo run` but **not** for Docker: binding to container loopback (`127.0.0.1`) is unreachable from the host even with `-p`. In containers, set `SERVER_BIND=0.0.0.0:<port>` and map that same port with `-p host:container`.

See `.env.example` for the full list.

## 3. Build image (sniper only)

Build context **must** be `sniper/` — never the repo root (avoids compiling `radar-core`).

```bash
docker build -f sniper/Dockerfile sniper/
```

On AWS CodeBuild, set the source subdirectory to `sniper/` and use the same Dockerfile path. The image contains only the `instant-sniper` binary.

Verify isolation before shipping:

```bash
./sniper/tests/dockerfile_isolation.sh
```

## 4. Run and arm

```bash
docker volume create instant-sniper-data
docker run --rm \
  -e SERVER_BIND=0.0.0.0:8090 \
  -p 8090:8090 \
  --mount type=volume,src=instant-sniper-data,dst=/var/lib/instant-sniper \
  --env-file sniper/.env \
  <image>
```

Named volumes are preferred because Docker initializes ownership from `/var/lib/instant-sniper` in the image. If an EBS or host path must be bind-mounted, make it writable by the image's `sniper` UID/GID before starting:

```bash
SNIPER_UID=$(docker run --rm --entrypoint id <image> -u)
SNIPER_GID=$(docker run --rm --entrypoint id <image> -g)
mkdir -p ./instant-sniper-data
sudo chown "$SNIPER_UID:$SNIPER_GID" ./instant-sniper-data

docker run --rm \
  -e SERVER_BIND=0.0.0.0:8090 \
  -p 8090:8090 \
  --mount type=bind,src="$(pwd)/instant-sniper-data",dst=/var/lib/instant-sniper \
  --env-file sniper/.env \
  <image>
```

1. Open the dashboard at `http://localhost:8090/` (must match `SERVER_BIND` and `-p`).
2. Add watched sender addresses and per-sender buy size / exit profile.
   Set each sender's **mode** (`scalp` for low-migration Instant dumpers, `runner` for high-migration names).
3. Set gas gwei knobs if needed.
4. **Arm** when ready (disarm blocks new entries; kill switch blocks all sends).

On restart, open positions are recovered automatically from SQLite before watching resumes.

For EC2, use a named volume backed by persistent Docker storage, or bind-mount the EBS host path after assigning it the image UID/GID as above. Do not run live with an anonymous/ephemeral volume.

`SWAPPER_V4` must be exclusive to this process. Sell reconciliation uses the swapper's token and native-balance deltas; owner sweeps or external transfers during an exit make those deltas inconclusive.

An ambiguous broadcast freezes strategy execution as `nonce_stuck`. Pending exits reconcile their receipt plus swapper balances before releasing the guard. Other ambiguous sends are checked under the execution send lock using the chain pending nonce and, when known, the transaction hash. A consumed nonce advances safely; a known absent transaction reuses the same nonce for replacement. An ambiguous broadcast without a hash remains frozen until the chain pending nonce advances; restart/operator investigation may be required. Never bypass this state by manually allocating a higher nonce.
