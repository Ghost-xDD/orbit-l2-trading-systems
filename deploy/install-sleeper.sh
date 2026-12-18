#!/bin/bash
# Host systemd units for the Pons sleeper copier. Same box as radar
# (/opt/radar) but a dedicated sleeper.env — never radar env.
#
# SAFE: never compose, never radar unit start/enable, never killed crates.
set -euo pipefail

cd "$(dirname "$0")/.."

DRY_RUN="${DRY_RUN:-0}"
DEST_SYSTEMD="${DEST_SYSTEMD:-/etc/systemd/system}"
DEST_VAR="${DEST_VAR:-/var/lib}"
DOCKER="${DOCKER:-docker}"
SYSTEMCTL="${SYSTEMCTL:-systemctl}"
USERADD="${USERADD:-useradd}"
ID_CMD="${ID_CMD:-id}"
RELAY_BIN="${RELAY_BIN:-/usr/local/bin/sleeper-feed-relay}"
NITRO_IMAGE="${NITRO_IMAGE:-offchainlabs/nitro-node:v3.11.3-beb2108}"
KILLED_CRATES=(desk-hopper pons-grad dormant-pump dafc-hopper instant-sniper)

SLEEPER_DIR="${DEST_VAR}/sleeper"
HEALTH_DIR="${DEST_VAR}/sleeper-health"
ENV_FILE="${SLEEPER_DIR}/sleeper.env"

docker_snapshot() {
  "$DOCKER" ps -a --format '{{.Names}} {{.State}}' 2>/dev/null || true
}

crate_lines() {
  local snap="$1" name="$2"
  printf '%s\n' "$snap" | awk -v n="$name" '$1 == n || index($1, n) == 1 {print}' | sort
}

extract_relay() {
  local dest="$1"
  local cid=""
  echo "extracting relay from $NITRO_IMAGE into $dest" >&2
  cid=$("$DOCKER" create --entrypoint /bin/true "$NITRO_IMAGE") || return 1
  if ! "$DOCKER" cp "$cid:/usr/local/bin/relay" "$dest"; then
    "$DOCKER" rm -f "$cid" >/dev/null 2>&1 || true
    return 1
  fi
  "$DOCKER" rm -f "$cid" >/dev/null 2>&1 || true
  chmod 0755 "$dest"
}

killed_changed() {
  local before="$1" after="$2" name
  for name in "${KILLED_CRATES[@]}"; do
    if [[ "$(crate_lines "$before" "$name")" != "$(crate_lines "$after" "$name")" ]]; then
      echo "ERROR: killed crate $name name/state changed during sleeper install" >&2
      return 0
    fi
  done
  return 1
}

before=$(docker_snapshot)

install -d -m 0755 "$DEST_SYSTEMD"
install -d -m 0750 "$SLEEPER_DIR"
install -d -m 0750 "$HEALTH_DIR"

if ! "$ID_CMD" sleeper >/dev/null 2>&1; then
  if [[ "$DRY_RUN" == "1" ]]; then
    echo "DRY_RUN: skip creating sleeper user"
  else
    "$USERADD" --system --home-dir "$SLEEPER_DIR" --shell /usr/sbin/nologin sleeper
  fi
fi

if [[ ! -e "$ENV_FILE" ]]; then
  (
    umask 077
    cat > "$ENV_FILE" <<'EOF'
# Dedicated sleeper env. Fill secrets here.
# SLEEPER_PRIVATE_KEY=
# SLEEPER_CONTROL_TOKEN=
# SLEEPER_FEED_WS=ws://127.0.0.1:9642/feed
# SLEEPER_LIVE=0
# SLEEPER_EXEC_RPC=
# SLEEPER_ARB_BLOCKSCOUT=https://arbitrum.blockscout.com/api/v2
# SLEEPER_RH_BLOCKSCOUT=https://robinhoodchain.blockscout.com/api/v2
# TELEGRAM_TOKEN=
# TELEGRAM_CHAT_ID=
# TELEGRAM_HEALTH_CHAT_ID=
EOF
  )
  chmod 0600 "$ENV_FILE"
fi

if [[ ! -x "$RELAY_BIN" ]]; then
  if ! extract_relay "$RELAY_BIN"; then
    echo "ERROR: sleeper-feed-relay missing at $RELAY_BIN and extract failed" >&2
    echo "Pinned image: $NITRO_IMAGE (relay entrypoint /usr/local/bin/relay)" >&2
    echo "Do not leave a named sleeper-feed container running." >&2
    exit 1
  fi
fi

install -m 0644 deploy/sleeper-feed.service "$DEST_SYSTEMD/sleeper-feed.service"
install -m 0644 deploy/sleeper.service "$DEST_SYSTEMD/sleeper.service"
install -m 0644 deploy/sleeper-healthcheck.service "$DEST_SYSTEMD/sleeper-healthcheck.service"
install -m 0644 deploy/sleeper-healthcheck.timer "$DEST_SYSTEMD/sleeper-healthcheck.timer"

if [[ "$DRY_RUN" != "1" ]]; then
  chown sleeper:sleeper "$SLEEPER_DIR" "$HEALTH_DIR" "$ENV_FILE" || true
fi

if [[ "$DRY_RUN" == "1" ]]; then
  echo "DRY_RUN: skip daemon-reload / enable / start"
else
  "$SYSTEMCTL" daemon-reload
  "$SYSTEMCTL" enable sleeper-feed.service sleeper.service
  "$SYSTEMCTL" restart sleeper-feed.service sleeper.service
  "$SYSTEMCTL" enable --now sleeper-healthcheck.timer
  "$SYSTEMCTL" start sleeper-healthcheck.service
fi

after=$(docker_snapshot)
changed=0
if [[ "$before" != "$after" ]]; then
  echo "ERROR: docker container set changed during sleeper install" >&2
  printf 'BEFORE:\n%s\nAFTER:\n%s\n' "$before" "$after" >&2
  changed=1
fi
if killed_changed "$before" "$after"; then
  printf 'BEFORE:\n%s\nAFTER:\n%s\n' "$before" "$after" >&2
  changed=1
fi
if [[ "$changed" -ne 0 ]]; then
  exit 1
fi

echo "sleeper units installed. docker container set unchanged."
