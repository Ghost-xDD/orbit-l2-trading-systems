#!/bin/bash
# Desk B (or a prefixed dry-run). Does not write mirror.env or a key.
set -euo pipefail

ROOT="${MIRROR_ROOT:-}"
HERE="$(cd "$(dirname "$0")" && pwd)"
SKIP_PRIVILEGED="${SKIP_PRIVILEGED:-0}"

mirror_dir="${ROOT}/var/lib/mirror"
opt_dir="${ROOT}/opt/radar/mirror"
sysd="${ROOT}/etc/systemd/system"
relay_dst="${ROOT}/usr/local/bin/sleeper-feed-relay"

install -d -m 0755 "${ROOT}/usr/local/bin" "${ROOT}/etc/systemd/system" \
  "${ROOT}/opt/radar/mirror"
install -d -m 0700 "${mirror_dir}"

if [[ -n "${RELAY_SRC:-}" ]]; then
  install -m 0755 "${RELAY_SRC}" "${relay_dst}"
elif [[ -x /usr/local/bin/sleeper-feed-relay && -z "${ROOT}" ]]; then
  :
elif [[ -x "${relay_dst}" ]]; then
  :
else
  echo "RELAY_SRC is required (sleeper-feed-relay v3.11.3-beb2108)" >&2
  exit 1
fi

install -m 0644 "${HERE}/sleeper-feed.service" "${sysd}/sleeper-feed.service"
install -m 0644 "${HERE}/mirror-detect.service" "${sysd}/mirror-detect.service"
install -m 0644 "${HERE}/mirror-dash.service" "${sysd}/mirror-dash.service"
install -m 0755 "${HERE}/run-live.sh" "${mirror_dir}/run-live.sh"

if [[ "${SKIP_PRIVILEGED}" != "1" ]]; then
  if [[ ! -f /etc/systemd/journald.conf.bak-desk-b ]]; then
    cp /etc/systemd/journald.conf /etc/systemd/journald.conf.bak-desk-b
  fi
  if ! grep -q '^RateLimitBurst=200' /etc/systemd/journald.conf; then
    printf '\n[Journal]\nRateLimitIntervalSec=30s\nRateLimitBurst=200\n' >> /etc/systemd/journald.conf
  fi
  systemctl restart systemd-journald
  if ! swapon --show | grep -q /swapfile; then
    fallocate -l 4G /swapfile
    chmod 600 /swapfile
    mkswap /swapfile
    swapon /swapfile
    grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
  fi
  systemctl daemon-reload
  systemctl enable --now sleeper-feed.service
fi
