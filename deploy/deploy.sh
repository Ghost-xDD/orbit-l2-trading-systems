#!/bin/bash
# Single entry point for (re)deploying the stack on the box. Idempotent —
# safe to rerun for redeploys, secret rotation (rerun seed-ssm-params.sh
# first), or after a reboot. Assumes Docker + the Compose plugin are already
# installed (see deploy/cloud-init.yaml) and this repo is checked out with
# the box's instance profile (radar-prod-profile) attached.
set -euo pipefail
cd "$(dirname "$0")/.."

./deploy/fetch-secrets.sh
docker compose pull --ignore-pull-failures || true
docker compose build
docker compose up -d
docker compose ps
