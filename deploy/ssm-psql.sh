#!/bin/bash
# Run a psql query on the prod box via SSM and print the result synchronously.
# Reads SQL from stdin. Usage:  echo "SELECT 1;" | ./deploy/ssm-psql.sh
# Optional env: REGION (default us-east-1), INSTANCE (default prod core box).
set -euo pipefail
REGION="${REGION:-us-east-1}"
INSTANCE="${INSTANCE:?set INSTANCE to target EC2 instance ID}"

SQL="$(cat)"
# base64 the SQL so quoting/newlines survive the trip through SSM parameters.
B64="$(printf '%s' "$SQL" | base64)"
CMD="cd /opt/radar && echo $B64 | base64 -d | docker compose exec -T db psql -U radar -d radar"

CID="$(aws ssm send-command --region "$REGION" --instance-ids "$INSTANCE" \
  --document-name AWS-RunShellScript \
  --parameters "{\"commands\":[$(printf '%s' "$CMD" | python3 -c 'import json,sys; print(json.dumps(sys.stdin.read()))')]}" \
  --query 'Command.CommandId' --output text)"

# Poll until the invocation leaves the in-flight states.
for _ in $(seq 1 60); do
  STATUS="$(aws ssm get-command-invocation --region "$REGION" \
    --command-id "$CID" --instance-id "$INSTANCE" \
    --query 'Status' --output text 2>/dev/null || echo Pending)"
  case "$STATUS" in
    Success|Failed|Cancelled|TimedOut) break ;;
  esac
  sleep 2
done

aws ssm get-command-invocation --region "$REGION" \
  --command-id "$CID" --instance-id "$INSTANCE" \
  --query 'StandardOutputContent' --output text
ERR="$(aws ssm get-command-invocation --region "$REGION" \
  --command-id "$CID" --instance-id "$INSTANCE" \
  --query 'StandardErrorContent' --output text)"
[ -n "$ERR" ] && printf '\n[stderr]\n%s\n' "$ERR" >&2 || true
