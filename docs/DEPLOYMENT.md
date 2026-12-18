# Deployment (live on AWS)

This documents the deployment decision for running the stack somewhere other than a
laptop, and the resulting infrastructure. **This is live, not just a plan** — see
"Status" below for what's actually provisioned and running.

## Decision: AWS, not a generic PaaS

Robinhood Chain's sequencer is centralized and **hosted on AWS**. Alchemy — the
recommended (and currently used) RPC/WS provider — is itself AWS-native. That's the
whole argument: for a bot whose value is reacting fast to on-chain events, the network
hop from compute to RPC matters, and the shortest hop is being on AWS, in the same
region as Alchemy's Robinhood Chain endpoints — **confirmed empirically, see below**.

### Region confirmed: `us-east-1` (2026-07-12)

Ran a real latency probe rather than assuming: launched ephemeral `t4g.micro` instances
(SSM-managed, no SSH/security-group opening needed) in the three candidate regions,
each doing 20x `curl` TCP-connect + full-TLS-handshake timings against
`robinhood-mainnet.g.alchemy.com` (the Alchemy RPC/WS host from `core/.env`), then
terminated all three instances and the ephemeral IAM role/instance profile used to run
them — nothing left provisioned from the probe itself.

| Region | Avg TCP connect | Avg full TLS handshake |
| --- | --- | --- |
| **`us-east-1`** | **3.81 ms** | **17.70 ms** |
| `us-west-2` | 7.63 ms | 21.87 ms |
| `us-east-2` | 14.00 ms | 32.71 ms |

`us-east-1` wins clearly on both metrics (roughly 2x faster than `us-west-2`, 4x faster
than `us-east-2` on raw TCP connect) — confirms rather than overturns the original
hypothesis. **Decision: deploy to `us-east-1`.**

Rejected alternatives, and why:

