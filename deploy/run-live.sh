#!/bin/bash
set -a
. /var/lib/mirror/mirror.env
set +a
exec /opt/radar/mirror/mirror-detect live --seconds 0 \
  --roster /var/lib/mirror/roster.json \
  --state /var/lib/mirror/state.json \
  --tape /var/lib/mirror/tape.jsonl
