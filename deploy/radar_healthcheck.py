#!/usr/bin/env python3
"""Host-level production health checks with deduplicated Telegram alerts."""

import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path


CONTAINERS = ("radar-core-1", "radar-db-1", "radar-terminal-1", "radar-bot-1")
COMPOSE_FILE = "/opt/radar/docker-compose.yml"
# Drainable outcome backlog: launches past the 5m horizon with a price baseline
# that still lack a return_5m. Poison pills the tracker has *given up* on
# (eval_failures past its threshold — see migration 0008 /
# OUTCOME_MAX_EVAL_FAILURES, default 8) are excluded: they are not drainable, so
# counting them would keep this alert permanently red after the tracker has
# correctly abandoned them. Keep this constant in sync with that default.
BACKLOG_SQL = (
    "SELECT count(*) FROM launches l LEFT JOIN outcomes o "
    "ON o.token_address=l.token_address "
    "WHERE l.detected_at <= now()-interval '5 minutes' "
    "AND l.launch_price_weth IS NOT NULL "
    "AND COALESCE(o.eval_failures,0) < 8 "
    "AND (o.token_address IS NULL OR o.return_5m IS NULL)"
)
# Alchemy capacity detection. The original `r"429|..."` fired on any single log
# line containing a bare "429", which matched microsecond timestamps
# (`...:00.429871Z`) and wei amounts (`429000000000000`) in ordinary INFO
# chatter — a steady stream of false "Alchemy capacity errors detected" alerts.
# Tightened on three axes:
#   1. Level gate: only WARN/ERROR lines are considered (the noise was all INFO).
#   2. Phrase gate: an actual rate-limit / capacity phrase must be present. "429"
#      only counts in an HTTP context (status/http/code/returned/error 429),
#      never bare, so timestamps and wei amounts can't trip it.
#   3. Threshold (see CAPACITY_ALERT_THRESHOLD): a couple of transient 429s are
#      normal under PAYG; only a sustained burst in the 2-minute window alerts.
LEVEL_PATTERN = re.compile(r"\b(?:WARN|WARNING|ERROR)\b")
CAPACITY_PATTERN = re.compile(
    r"(?:status|http|code|returned|error)\s+429\b"
    r"|429\s+too\s+many\s+requests"
    r"|too\s+many\s+requests"
    r"|rate[\s-]?limit"
    r"|compute\s+units?"
    r"|exceeded\s+(?:its\s+)?(?:\w+\s+){0,4}capacity"
    r"|capacity\s+(?:exceeded|limit)"
    r"|quota\s+exceeded",
    re.I,
)
# A couple of transient 429s in the 2-minute window are expected under PAYG;
# require a sustained burst before alerting.
CAPACITY_ALERT_THRESHOLD = 3


def count_capacity_signal_lines(logs):
    return sum(
        1
        for line in logs.splitlines()
        if LEVEL_PATTERN.search(line) and CAPACITY_PATTERN.search(line)
    )


def build_failures(
    health,
    containers,
    disk_percent,
    capacity_signals,
    outcome_timeouts,
    outcome_backlog,
    outcome_tracker_enabled=True,
):
    failures = []
    status = health.get("status", "missing")
    if status != "ok":
        failures.append(f"core health status is {status}")
    for task in health.get("tasks", []):
        if not task.get("healthy", False):
            failures.append(f"health task {task.get('name', 'unknown')} is unhealthy")
    for name in CONTAINERS:
        state = containers.get(name, "missing")
        if state != "running":
            failures.append(f"container {name} is {state}")
    if disk_percent >= 90:
        failures.append("root disk usage exceeds 90%")
    if capacity_signals >= CAPACITY_ALERT_THRESHOLD:
        failures.append("Alchemy capacity errors detected")
    # Both outcome checks are meaningless (and permanently red) once the
    # tracker itself is turned off — e.g. OUTCOME_TRACKER_ENABLED=false in
    # prod since 2026-07-14, and nothing drains the backlog once nothing is
    # labelling. Skip them entirely while the tracker is disabled; they
    # resume automatically the moment it's re-enabled.
    if outcome_tracker_enabled:
        if outcome_timeouts >= 20:
            failures.append("outcome timeout volume is high")
        if outcome_backlog >= 200:
            failures.append("outcome backlog exceeds 200")
    return sorted(set(failures))


