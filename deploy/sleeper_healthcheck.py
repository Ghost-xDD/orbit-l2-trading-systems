#!/usr/bin/env python3
"""Host-level sleeper health probe. Telegram to TELEGRAM_HEALTH_CHAT_ID.

Does not touch docker, compose, radar, or killed trading crates.
Status is GET http://127.0.0.1:8788/api/status only.
"""

import json
import os
import subprocess
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path


STALL_SECS = 15
OFFSET_MS = 20
UNIT = "sleeper.service"
STATUS_URL = os.getenv("SLEEPER_STATUS_URL", "http://127.0.0.1:8788/api/status")
HEALTH_STATE_DIR = Path(
    os.getenv("SLEEPER_HEALTH_STATE_DIR", "/var/lib/sleeper-health")
)


def boot_paused_ok(effective_master):
    return effective_master == "paused"


def build_failures(unit_state, status):
    failures = []
    if unit_state != "active":
        failures.append(f"{UNIT} is {unit_state}")

    feed = status.get("feed") or {}
    age = feed.get("last_sequence_age_s")
    stalled = False
    if unit_state == "active" and age is not None and float(age) > STALL_SECS:
        failures.append(f"sequence stall ({int(float(age))}s)")
        stalled = True

    offset = status.get("clock_offset_ms")
    if offset is not None and abs(float(offset)) > OFFSET_MS:
        failures.append(f"clock offset exceeds 20ms ({offset}ms)")

    fallback = feed.get("fallback") or "idle"
    if fallback != "idle" and stalled:
        failures.append(f"feed fallback is {fallback}")
    return failures


def notification_for(previous, failures, now=None, cooldown_seconds=900):
    now = int(time.time() if now is None else now)
    current = sorted(set(failures))
    prior = sorted(set(previous.get("failures", [])))
    last_notified = int(previous.get("last_notified", 0))
    armed = bool(previous.get("armed"))
    notice = None
    if current:
        if current != prior or now - last_notified >= cooldown_seconds:
            notice = "failure"
            last_notified = now
        armed = True
    elif prior:
        notice = "recovery"
        last_notified = now
        armed = True
    elif not armed:
        notice = "armed"
        last_notified = now
        armed = True
    return notice, {
        "failures": current,
        "last_notified": last_notified,
        "armed": armed,
    }


def unit_state(name=UNIT):
    try:
        proc = subprocess.run(
            ["systemctl", "is-active", name],
            capture_output=True,
            text=True,
            timeout=5,
        )
        text = (proc.stdout or "").strip() or (proc.stderr or "").strip()
        return text or "unknown"
    except (subprocess.SubprocessError, OSError):
        return "unknown"


def load_json(path):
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
        raise RuntimeError("Telegram rejected the sleeper health alert")


def collect(unit_state=unit_state, urlopen=urllib.request.urlopen):
    active = unit_state()
    if active != "active":
        return build_failures(active, {})
    with urlopen(STATUS_URL, timeout=5) as response:
        status = json.load(response)
    return build_failures(active, status)


def main():
    state_path = HEALTH_STATE_DIR / "state.json"
    previous = load_json(state_path)
    try:
        failures = collect()
    except Exception as error:
        failures = [f"sleeper health probe failed: {type(error).__name__}: {error}"]

    forced = os.getenv("SLEEPER_HEALTH_FORCE_FAILURE")
    if forced:
        failures.append(forced)

    notice, next_state = notification_for(previous, failures)
    if notice == "failure":
        send_telegram("SLEEPER ALERT\n" + "\n".join(f"- {item}" for item in failures))
    elif notice == "recovery":
        send_telegram("SLEEPER RECOVERED\nProcess is active and feed checks are passing.")
    elif notice == "armed":
        send_telegram(
            "SLEEPER HEALTH ok\nMonitor armed. Alerts only on fail/recover after this."
        )
    save_state(state_path, next_state)
    print("healthy" if not failures else f"unhealthy: {len(failures)} check(s)")


if __name__ == "__main__":
    main()
