#!/usr/bin/env bash
set -euo pipefail
df="$(dirname "$0")/../Dockerfile"
if grep -E 'radar-core|/core/|COPY \.\./|instant-sniper|dormant-pump|dafc-hopper|desk-hopper|pons-grad' "$df"; then
  echo "FAIL: Dockerfile must be isolated"
  exit 1
fi
if ! grep -q 'EXPOSE 8085' "$df"; then
  echo "FAIL: Dockerfile must EXPOSE 8085"
  exit 1
fi
echo "PASS"
