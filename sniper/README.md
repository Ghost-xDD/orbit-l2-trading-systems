# instant-sniper

Standalone low-latency `pools_trade_instant` launch sniper for Robinhood Chain.

This package is **independent** of `radar-core` (`core/`). The Docker image builds only from this directory.

## Local development

```bash
cd sniper
cp .env.example .env
cargo build
cargo run --bin instant-sniper
```

`instant-sniper` is live-only. Before `cargo run`, set:

- `HOT_WALLET_KEY`
- `SWAPPER_V4`
- one RPC for nonce/mark reads: `ALCHEMY_RPC` or `PUBLIC_RPC`

On boot the binary will:

1. load env config
2. connect/migrate sqlite
3. restore runtime state
4. recover open positions
5. start launch watching, entry handling, the Axum dashboard/API, and the 60s day-rollover ticker

The dashboard/API binds to `SERVER_BIND` (default `127.0.0.1:8080`).

## Docker (local)

```bash
docker build -t instant-sniper:latest -f sniper/Dockerfile sniper/
docker volume create instant-sniper-data
docker run --rm \
  -e SERVER_BIND=0.0.0.0:8090 \
  -p 8090:8090 \
  --mount type=volume,src=instant-sniper-data,dst=/var/lib/instant-sniper \
  --env-file sniper/.env \
  instant-sniper:latest
```

Build context must be `sniper/` — never the repo root (avoids compiling `core`).

In Docker, override the default `127.0.0.1:8080` bind with `SERVER_BIND=0.0.0.0:8090` (or another port) and publish the same port with `-p`. Container loopback is not reachable from the host.
The image defaults `DATABASE_URL` to `sqlite:///var/lib/instant-sniper/sniper.db`; always mount that directory so open positions and pending exits survive replacement.
A named volume is preferred because Docker initializes it with the image directory's ownership. For a bind mount, first match the host directory to the image's non-root user:

```bash
SNIPER_UID=$(docker run --rm --entrypoint id instant-sniper:latest -u)
SNIPER_GID=$(docker run --rm --entrypoint id instant-sniper:latest -g)
mkdir -p ./instant-sniper-data
sudo chown "$SNIPER_UID:$SNIPER_GID" ./instant-sniper-data
# Then use:
# --mount type=bind,src="$(pwd)/instant-sniper-data",dst=/var/lib/instant-sniper
```

## AWS build

Sniper images must be built from the `sniper/` subdirectory only. Do **not** use the `core/Dockerfile` or a repo-root build context.

**CodeBuild / ECR (recommended):**

```bash
# From repo root — note context is sniper/, not .
docker build -t instant-sniper:latest -f sniper/Dockerfile sniper/

# Push to ECR (replace account/region/repo)
aws ecr get-login-password --region us-east-1 | docker login --username AWS --password-stdin <account>.dkr.ecr.us-east-1.amazonaws.com
docker tag instant-sniper:latest <account>.dkr.ecr.us-east-1.amazonaws.com/instant-sniper:latest
docker push <account>.dkr.ecr.us-east-1.amazonaws.com/instant-sniper:latest
```

**CodeBuild project settings:**

| Setting | Value |
|---|---|
| Source subdirectory | `sniper/` |
| Dockerfile | `Dockerfile` (relative to subdirectory) |
| Build command | `docker build -t $IMAGE_REPO_NAME:$IMAGE_TAG .` |

The resulting image contains only `/usr/local/bin/instant-sniper` — no `radar-core` or `resim_plan` binaries.

## Exit modes

Each watched sender has a **mode** (dashboard dropdown). Named modes overwrite that sender's exit profile. Open positions keep the profile snapshotted at entry.

| Mode | Use when (GMGN migrated % heuristic) | TP1 | Max hold | TP1 timeout |
|---|---|---|---|---|
| `scalp` | ≲50% / early dumps | 70% @ +18% | 2m | 90s flatten |
| `trim` | mixed / grind | 40/20/15 @ +15/+25/+40 | 10m | — |
| `hybrid` | default / unknown | 70% @ +18% | 8m | 90s flatten |
| `runner` | ≳80–90% / higher-MC habit | 30% @ +19% then 25% @ +73% | 30m | — |

New senders default to `hybrid`. Existing senders stay `custom` until you pick a mode. Manual flat always works.

## Operator

Hubs are auto-watched on boot. Until the next hub drip, paste day-0 addresses:

- Paste `0x7537f316cbe6157e4cdaf869b7a2992291253999` until the next ≥8 ETH drip. Do not paste pumpers.

## Deploy

See [deploy.md](./deploy.md) for the full operator checklist (swapper deploy, env, run, arm).

## Isolation check

```bash
./sniper/tests/dockerfile_isolation.sh
```
