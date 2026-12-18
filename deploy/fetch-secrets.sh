#!/bin/bash
# Runs on the deployment box at boot (before `docker compose up`). Pulls the
# SecureString params seeded by seed-ssm-params.sh into a root-level .env
# file, which Docker Compose auto-loads for ${VAR} interpolation in
# docker-compose.yml. Requires the box's instance profile to have
# ssm:GetParametersByPath + kms:Decrypt scoped to /radar/prod/* (see
# docs/DEPLOYMENT.md's IAM section) — no long-lived credentials needed on box.
set -euo pipefail

REGION="us-east-1"
PREFIX="/radar/prod"
OUT_FILE="$(dirname "$0")/../.env"

aws ssm get-parameters-by-path --region "$REGION" --path "$PREFIX" \
  --recursive --with-decryption \
  --query "Parameters[].{Name:Name,Value:Value}" --output json \
| python3 -c "
import json, sys
params = json.load(sys.stdin)
prefix = '$PREFIX/'
# GITHUB_DEPLOY_KEY is a bootstrap-time credential for the initial git
# clone (see cloud-init.yaml), not an app runtime secret. It's a multi-line
# PEM, which would corrupt this one-KEY=VALUE-per-line .env file if
# included, and docker-compose.yml never references it anyway.
skip = {'GITHUB_DEPLOY_KEY'}
for p in params:
    key = p['Name'][len(prefix):]
    if key in skip:
        continue
    val = p['Value'].replace('\\\\', '\\\\\\\\').replace('\"', '\\\\\"')
    print(f'{key}=\"{val}\"')
" > "$OUT_FILE"

chmod 600 "$OUT_FILE"
echo "wrote $(grep -c = "$OUT_FILE") vars to $OUT_FILE"
