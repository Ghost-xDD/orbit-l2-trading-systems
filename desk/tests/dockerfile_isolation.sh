#!/usr/bin/env bash
set -euo pipefail
df="$(dirname "$0")/../Dockerfile"
if grep -E 'radar-core|/core/|COPY \.\./core|COPY \.\./sniper|COPY \.\./pump|COPY \.\./dafc|COPY \.\./pons-grad|instant-sniper|dormant-pump|dafc-hopper|pons-grad' "$df"; then
  echo "FAIL: Dockerfile must not reference core, sniper, pump, dafc, or pons-grad"
  exit 1
fi
if grep -E 'COPY \.\./' "$df"; then
  echo "FAIL: Dockerfile must not COPY parent paths"
  exit 1
fi
if ! grep -q 'EXPOSE 8083' "$df"; then
  echo "FAIL: Dockerfile must EXPOSE 8083"
  exit 1
fi
echo "PASS: Dockerfile isolated"
