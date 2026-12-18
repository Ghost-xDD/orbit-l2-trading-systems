#!/usr/bin/env python3
"""Run a remote shell via SSM. Do not print secrets or signed URLs."""
import json
import os
import subprocess
import sys
import time

instance = os.environ.get("MIRROR_INSTANCE", "").strip()
if not instance:
    print("MIRROR_INSTANCE is required", file=sys.stderr)
    sys.exit(2)
region = os.environ.get("MIRROR_SSM_REGION", "us-east-2")
script = sys.stdin.read()
timeout = int(sys.argv[1]) if len(sys.argv) > 1 else 90
params_path = "/tmp/mirror-ssm-params.json"
with open(params_path, "w") as f:
    json.dump(
        {
            "InstanceIds": [instance],
            "DocumentName": "AWS-RunShellScript",
            "TimeoutSeconds": timeout,
            "Parameters": {"commands": [script]},
        },
        f,
    )
cmd_id = subprocess.check_output(
    [
        "aws",
        "ssm",
        "send-command",
        "--region",
        region,
        "--cli-input-json",
        f"file://{params_path}",
        "--query",
        "Command.CommandId",
        "--output",
        "text",
    ],
    text=True,
).strip()
print("cmd_id", cmd_id)
deadline = time.time() + timeout + 30
last = None
while True:
    data = json.loads(
        subprocess.check_output(
            [
                "aws",
                "ssm",
                "get-command-invocation",
                "--region",
                region,
                "--command-id",
                cmd_id,
                "--instance-id",
                instance,
                "--output",
                "json",
            ],
            text=True,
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
            sys.exit(1)
        print("status", status)
        print(stdout)
        if stderr.strip():
            print("--- stderr ---")
            print(stderr)
        sys.exit(0 if status == "Success" else 1)
    if time.time() > deadline:
        print("timeout status", status)
        sys.exit(1)
    time.sleep(2)
