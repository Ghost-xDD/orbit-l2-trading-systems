#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."

install -m 0644 deploy/radar-backup.service /etc/systemd/system/radar-backup.service
install -m 0644 deploy/radar-backup.timer /etc/systemd/system/radar-backup.timer

systemctl daemon-reload
systemctl enable --now radar-backup.timer
systemctl start radar-backup.service
systemctl status --no-pager radar-backup.timer
