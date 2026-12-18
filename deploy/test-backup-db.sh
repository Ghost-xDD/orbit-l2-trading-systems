#!/bin/bash
set -euo pipefail

ROOT="$(mktemp -d)"
trap 'rm -rf "$ROOT"' EXIT
mkdir -p "$ROOT/bin" "$ROOT/app" "$ROOT/capture"

cat > "$ROOT/bin/docker" <<'EOF'
#!/bin/bash
printf 'postgres-custom-dump'
EOF

cat > "$ROOT/bin/aws" <<'EOF'
#!/bin/bash
printf '%s\n' "$*" > "$AWS_CAPTURE_DIR/args"
cat > "$AWS_CAPTURE_DIR/data"
EOF

chmod +x "$ROOT/bin/docker" "$ROOT/bin/aws"
PATH="$ROOT/bin:$PATH" \
RADAR_ROOT="$ROOT/app" \
RADAR_BACKUP_BUCKET="test-radar-backups" \
AWS_CAPTURE_DIR="$ROOT/capture" \
./deploy/backup-db.sh

test "$(cat "$ROOT/capture/data")" = "postgres-custom-dump"
grep -Eq '^s3 cp - s3://test-radar-backups/postgres/radar-[0-9TZ-]+\.dump --sse AES256 --only-show-errors$' \
    "$ROOT/capture/args"
