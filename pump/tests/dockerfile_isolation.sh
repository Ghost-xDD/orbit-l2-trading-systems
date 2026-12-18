#!/usr/bin/env bash
# pump/tests/dockerfile_isolation.sh
set -euo pipefail
df="$(dirname "$0")/../Dockerfile"
if grep -E 'radar-core|/core/|COPY \.\./core|COPY \.\./\.\./core|instant-sniper|/sniper/' "$df"; then
  echo "FAIL: Dockerfile must not reference core/radar-core or sniper"
  exit 1
fi
grep -Eq '(chown.*pump|install .* -o pump).*\/var\/lib\/dormant-pump' "$df"
grep -q 'ENV DATABASE_URL=sqlite:\/\/\/var\/lib\/dormant-pump\/pump.db' "$df"
grep -q 'VOLUME \["\/var\/lib\/dormant-pump"\]' "$df"
grep -q '^USER pump$' "$df"
echo "PASS: Dockerfile isolated from radar-core and sniper"