def notification_for(previous, failures, now=None, cooldown_seconds=900):
    now = int(time.time() if now is None else now)
    current = sorted(set(failures))
    prior = sorted(set(previous.get("failures", [])))
    last_notified = int(previous.get("last_notified", 0))
    notice = None
    if current:
        if current != prior or now - last_notified >= cooldown_seconds:
            notice = "failure"
            last_notified = now
    elif prior:
        notice = "recovery"
        last_notified = now
    return notice, {"failures": current, "last_notified": last_notified}


def run(command, timeout=12):
    return subprocess.run(
        command,
        check=True,
        capture_output=True,
        text=True,
        timeout=timeout,
    ).stdout.strip()


def outcome_tracker_is_enabled():
    # Mirrors radar-core's own envy/serde bool parsing for this flag
    # (core/src/config.rs `d_outcome_tracker_enabled`): default true, any
    # other value falls back to False rather than raising.
    raw = os.getenv("OUTCOME_TRACKER_ENABLED", "true").strip().lower()
    return raw in ("true", "1", "yes")


def collect():
    health_url = os.getenv("RADAR_HEALTH_URL", "http://127.0.0.1:8080/health")
    with urllib.request.urlopen(health_url, timeout=5) as response:
        health = json.load(response)

    tracker_enabled = outcome_tracker_is_enabled()

    containers = {}
    for name in CONTAINERS:
        try:
            containers[name] = run(
                ["docker", "inspect", "-f", "{{.State.Status}}", name], timeout=5
            )
        except (subprocess.SubprocessError, OSError):
            containers[name] = "missing"

    disk = shutil.disk_usage("/")
    disk_percent = round((disk.used / disk.total) * 100)
    logs = run(
        ["docker", "compose", "-f", COMPOSE_FILE, "logs", "--since", "2m", "core"],
        timeout=15,
    )
    capacity_signals = count_capacity_signal_lines(logs)
    outcome_timeouts = logs.count("outcome eval timed out")
    outcome_backlog = 0
    if tracker_enabled:
        outcome_backlog = int(
            run(
                [
                    "docker", "compose", "-f", COMPOSE_FILE, "exec", "-T", "db",
                    "psql", "-U", "radar", "-d", "radar", "-Atc", BACKLOG_SQL,
                ],
                timeout=20,
            )
        )
    return build_failures(
        health,
        containers,
        disk_percent,
        capacity_signals,
        outcome_timeouts,
        outcome_backlog,
        outcome_tracker_enabled=tracker_enabled,
    )


def load_state(path):
    try:
        return json.loads(path.read_text())
    except (FileNotFoundError, json.JSONDecodeError, OSError):
        return {}


def save_state(path, state):
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(dir=path.parent, prefix=".state-")
    try:
        with os.fdopen(descriptor, "w") as handle:
            json.dump(state, handle)
            handle.write("\n")
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def send_telegram(message):
    token = os.environ["TELEGRAM_TOKEN"]
    chat_id = os.environ["TELEGRAM_HEALTH_CHAT_ID"]
    body = urllib.parse.urlencode({"chat_id": chat_id, "text": message}).encode()
    request = urllib.request.Request(
        f"https://api.telegram.org/bot{token}/sendMessage",
        data=body,
        method="POST",
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        result = json.load(response)
    if not result.get("ok"):
        raise RuntimeError("Telegram rejected the health alert")


def main():
    state_dir = Path(os.getenv("RADAR_HEALTH_STATE_DIR", "/var/lib/radar-health"))
    state_path = state_dir / "state.json"
    previous = load_state(state_path)
    try:
        failures = collect()
    except Exception as error:  # The monitor must turn probe failures into alerts.
        failures = [f"health monitor probe failed: {type(error).__name__}: {error}"]

    forced = os.getenv("RADAR_HEALTH_FORCE_FAILURE")
    if forced:
        failures.append(forced)
    notice, next_state = notification_for(previous, failures)
    if notice == "failure":
        send_telegram("RADAR ALERT\n" + "\n".join(f"- {item}" for item in failures))
    elif notice == "recovery":
        send_telegram("RADAR RECOVERED\nAll production health checks are passing.")
    save_state(state_path, next_state)
    print("healthy" if not failures else f"unhealthy: {len(failures)} check(s)")


if __name__ == "__main__":
    main()
