#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."

install -d -m 0750 /var/lib/radar-health
install -m 0644 deploy/radar-healthcheck.service /etc/systemd/system/radar-healthcheck.service
install -m 0644 deploy/radar-healthcheck.timer /etc/systemd/system/radar-healthcheck.timer

systemctl daemon-reload
systemctl enable --now radar-healthcheck.timer
systemctl start radar-healthcheck.service
systemctl status --no-pager radar-healthcheck.timer
