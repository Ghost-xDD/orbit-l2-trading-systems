#!/usr/bin/env python3
"""Binary-only Desk B detect swap.

Uploads a local aarch64 `mirror-detect`, SSM-installs it, restarts detect.
Does not touch mirror.env, control, roster, or sleeper-feed.
Never prints tokens, env values, or X-Amz-.

Env:
  MIRROR_INSTANCE     required; Desk A is refused
  MIRROR_SSM_REGION   default us-east-2
  MIRROR_DETECT_BIN   default /tmp/mirror-b-linux-out/release/mirror-detect
  MIRROR_S3_KEY       default mirror-detect-<utc-ymd>
  MIRROR_BACKUP_NAME  default mirror-detect.pre-<utc-ymd-hm>
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import time
from datetime import datetime, timezone

INSTANCE = os.environ.get("MIRROR_INSTANCE", "").strip()
REGION_SSM = os.environ.get("MIRROR_SSM_REGION", "us-east-2")
REGION_S3 = "us-east-1"
BUCKET = os.environ.get("MIRROR_S3_BUCKET", "").strip()
BIN = os.environ.get("MIRROR_DETECT_BIN", "/tmp/mirror-b-linux-out/release/mirror-detect")
A = os.environ.get("DESK_A_INSTANCE", "").strip()
UTC = datetime.now(timezone.utc)
KEY = os.environ.get("MIRROR_S3_KEY", f"mirror-detect-{UTC:%Y%m%d}").strip()
BACKUP = os.environ.get(
    "MIRROR_BACKUP_NAME", f"mirror-detect.pre-{UTC:%Y%m%d-%H%M}"
).strip()
if "/" in BACKUP or BACKUP.startswith("."):
    sys.exit("MIRROR_BACKUP_NAME must be a basename under /opt/radar/mirror")


def run(cmd: list[str]) -> str:
    return subprocess.check_output(cmd, text=True).strip()


def ssm(script: str, timeout: int) -> int:
    params = "/tmp/mirror-ssm-params.json"
    with open(params, "w") as f:
        json.dump(
            {
                "InstanceIds": [INSTANCE],
                "DocumentName": "AWS-RunShellScript",
                "TimeoutSeconds": timeout,
                "Parameters": {"commands": [script]},
            },
            f,
        )
    cmd_id = run(
        [
            "aws",
            "ssm",
            "send-command",
            "--region",
            REGION_SSM,
            "--cli-input-json",
            f"file://{params}",
            "--query",
            "Command.CommandId",
            "--output",
            "text",
        ]
    )
    os.remove(params)
    print("cmd_id", cmd_id)
    deadline = time.time() + timeout + 30
    last = None
    while True:
        data = json.loads(
            run(
                [
                    "aws",
                    "ssm",
                    "get-command-invocation",
                    "--region",
                    REGION_SSM,
                    "--command-id",
                    cmd_id,
                    "--instance-id",
                    INSTANCE,
                    "--output",
                    "json",
                ]
            )
        )
        status = data.get("Status")
        if status != last:
            print("poll", status)
            last = status
        if status not in ("Pending", "InProgress", "Delayed"):
            stdout = data.get("StandardOutputContent") or ""
            stderr = data.get("StandardErrorContent") or ""
            if "X-Amz-" in stdout or "X-Amz-" in stderr:
                print("status", status)
                print("REFUSING TO PRINT OUTPUT: looks like a signed URL leaked")
                return 1
            print("status", status)
            print(stdout)
            if stderr.strip():
                print("--- stderr ---")
                print(stderr)
            return 0 if status == "Success" else 1
        if time.time() > deadline:
            print("timeout", status)
            return 1
        time.sleep(2)


def main() -> int:
    if not INSTANCE:
        print("MIRROR_INSTANCE is required", file=sys.stderr)
        return 2
    if not BUCKET:
        print("MIRROR_S3_BUCKET is required", file=sys.stderr)
        return 2
    if A and INSTANCE == A:
        print("refusing A's instance", file=sys.stderr)
        return 2
    if not os.path.isfile(BIN):
        print("missing binary", BIN, file=sys.stderr)
        return 2
    want = run(["shasum", "-a", "256", BIN]).split()[0]
    kind = run(["file", BIN])
    if "aarch64" not in kind:
        print("not aarch64:", kind, file=sys.stderr)
        return 2
    print("local_sha", want)
    print("backup", BACKUP)
    print("s3_key", KEY)
    run(["aws", "s3", "cp", BIN, f"{BUCKET}/{KEY}", "--region", REGION_S3, "--only-show-errors"])
    print("uploaded", KEY)
    url = run(
        [
            "aws",
            "s3",
            "presign",
            f"{BUCKET}/{KEY}",
            "--expires-in",
            "300",
            "--region",
            REGION_S3,
        ]
    )
    if "X-Amz-" not in url:
        print("presign_missing_sig", file=sys.stderr)
        return 1
    dest = "/tmp/mirror-detect.next"
    fetch = "python3 -c " + json.dumps(
        "import urllib.request; urllib.request.urlretrieve(%s, %s)"
        % (json.dumps(url), json.dumps(dest))
    )
    remote = f"""set -euo pipefail
{fetch}
file {dest}
sha256sum {dest}
test "$(sha256sum {dest} | awk '{{print $1}}')" = "{want}"
systemctl stop mirror-detect
cp -a /opt/radar/mirror/mirror-detect /opt/radar/mirror/{BACKUP}
install -m 755 {dest} /opt/radar/mirror/mirror-detect
sha256sum /opt/radar/mirror/mirror-detect /opt/radar/mirror/{BACKUP}
python3 - <<'PY'
from pathlib import Path
env = Path("/var/lib/mirror/mirror.env")
lines = [ln.split("=", 1)[0] for ln in env.read_text().splitlines() if "=" in ln]
print("env_keys", " ".join(sorted(lines)))
print("direct_token_set", "MIRROR_DIRECT_TOKEN" in lines)
print("pons_curve_set", "MIRROR_SWAPPER_PONS_CURVE" in lines)
print("control", Path("/var/lib/mirror/control.json").read_text().strip())
PY
systemctl start mirror-detect
sleep 3
systemctl is-active mirror-detect
systemctl show mirror-detect -p NRestarts -p MainPID
sha256sum /opt/radar/mirror/mirror-detect
"""
    return ssm(remote, 90)


if __name__ == "__main__":
    sys.exit(main())