- **Railway / Render** — great DX, but they run on GCP. A cross-cloud hop away from
  the sequencer. Fine for a toy dashboard, wrong for something meant to grow into live
  execution. (Flagged specifically because the Railway CLI is already on this machine —
  it wasn't picked for this project.)
- **Fly.io** — legitimately competitive if deployed to their `iad` (Ashburn, VA) region,
  since that's the same metro as AWS `us-east-1`. Reasonable fallback if EC2/systemd
  ops overhead isn't wanted, but AWS gives more control for the latency-critical work
  Phase 3 will need (dedicated networking, placement groups, potentially colocation).

## Target architecture (Phase 1/2)

One small box, everything on it — this workload is latency-bound, not compute-bound,
so there's no reason to split services yet:

- **Instance:** `t4g.small` (2 vCPU / 2GB, Graviton/ARM) in the AWS region that wins
  the latency probe against Alchemy's Robinhood Chain WS endpoint. `radar-core`'s only
  CPU spikes are the `revm` honeypot simulations, which are small; this size is
  headroom, not a bottleneck.
- **Deployment:** Docker Compose, extended from the current `docker-compose.yml`
  (which today only containerizes Postgres) to also containerize `radar-core`, the
  Next.js dashboard, and the Telegram bot, each with `restart: always`.
- **Database:** Postgres co-located on the same box/AZ, not a managed DB in a
  different region — `persist_and_broadcast` writes are on the hot path, so an extra
  cross-region round trip there is pure downside for no durability benefit at this
  scale. Mitigate backup risk with a nightly `pg_dump` to S3 instead.
- **Secrets:** AWS SSM Parameter Store instead of a plaintext `.env` on the box.
- **Health/crash detection:** `/health` (`core/src/server.rs`) is now
  liveness-aware — it reports per-task heartbeat staleness and returns **503 when any
  supervised task is degraded** (execution-plan M0, `core/src/supervise.rs`), so the
  old "green but dead" gap is closed. Point an external monitor (healthchecks.io /
  UptimeRobot, free tier) at it and it can be trusted: a stalled ingestion or
  outcome-tracker loop now trips the check instead of silently reading "ok". The
  monitor is still not provisioned (this file is the plan), but the code fix it
  depended on is done.

## Re-evaluate before Phase 3 (execution)

Phase 1/2 tolerate seconds of latency (scoring windows are 30-300s wide) — it would run
fine almost anywhere. The reason to get the region/cloud right *now* rather than
"whatever's easiest" is Phase 3: once the bot is racing other bots for FCFS sequencer
slots, milliseconds decide outcomes, and re-platforming under time pressure later is
worse than deciding once, correctly, now. Before building an executor:

1. Empirically benchmark round-trip latency from candidate AWS AZs to the sequencer's
   ingestion endpoint — don't assume `us-east-1` is fastest, confirm it.
2. Consider splitting the executor into its own minimal instance in the winning AZ,
   decoupled from the heavier discovery/dashboard/bot box — the executor should not
   share a noisy neighbor with the dashboard's Postgres queries.
3. Only consider bare-metal/colocation if the AWS-instance benchmark shows it's
   actually the bottleneck — premature optimization otherwise.

## Cost estimate

Priced against current (2026) AWS `us-east-1` on-demand rates and Alchemy's published
pricing.

**AWS infra**

| Item | Cost/mo |
| --- | --- |
| EC2 `t4g.small` | $12.26 on-demand — **$0** under AWS's current free tier (750 hrs/mo of `t4g.small`, through Dec 31 2026) |
| EBS gp3, 30GB | ~$2.40 |
| Data transfer out | ~$0 (nowhere near the 100GB/mo free allowance at this traffic level) |
| S3 nightly Postgres backup | ~$0.10 (the DB is tiny) |
| **Subtotal** | **~$0-3/mo while the free tier lasts, ~$15/mo after** |

**Third-party services**

| Item | Cost/mo |
| --- | --- |
| Alchemy (RPC/WS) | **~$4-5/mo actual, upgraded to Pay As You Go (2026-07-12).** Not a monthly-CU-quota decision — usage was ~11% of the free 30M CU/mo cap — it was a **throughput** decision: the free tier's 500 CU/s base was already being peaked at 858 CU/s (checked via the dashboard, not guessed) *before* the outcome-tracker concurrency fix (`docs/TOFIX.md` #1), which was expected to push bursts higher. PAYG's 10,000 CU/s base removes that ceiling, and also unlocks the Trace/Debug API needed for funding-source resolution (`docs/STATUS.md` Next steps #2) and raises `eth_getLogs` range from a flat 10-block cap to up to 10,000 blocks — see `docs/STATUS.md`'s Next-steps #3 for the full reasoning. At $0.45/1M CU and ~8-11M CU/mo actual usage, this is a few dollars/mo, not the $54/mo Phase-3 estimate below. |
| Telegram Bot API | $0 (always free) |
| Uptime monitor | $0 (free tier covers one health check) |

**Bottom line:** ~$4-5/mo on Alchemy plus ~$0-3/mo AWS-adjacent costs while the AWS
free tier applies, and ~$15-18/mo once it lapses. Phase 3 execution is the thing likely to move the Alchemy
line meaningfully (more RPC calls, possibly a second instance) — realistic budget then
is $50-150/mo on Alchemy alone, decided with real usage data, not guessed in advance
(the same approach used to decide the tier upgrade above).

## Status (updated 2026-07-12)

Both of the previously-open items above are now done:

**1. Region latency probe — done, see confirmation above.** `us-east-1` wins. The
ephemeral IAM role/instance profile and all three probe instances used to measure it
have been torn down; nothing from the probe itself is left running or billing.

**2. Docker Compose + SSM deployment — live on AWS.**

- **Instance:** `<ec2-instance-id>`, `t4g.small`, `us-east-1`, 30GB gp3,
  with `radar-prod-profile` attached and SSM Session Manager access (no SSH port).
- **Stable endpoint:** Elastic IP `<server-ip>`. Dashboard:
  `http://<server-ip>/`; liveness endpoint:
  `http://<server-ip>:8080/health`.
- **Verified externally:** independent cross-region EC2 probes returned HTTP 200
  from both endpoints. This machine's network blocks direct HTTP to raw EC2 IPs
  (confirmed: the box itself returns 200 on both ports locally, and both ports are
  listening on `0.0.0.0`) — that is a local-network issue, not an AWS/service failure.
- **Browser access workaround:** since direct IP access is blocked from this machine,
  use an SSM port-forwarding tunnel instead of the Elastic IP directly:
  `aws ssm start-session --region us-east-1 --target <ec2-instance-id> --document-name AWS-StartPortForwardingSession --parameters '{"portNumber":["80"],"localPortNumber":["8081"]}'`
  then open `http://localhost:8081/`. This proxies through the AWS Session Manager
  API instead of a direct connection to the EC2 IP, so it isn't subject to the same
  local filtering. Requires the `session-manager-plugin` Homebrew cask installed
  locally. For the `/health` endpoint, forward port `8080` to a different local port
  the same way.

- `core/Dockerfile`: multi-stage Rust build (`rust:1-slim-bookworm` → `debian:bookworm-slim`
  runtime). Built and run-tested locally against this repo's actual source — caught and
  fixed a real bug in the process: the dependency-warm-up trick (compile a dummy
  `main.rs`/`lib.rs` first to cache deps, then swap in the real source) silently linked
  against the *stale empty* `lib.rs` because `COPY` preserves original file mtimes,
  which were older than the dummy files' container-clock mtimes, so Cargo's mtime-based
  staleness check considered the real source "unchanged." Fixed by touching every file
  under `src/` after the real `COPY`, not just `main.rs`. Confirmed fixed: rebuilt
  cleanly, binary runs and correctly errors on a missing `DATABASE_URL` (i.e. it's
  actually the real binary, not the stale stub).
- `terminal/Dockerfile`: multi-stage Node build producing two runtime targets from one
  image — `dashboard` (Next.js `output: "standalone"`, added to `next.config.js` for a
  lean runtime image) and `bot` (the Telegram bot via `tsx`). Static review caught a
  second real bug: `bot/telegram.ts` imports `../lib/db`, but the `bot` target only
  copied the `bot/` directory — fixed by also copying `lib/`.
  - **Build-verified on the production ARM box:** both dashboard and bot images
    built successfully, including a clean `npm ci`.
- `docker-compose.yml`: extended with `core`, `terminal` (dashboard), and `bot`
  services alongside the existing `db`; all restart automatically. Secrets are injected via
  `${VAR:?...}` interpolation (fails loudly if unset) rather than being written into the
  compose file itself.
- **AWS SSM Parameter Store** (`us-east-1`, `SecureString`, path `/radar/prod/*`):
  seeded from `core/.env` — `ALCHEMY_WS`, `ALCHEMY_RPC`, `SEQUENCER_FEED_WS`,
  `PUBLIC_RPC`, `TELEGRAM_CHAT_ID`, `TELEGRAM_HEALTH_CHAT_ID`, and `TELEGRAM_TOKEN`.
  `OUTCOME_BATCH_MAX=4` is also set in production (down from 20) after an AWS-only
  observation caught real Alchemy throughput 429s from the restored historical backlog;
  4 keeps pace with the ~4 launches/min inflow at zero 429s.
  The bot token is stored under
  the name the code actually reads (`terminal/bot/telegram.ts` reads
  `process.env.TELEGRAM_TOKEN`). The earlier `TELEGRAM_BOT_TOKEN` naming mismatch is
  resolved in `core/.env` and `deploy/seed-ssm-params.sh`.
- `deploy/seed-ssm-params.sh`: idempotent (re-run after rotating a secret in
  `core/.env`).
- **`RADAR_ADMIN_TOKEN` (2026-07-14, code shipped, NOT yet seeded to prod SSM):**
  guards `/control/*` + `/wallet/balance` with a bearer token (`server::require_admin_token`).
  Both the core (port 8080) and dashboard (port 80) are confirmed externally reachable with no
  other auth layer, so until this is set, `/control/kill`, `/control/mode`,
  `/control/force-close`, etc. are callable by anyone who can reach port 8080 — including
  a wallet that holds real funds. To close this in production: generate a token
  (`openssl rand -hex 32`), add it to `core/.env` as `RADAR_ADMIN_TOKEN=...` and to the
  bot's env the same way, run `deploy/seed-ssm-params.sh`, then `deploy/deploy.sh`
  (or a config-only recreate of `core` + `bot`). Empty/unset fails OPEN (unauthenticated),
  not closed — a deliberate default for local dev, but it means this step is opt-in and
  easy to forget on a fresh deploy.
  Caught in a live boot smoke test (2026-07-14): the `Config` field is
  `admin_token`, and `envy` (which backs `Config::from_env`) maps a field to
  its env var by upper-casing the field name *verbatim* — so it was actually
  reading `ADMIN_TOKEN`, not `RADAR_ADMIN_TOKEN`, and `/control/*` stayed wide
  open even with the env var set. Fixed with `#[serde(rename = "radar_admin_token")]`
  on the field, with a regression test (`core/src/config.rs`'s `radar_admin_token_env_var_is_actually_wired_to_admin_token_field`)
  that exercises the real `envy` deserialization path so this can't silently regress again.
  `main.rs` now also logs a `WARN` at boot when the token is unset, so it's visible in
  scrollback rather than a silent unauthenticated API.
- **Dashboard Live Ops panel + `DASHBOARD_BASIC_AUTH_USER`/`PASS` (2026-07-14, code shipped,
  NOT yet seeded to prod SSM):** the dashboard (`/executor`) now has interactive admin
  controls — exec-mode switch, kill switch, confirm-mode approve/reject, force-close — behind
  same-origin `/api/admin/*` route handlers (`terminal/app/api/admin/*`) that hold
  `RADAR_ADMIN_TOKEN` server-side and proxy into core's `/control/*` (see
  `terminal/lib/core.ts`'s `coreAdminFetch`). The browser never sees that token. Since the
  dashboard is otherwise unauthenticated, `terminal/middleware.ts` gates the **entire** app
  (every page + every `/api/admin/*` call) behind HTTP Basic Auth, independently keyed by
  `DASHBOARD_BASIC_AUTH_USER`/`DASHBOARD_BASIC_AUTH_PASS` — a leaked dashboard password
  doesn't hand out `RADAR_ADMIN_TOKEN` (which also guards the bot), and vice versa. Same
  empty-means-disabled convention as `RADAR_ADMIN_TOKEN`: unset, the dashboard stays exactly
  as open as it always was, so this is opt-in and easy to forget on a fresh deploy — set both
  env vars in `core/.env` (read by `deploy/seed-ssm-params.sh` like every other secret here,
  even though core itself never consumes them), run `deploy/seed-ssm-params.sh`, then
  `deploy/deploy.sh` (or a config-only recreate of `terminal`).
- **`V4_POOL_MANAGER`/`SWAPPER_V4_ADDRESS` (2026-07-26, code shipped, NOT yet
  seeded to prod SSM):** the Uniswap V4 copytrade path (detection → sim →
  paper positions)
  reads these from `Config::v4_pool_manager`/`swapper_v4_address`, both
  `#[serde(default)]` empty strings. Until recently `docker-compose.yml`'s
  `core` service didn't even list them under `environment:` — so no matter
  what was in `core/.env` or SSM, the running container's `Config` had them
  empty, which per `Config::v4_pool_manager`'s doc comment caps every V4
  route at `RouteConfidence::Observed` (detection/telemetry only — no
  PoolKey resolution, no sim, no paper positions, regardless of the
  `copy_allow_v4` dashboard toggle). That's now fixed (both vars added to
  the `core` service, defaulting to empty/disabled same as
  `RADAR_ADMIN_TOKEN`), but same as that token: **still opt-in on a live
  box** until an operator sets `V4_POOL_MANAGER`/`SWAPPER_V4_ADDRESS` in
  `core/.env` (values already recorded there for reference — see
  `core/.env.example`'s "Venue-agnostic route resolution" section), runs
  `deploy/seed-ssm-params.sh`, then `deploy/deploy.sh` (or a config-only
  recreate of `core`). Not secrets (public on-chain addresses) but seeded
  through the same SSM path as everything else for one boot-time source of
  truth.
- `deploy/fetch-secrets.sh`: runs **on the box** at deploy time, pulls
  `/radar/prod/*` via the box's own instance role (no long-lived AWS keys on the box)
  into a root-level `.env` that Compose auto-loads for the `${VAR}` interpolation above.
- **`radar-prod-role` / `radar-prod-profile`** (persistent IAM role + instance profile,
  already created): least-privilege — `ssm:GetParameter*` scoped to
  `arn:aws:ssm:us-east-1:<account>:parameter/radar/prod/*`, `kms:Decrypt` scoped to the
  account's default `aws/ssm` key, plus `AmazonSSMManagedInstanceCore` (so the box is
  reachable via SSM Session Manager for ops — no SSH key to manage), and object access
  limited to the Radar backup bucket's `migration/` and `postgres/` prefixes. Attach this
  profile to the EC2 instance when it's launched; nothing else needed for secrets.
- `deploy/deploy.sh`: the single entry point on the box —
  `fetch-secrets.sh` → `docker compose build` → `up -d`. Idempotent; also the redeploy/
  secret-rotation path.
- `deploy/cloud-init.yaml` + `deploy/radar.service`: EC2 user-data that installs Docker,
  clones this repo to `/opt/radar`, and installs a systemd unit so the stack comes back
  up automatically after a reboot or crash.

**Current state:** Postgres, radar-core, the dashboard, and Telegram bot are running; the
systemd unit is enabled and active, so the stack returns after reboot. Radar-core reports
both supervised tasks healthy. The bot token and chat target were validated directly
against Telegram before the AWS bot took over polling from the stopped local instance.
The former local database (1,609 launches, 104 paper positions, and 1,481 scores) was
restored as the production base; three launches and two verdicts created on AWS during
the handoff window were merged afterward. The local core remains stopped.

**Backups and monitoring are wired (2026-07-12):**

- `radar-backups-<aws-account-id>-us-east-1` is private, versioned, and encrypted with
  SSE-S3. It contains checksummed pre-migration dumps from both databases and the
  handoff delta.
- `radar-backup.timer` runs a custom-format `pg_dump` nightly at 03:00 UTC, uploads it
  under `postgres/`, and retains nightly backups for 30 days. The first scheduled-path
  backup was run and verified manually.
- `radar-healthcheck.timer` checks core task health, required containers, disk,
  Alchemy-capacity errors, outcome timeouts, and backlog every minute. Failure
  transitions, 15-minute reminders, and recovery notices go to the dedicated Telegram
  health chat using the existing bot token.
- CloudWatch alarm `radar-prod-instance-status` independently tracks EC2
  `StatusCheckFailed` for the production instance.

## Operations runbook

Everything below assumes AWS CLI credentials for this account/region are configured
locally (no SSH key needed — the box has no SSH port open). `INSTANCE=<ec2-instance-id>`,
`REGION=us-east-1` throughout.

### Getting a shell on the box

Interactive session (equivalent to SSH, but over SSM):

```bash
aws ssm start-session --region us-east-1 --target <ec2-instance-id>
```

For scripted one-off commands from a local terminal (the pattern used for every ops
task in this doc's history — no interactive session needed), use `send-command` +
poll `get-command-invocation`:

```bash
CMD_ID=$(aws ssm send-command --region us-east-1 --instance-ids <ec2-instance-id> \
  --document-name AWS-RunShellScript \
  --parameters '{"commands":["cd /opt/radar","docker compose ps"]}' \
  --query 'Command.CommandId' --output text)
aws ssm get-command-invocation --region us-east-1 --command-id "$CMD_ID" \
  --instance-id <ec2-instance-id> \
  --query '{Status:Status,Output:StandardOutputContent,Err:StandardErrorContent}'
```

Browser access to the dashboard/health endpoint (only needed if direct HTTP to the
Elastic IP is blocked from your machine, as it is from this one — see "Status" above):
the port-forward tunnel command is documented there.

### Viewing logs

```bash
cd /opt/radar
docker compose logs -f --tail=100 core       # or terminal, bot, db
journalctl -u radar-healthcheck.service -n 50   # health probe's own run log
journalctl -u radar-backup.service -n 50        # nightly backup run log
```

Health-probe state (dedup/backoff fingerprint) lives at `/var/lib/radar-health` on
the box.

### Checking status

```bash
systemctl status radar.service radar-healthcheck.timer radar-backup.timer
curl -s http://localhost:8080/health | python3 -m json.tool   # from a box shell
```

### Redeploying after a code change

The box has its own read-only deploy key already in place (`/root/.ssh/id_ed25519`,
pulled once from SSM at boot by `cloud-init.yaml` — see above), so a plain `git pull`
works with no extra auth:

```bash
cd /opt/radar && git pull && ./deploy/deploy.sh
```

`deploy.sh` rebuilds images, so expect a couple of minutes on `t4g.small`. For a
**config-only** change (an env var, no code diff) skip the rebuild:

```bash
cd /opt/radar && ./deploy/fetch-secrets.sh && docker compose up -d --no-build --force-recreate <service>
```

### Rotating or adding a secret

`deploy/seed-ssm-params.sh` only pushes a fixed list of keys
(`ALCHEMY_WS`, `ALCHEMY_RPC`, `SEQUENCER_FEED_WS`, `PUBLIC_RPC`, `TELEGRAM_TOKEN`,
`TELEGRAM_CHAT_ID`) read from local `core/.env`. To rotate one of those: edit
`core/.env` locally, rerun the script, then redeploy on the box (`fetch-secrets.sh`
re-pulls into `.env` on next `deploy.sh`/container recreate).

For anything **not** in that fixed list (e.g. `TELEGRAM_HEALTH_CHAT_ID`,
`PAPER_AUTO_MIN_SCORE`, `OUTCOME_BATCH_MAX` — all added ad hoc via direct calls, not
through the script yet) set it directly:

```bash
aws ssm put-parameter --region us-east-1 --name /radar/prod/<KEY> \
  --type SecureString --value "<value>" --overwrite
```

then redeploy on the box to pick it up. (`seed-ssm-params.sh` growing a stale allow-list
is a known gap — worth extending it to the full set the next time secrets are touched.)

### Stopping / starting the whole stack

Go through systemd, not raw `docker compose`, so state stays consistent with what
survives a reboot:

```bash
systemctl stop radar.service    # runs `docker compose down`
systemctl start radar.service   # runs deploy.sh (fetch-secrets + up -d)
```
