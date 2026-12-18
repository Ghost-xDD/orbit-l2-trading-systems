#!/usr/bin/env bash
# sniper/tests/dockerfile_isolation.sh
set -euo pipefail
df="$(dirname "$0")/../Dockerfile"
if grep -E 'radar-core|/core/|COPY \.\./core|COPY \.\./\.\./core' "$df"; then
  echo "FAIL: Dockerfile must not reference core/radar-core"
  exit 1
fi
grep -Eq '(chown.*sniper|install .* -o sniper).*\/var\/lib\/instant-sniper' "$df"
grep -q 'ENV DATABASE_URL=sqlite:\/\/\/var\/lib\/instant-sniper\/sniper.db' "$df"
grep -q 'VOLUME \["\/var\/lib\/instant-sniper"\]' "$df"
grep -q '^USER sniper$' "$df"
echo "PASS: Dockerfile isolated from radar-core"
