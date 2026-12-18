#!/bin/bash
set -euo pipefail

ROOT="${RADAR_ROOT:-/opt/radar}"
BUCKET="${RADAR_BACKUP_BUCKET:?set RADAR_BACKUP_BUCKET}"
STAMP="$(date -u +%Y-%m-%dT%H-%M-%SZ)"

cd "$ROOT"
docker compose exec -T db pg_dump -U radar -d radar -Fc \
    | aws s3 cp - "s3://$BUCKET/postgres/radar-$STAMP.dump" \
        --sse AES256 --only-show-errors
