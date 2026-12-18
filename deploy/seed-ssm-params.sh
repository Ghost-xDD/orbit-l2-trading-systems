#!/bin/bash
# Seeds AWS SSM Parameter Store (SecureString) with the secrets radar-core,
# the terminal dashboard, and the Telegram bot need at boot, read from
# core/.env. Safe to re-run — put-parameter --overwrite makes it idempotent,
# so this doubles as the rotation path (edit core/.env, rerun this script).
#
# Region is hardcoded to us-east-1 — see docs/DEPLOYMENT.md's latency-probe
# result for why. Namespace is /radar/prod/* so fetch-secrets.sh can pull the
# whole path in one call.
set -euo pipefail

REGION="us-east-1"
PREFIX="/radar/prod"
ENV_FILE="$(dirname "$0")/../core/.env"

if [ ! -f "$ENV_FILE" ]; then
  echo "missing $ENV_FILE" >&2
  exit 1
fi

get() { grep "^${1}=" "$ENV_FILE" | head -n1 | cut -d= -f2-; }

put() {
  local name="$1" value="$2"
  if [ -z "$value" ]; then
    echo "skip ${name}: empty value in .env" >&2
    return
  fi
  aws ssm put-parameter --region "$REGION" \
    --name "${PREFIX}/${name}" \
    --type SecureString \
    --value "$value" \
    --overwrite >/dev/null
  echo "put ${PREFIX}/${name}"
}

put ALCHEMY_WS          "$(get ALCHEMY_WS)"
put ALCHEMY_RPC         "$(get ALCHEMY_RPC)"
put SEQUENCER_FEED_WS   "$(get SEQUENCER_FEED_WS)"
# Broadcast RPC for copytrade sends (defaults in core if unset locally).
put SEQUENCER_RPC       "$(get SEQUENCER_RPC)"
put PUBLIC_RPC          "$(get PUBLIC_RPC)"
put TELEGRAM_TOKEN      "$(get TELEGRAM_TOKEN)"
put TELEGRAM_CHAT_ID    "$(get TELEGRAM_CHAT_ID)"
# Guards /control/* + /wallet/balance (core) and is read by the bot to send
# the matching Authorization header — see docs/DEPLOYMENT.md's
# RADAR_ADMIN_TOKEN entry. Silently skipped (via `put`'s empty-value guard)
# until an operator actually sets it in core/.env.
put RADAR_ADMIN_TOKEN   "$(get RADAR_ADMIN_TOKEN)"
# Dashboard-only (terminal/middleware.ts) — gates the whole dashboard,
# including the Live Ops panel's write actions, behind HTTP Basic Auth.
# Independent secret from RADAR_ADMIN_TOKEN on purpose: this one protects
# the browser-to-dashboard hop, that one protects dashboard/bot-to-core —
# see docs/DEPLOYMENT.md. Also read from core/.env (the project's one local
# secrets file) even though core itself never consumes it.
put DASHBOARD_BASIC_AUTH_USER "$(get DASHBOARD_BASIC_AUTH_USER)"
put DASHBOARD_BASIC_AUTH_PASS "$(get DASHBOARD_BASIC_AUTH_PASS)"
# Venue-agnostic V4 route resolution (2026-07-26 plan). Not secrets (public
# addresses), but seeded the same way for one boot-time source of truth —
# see docker-compose.yml's `core` service for why an empty value here is
# silently safe (caps V4 at detection-only) rather than a hard failure.
put V4_POOL_MANAGER     "$(get V4_POOL_MANAGER)"
put SWAPPER_V4_ADDRESS  "$(get SWAPPER_V4_ADDRESS)"
# Deployed RadarSwapperV2 (2026-07-30). Public address, same seeding path as V4.
put SWAPPER_V2_ADDRESS  "$(get SWAPPER_V2_ADDRESS)"
# Optional token-symbol fallback (exist-auth only). Empty → skipped.
put GMGN_API_KEY        "$(get GMGN_API_KEY)"

echo "done. verify with: aws ssm get-parameters-by-path --region $REGION --path $PREFIX --recursive"
echo "NOTE: HOT_WALLET_KEY/SWAPPER_ADDRESS and the M5 sizing (*_WEI) params are"
echo "seeded separately (manual aws ssm put-parameter) — see docs/STATUS.md."
