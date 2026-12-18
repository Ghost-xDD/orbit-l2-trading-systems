#!/usr/bin/env bash
set -euo pipefail
df="$(dirname "$0")/../Dockerfile"
if grep -E 'radar-core|/core/|COPY \.\./|instant-sniper|dormant-pump|dafc-hopper|desk-hopper' "$df"; then
  echo "FAIL: Dockerfile must be isolated"
  exit 1
fi
if ! grep -q 'EXPOSE 8084' "$df"; then
  echo "FAIL: Dockerfile must EXPOSE 8084"
  exit 1
fi
echo "PASS"
