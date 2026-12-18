#!/usr/bin/env bash
# dafc/tests/dockerfile_isolation.sh
set -euo pipefail
df="$(dirname "$0")/../Dockerfile"
if grep -E 'radar-core|/core/|COPY \.\./core|COPY \.\./sniper|COPY \.\./pump|instant-sniper|dormant-pump' "$df"; then
  echo "FAIL: Dockerfile must not reference core, sniper, or pump"
  exit 1
fi
if grep -E 'COPY \.\./' "$df"; then
  echo "FAIL: Dockerfile must not COPY parent paths"
  exit 1
fi
echo "PASS: Dockerfile isolated"
