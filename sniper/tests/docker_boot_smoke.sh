#!/usr/bin/env bash
set -euo pipefail

image="instant-sniper-boot-smoke:local"
volume="instant-sniper-boot-smoke-$RANDOM-$$"
cleanup() {
  docker volume rm -f "$volume" >/dev/null 2>&1 || true
  docker image rm -f "$image" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker build -t "$image" .
docker volume create "$volume" >/dev/null

set +e
output="$(docker run --rm --mount "type=volume,src=$volume,dst=/var/lib/instant-sniper" "$image" 2>&1)"
status=$?
set -e

if [[ $status -eq 0 || "$output" != *"live mode requires HOT_WALLET_KEY and SWAPPER_V4"* ]]; then
  printf '%s\n' "$output"
  echo "FAIL: container did not migrate SQLite before missing-wallet validation"
  exit 1
fi

docker run --rm \
  --entrypoint /bin/sh \
  --mount "type=volume,src=$volume,dst=/var/lib/instant-sniper" \
  "$image" \
  -c 'test -f /var/lib/instant-sniper/sniper.db && test -w /var/lib/instant-sniper/sniper.db'

echo "PASS: non-root container migrated persistent SQLite volume"
