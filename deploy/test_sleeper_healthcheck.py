"""Sleeper systemd units, installer contracts, and health probe."""

from __future__ import annotations

import os
import stat
import subprocess
import unittest
from pathlib import Path

from deploy.sleeper_healthcheck import (
    STALL_SECS,
    boot_paused_ok,
    build_failures,
    collect,
    notification_for,
)

ROOT = Path(__file__).resolve().parents[1]
DEPLOY = ROOT / "deploy"
PUBLIC_FEED = "wss://feed.mainnet.chain.robinhood.com"
DUAL_FEED = f"{PUBLIC_FEED},{PUBLIC_FEED}"
KILLED_CRATES = (
    "desk-hopper",
    "pons-grad",
    "dormant-pump",
    "dafc-hopper",
    "instant-sniper",
)
FORBIDDEN_INSTALLER = (
    "docker compose",
    "deploy.sh",
    "deploy/deploy.sh",
    "systemctl start radar",
    "systemctl enable radar",
    "0.0.0.0:9642",
    "EnvironmentFile=/opt/radar/.env",
)


def _read(name: str) -> str:
    return (DEPLOY / name).read_text(encoding="utf-8")


def _healthy_status(**overrides):
    status = {
        "effective_master": "paused",
        "requested_master": "paused",
        "feed": {
            "relay": "up",
            "last_sequence_age_s": 2,
            "fallback": "idle",
        },
        "clock_offset_ms": 4,
    }
    feed = dict(status["feed"])
    feed.update(overrides.pop("feed", {}))
    status.update(overrides)
    status["feed"] = feed
    return status


class UnitFileTests(unittest.TestCase):
    def test_feed_unit_binds_localhost_chain_and_dual_public_url(self):
        text = _read("sleeper-feed.service")
        self.assertIn("Type=simple", text)
        self.assertIn("Restart=always", text)
        self.assertIn("MemoryMax=512M", text)
        self.assertIn("/usr/local/bin/sleeper-feed-relay", text)
        self.assertIn("offchainlabs/nitro-node:v3.11.3-beb2108", text)
        self.assertIn("--chain.id=4663", text)
        self.assertIn(f"--node.feed.input.url={DUAL_FEED}", text)
        self.assertIn("--node.feed.output.addr=127.0.0.1", text)
        self.assertIn("--node.feed.output.port=9642", text)
        self.assertIn("127.0.0.1", text)
        self.assertIn("LogRateLimitIntervalSec=30s", text)
        self.assertIn("LogRateLimitBurst=200", text)
        self.assertNotIn("0.0.0.0", text)
        self.assertNotIn("BindsTo=", text)
        self.assertNotIn("sleeper.service", text.split("[Service]")[0])

    def test_mirror_detect_unit_restarts_after_feed_without_unpause(self):
        text = _read("mirror-detect.service")
        self.assertIn("Type=simple", text)
        self.assertIn("Restart=always", text)
        self.assertIn("RestartSec=20", text)
        self.assertIn("TimeoutStopSec=5", text)
        self.assertIn("After=network-online.target", text)
        self.assertIn("Wants=network-online.target", text)
        self.assertNotIn("sleeper-feed.service", text)
        self.assertNotIn("ExecStartPre=", text)
        self.assertIn("ExecStart=/var/lib/mirror/run-live.sh", text)
        self.assertIn("detect.pid", text)
        self.assertNotIn("BindsTo=", text)
        self.assertNotIn("--unpause", text)
        self.assertNotIn("0.0.0.0", text)
        self.assertNotIn("EnvironmentFile=", text)
        self.assertNotIn("mirror.service", text)
        self.assertNotIn("radar.service", text)

    def test_run_live_wrapper_has_no_unpause(self):
        text = _read("run-live.sh")
        self.assertIn(". /var/lib/mirror/mirror.env", text)
        self.assertIn("exec /opt/radar/mirror/mirror-detect live --seconds 0", text)
        self.assertIn("--roster /var/lib/mirror/roster.json", text)
        self.assertIn("--state /var/lib/mirror/state.json", text)
        self.assertIn("--tape /var/lib/mirror/tape.jsonl", text)
        self.assertNotIn("--unpause", text)
        self.assertNotIn("0.0.0.0", text)

    def test_mirror_dash_unit_loopback_optional_dash_env(self):
        text = _read("mirror-dash.service")
        self.assertIn("Type=simple", text)
        self.assertIn("Restart=always", text)
        self.assertIn("WorkingDirectory=/var/lib/mirror", text)
        self.assertIn("Environment=MIRROR_DIR=/var/lib/mirror", text)
        self.assertIn("Environment=MIRROR_DASH_HOST=127.0.0.1", text)
        self.assertIn("Environment=MIRROR_DASH_PORT=8790", text)
        self.assertIn("EnvironmentFile=-/var/lib/mirror/dash.env", text)
        self.assertIn("ExecStart=/usr/bin/python3 /opt/radar/mirror/dash.py", text)
        self.assertNotIn("0.0.0.0", text)
        self.assertNotIn("EnvironmentFile=/var/lib/mirror/mirror.env", text)
        self.assertNotIn("mirror.service", text)
        self.assertNotIn("radar.service", text)
        self.assertNotIn("--unpause", text)

    def test_mirror_ssm_run_reads_instance_from_env(self):
        text = _read("mirror-ssm-run.py")
        self.assertIn("MIRROR_INSTANCE", text)
        self.assertIn("X-Amz-", text)
        self.assertIn("REFUSING TO PRINT OUTPUT", text)
        self.assertNotIn("0.0.0.0", text)

    def test_mirror_box_install_syntax_and_contracts(self):
        script = DEPLOY / "mirror-box-install.sh"
        self.assertTrue(script.is_file())
        chk = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
        self.assertEqual(0, chk.returncode, chk.stderr)
        text = script.read_text(encoding="utf-8")
        for forbidden in (
            "deploy.sh",
            "radar.service",
            "sleeper.service",
            "mirror.service",
            "0.0.0.0",
            "EnvironmentFile=/var/lib/mirror/mirror.env",
            "MIRROR_WALLET_KEY",
        ):
            self.assertNotIn(forbidden, text)
        self.assertIn("sleeper-feed", text)
        self.assertNotIn("systemctl enable --now mirror-detect", text)
        self.assertNotIn("systemctl enable --now mirror-dash", text)

    def test_mirror_box_install_dry_run_creates_dirs_and_units(self):
        import tempfile

        script = DEPLOY / "mirror-box-install.sh"
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            relay = root / "relay.bin"
            relay.write_bytes(b"#!/bin/true\n")
            relay.chmod(0o755)
            env = os.environ.copy()
            env["MIRROR_ROOT"] = str(root)
            env["SKIP_PRIVILEGED"] = "1"
            env["RELAY_SRC"] = str(relay)
            result = subprocess.run(
                ["bash", str(script)],
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(0, result.returncode, result.stdout + result.stderr)
            mirror = root / "var" / "lib" / "mirror"
            self.assertTrue(mirror.is_dir())
            self.assertEqual(0o700, stat.S_IMODE(mirror.stat().st_mode))
            self.assertTrue((root / "opt" / "radar" / "mirror").is_dir())
            sysd = root / "etc" / "systemd" / "system"
            self.assertTrue((sysd / "sleeper-feed.service").is_file())
            self.assertTrue((sysd / "mirror-detect.service").is_file())
            self.assertTrue((sysd / "mirror-dash.service").is_file())
            self.assertTrue((mirror / "run-live.sh").is_file())
            self.assertFalse((mirror / "mirror.env").exists())
            self.assertFalse((mirror / "roster.json").exists())
            installed = root / "usr" / "local" / "bin" / "sleeper-feed-relay"
            self.assertTrue(installed.is_file())

    def test_sleeper_unit_wants_feed_without_bindsto_and_uses_sleeper_env(self):
        text = _read("sleeper.service")
        self.assertIn("Type=simple", text)
        self.assertIn("Restart=always", text)
        self.assertIn("Wants=sleeper-feed.service", text)
        self.assertIn("After=sleeper-feed.service", text)
        self.assertIn("After=sleeper-feed.service network-online.target", text)
        self.assertNotIn("BindsTo=", text)
        self.assertIn("EnvironmentFile=/var/lib/sleeper/sleeper.env", text)
        self.assertNotIn("/opt/radar/.env", text)
        self.assertIn("User=sleeper", text)
        self.assertIn("NoNewPrivileges=true", text)
        self.assertIn("PrivateTmp=true", text)
        self.assertIn("ProtectSystem=strict", text)
        self.assertIn("ReadWritePaths=/var/lib/sleeper", text)
        self.assertIn("WorkingDirectory=/opt/radar/sleeper", text)
        self.assertIn("ExecStart=/opt/radar/sleeper/.venv/bin/python -m app", text)
        self.assertNotIn("/usr/bin/python3", text)
        self.assertNotIn(PUBLIC_FEED, text)

    def test_health_timer_is_oneshot_minute_and_uses_sleeper_env(self):
        timer = _read("sleeper-healthcheck.timer")
        service = _read("sleeper-healthcheck.service")
        self.assertIn("OnUnitActiveSec=1min", timer)
        self.assertIn("Unit=sleeper-healthcheck.service", timer)
        self.assertIn("Type=oneshot", service)
        self.assertIn(
            "ExecStart=/usr/bin/python3 /opt/radar/deploy/sleeper_healthcheck.py",
            service,
        )
        self.assertIn("EnvironmentFile=/var/lib/sleeper/sleeper.env", service)
        self.assertNotIn("/opt/radar/.env", service)
        self.assertIn("ReadWritePaths=/var/lib/sleeper-health", service)
        self.assertNotIn(PUBLIC_FEED, service)
        self.assertNotIn(PUBLIC_FEED, timer)


class BuildFailuresTests(unittest.TestCase):
    def test_healthy_inputs_have_no_failures(self):
        self.assertEqual([], build_failures("active", _healthy_status()))

    def test_process_down(self):
        failures = build_failures("inactive", _healthy_status())
        self.assertIn("sleeper.service is inactive", failures)

    def test_sequence_stall_over_15s(self):
        failures = build_failures(
            "active",
            _healthy_status(feed={"last_sequence_age_s": STALL_SECS + 1}),
        )
        self.assertTrue(any("sequence stall" in item for item in failures))
        self.assertTrue(any(str(STALL_SECS + 1) in item for item in failures))

    def test_sequence_age_at_threshold_is_ok(self):
        self.assertEqual(
            [],
            build_failures(
                "active",
                _healthy_status(feed={"last_sequence_age_s": STALL_SECS}),
            ),
        )

    def test_missing_age_while_active_is_not_stall(self):
        failures = build_failures(
            "active",
            _healthy_status(feed={"last_sequence_age_s": None}),
        )
        self.assertEqual([], failures)

    def test_collect_skips_urlopen_when_unit_not_active(self):
        def unit_state():
            return "inactive"

        def urlopen(*_args, **_kwargs):
            raise AssertionError("dashboard GET must not run when unit is not active")

        failures = collect(unit_state=unit_state, urlopen=urlopen)
        self.assertIn("sleeper.service is inactive", failures)

    def test_collect_urlopens_when_unit_active(self):
        opened: list[object] = []

        def unit_state():
            return "active"

        class _Resp:
            def __enter__(self):
                return self

            def __exit__(self, *_a):
                return None

            def read(self):
                import json

                return json.dumps(_healthy_status()).encode()

        def urlopen(url, timeout=5):
            opened.append((url, timeout))
            return _Resp()

        failures = collect(unit_state=unit_state, urlopen=urlopen)
        self.assertEqual([], failures)
        self.assertEqual(1, len(opened))

    def test_clock_offset_over_20ms(self):
        failures = build_failures("active", _healthy_status(clock_offset_ms=21))
        self.assertTrue(any("clock offset" in item for item in failures))
        failures = build_failures("active", _healthy_status(clock_offset_ms=-21))
        self.assertTrue(any("clock offset" in item for item in failures))

    def test_clock_offset_at_20ms_is_ok(self):
        self.assertEqual(
            [],
            build_failures("active", _healthy_status(clock_offset_ms=20)),
        )

    def test_fallback_with_stall_is_failure(self):
        failures = build_failures(
            "active",
            _healthy_status(
                feed={"fallback": "rpc", "last_sequence_age_s": STALL_SECS + 1}
            ),
        )
        self.assertTrue(any("fallback" in item for item in failures))

    def test_fallback_idle_is_not_a_fallback_failure(self):
        failures = build_failures(
            "active",
            _healthy_status(
                feed={"fallback": "idle", "last_sequence_age_s": STALL_SECS + 1}
            ),
        )
        self.assertTrue(any("sequence stall" in item for item in failures))
        self.assertFalse(any("fallback" in item for item in failures))

    def test_minute_timer_does_not_alert_boot_paused(self):
        failures = build_failures(
            "active",
            _healthy_status(effective_master="paused", requested_master="armed"),
        )
        self.assertEqual([], failures)
        self.assertFalse(any("paused" in item for item in failures))

    def test_boot_paused_ok_helper(self):
        self.assertTrue(boot_paused_ok("paused"))
        self.assertFalse(boot_paused_ok("armed"))


class NotificationTests(unittest.TestCase):
    def test_first_failure_notifies(self):
        notice, state = notification_for({}, ["sleeper.service is inactive"], now=1000)
        self.assertEqual("failure", notice)
        self.assertEqual(1000, state["last_notified"])

    def test_identical_failure_is_suppressed_during_cooldown(self):
        previous = {"failures": ["sleeper.service is inactive"], "last_notified": 900}
        notice, _ = notification_for(
            previous, ["sleeper.service is inactive"], now=1000
        )
        self.assertIsNone(notice)

    def test_changed_failure_notifies_immediately(self):
        previous = {"failures": ["sleeper.service is inactive"], "last_notified": 990}
        notice, _ = notification_for(previous, ["sequence stall (16s)"], now=1000)
        self.assertEqual("failure", notice)

    def test_recovery_notifies_once(self):
        previous = {"failures": ["sleeper.service is inactive"], "last_notified": 990}
        notice, state = notification_for(previous, [], now=1000)
        self.assertEqual("recovery", notice)
        self.assertEqual([], state["failures"])

    def test_first_healthy_run_arms(self):
        notice, state = notification_for({}, [], now=1000)
        self.assertEqual("armed", notice)
        self.assertTrue(state.get("armed"))

    def test_later_healthy_run_stays_silent(self):
        previous = {"failures": [], "last_notified": 900, "armed": True}
        notice, _ = notification_for(previous, [], now=1000)
        self.assertIsNone(notice)


class SourceContractTests(unittest.TestCase):
    def test_installer_forbids_compose_deploy_and_radar_start(self):
        text = _read("install-sleeper.sh")
        for needle in FORBIDDEN_INSTALLER:
            self.assertNotIn(needle, text, needle)

    def test_healthcheck_does_not_call_docker_or_radar(self):
        text = _read("sleeper_healthcheck.py")
        self.assertNotIn("docker compose", text)
        self.assertNotIn("docker-compose", text)
        self.assertNotIn("radar.service", text)
        self.assertNotIn(PUBLIC_FEED, text)

    def test_sleeper_python_omits_public_feed_url(self):
        offenders = []
        for path in (ROOT / "sleeper").rglob("*.py"):
            if "__pycache__" in path.parts:
                continue
            if PUBLIC_FEED in path.read_text(encoding="utf-8"):
                offenders.append(str(path.relative_to(ROOT)))
        self.assertEqual([], offenders)

    def test_app_has_main_and_live_defaults_off(self):
        text = (ROOT / "sleeper" / "app.py").read_text(encoding="utf-8")
        self.assertIn("def main(", text)
        self.assertIn('if __name__ == "__main__"', text)
        self.assertIn("ExitEngine", text)
        self.assertIn("live=use_live", text)
        self.assertNotIn(PUBLIC_FEED, text)


def _write_exec(path: Path, body: str) -> Path:
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IEXEC)
    return path


def _fake_docker(tmp_path: Path, before: str, after: str) -> Path:
    marker = tmp_path / "docker-calls"
    script = tmp_path / "fake-docker"
    _write_exec(
        script,
        f"""#!/bin/bash
if [[ "$1" == "create" ]]; then
  echo extractcid
  exit 0
fi
if [[ "$1" == "cp" ]]; then
  dest="${{!#}}"
  printf '#!/bin/true\\n' > "$dest"
  chmod +x "$dest"
  exit 0
fi
if [[ "$1" == "rm" ]]; then
  exit 0
fi
marker="{marker}"
n=0
if [[ -f "$marker" ]]; then
  n=$(cat "$marker")
fi
n=$((n + 1))
echo "$n" > "$marker"
if [[ "$n" -eq 1 ]]; then
  cat <<'BEOF'
{before.rstrip()}
BEOF
else
  cat <<'AEOF'
{after.rstrip()}
AEOF
fi
""",
    )
    return script


def _install_env(tmp_path: Path, docker: Path) -> dict[str, str]:
    relay = _write_exec(tmp_path / "sleeper-feed-relay", "#!/bin/true\n")
    sysctl = _write_exec(
        tmp_path / "systemctl",
        "#!/bin/bash\necho systemctl-called >> \"$(dirname \"$0\")/sysctl.log\"\nexit 1\n",
    )
    useradd = _write_exec(
        tmp_path / "useradd",
        "#!/bin/bash\necho useradd-called >> \"$(dirname \"$0\")/useradd.log\"\nexit 1\n",
    )
    env = os.environ.copy()
    env.update(
        {
            "DRY_RUN": "1",
            "DEST_SYSTEMD": str(tmp_path / "systemd"),
            "DEST_VAR": str(tmp_path / "var"),
            "DOCKER": str(docker),
            "RELAY_BIN": str(relay),
            "SYSTEMCTL": str(sysctl),
            "USERADD": str(useradd),
        }
    )
    return env


def _run_installer(env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(DEPLOY / "install-sleeper.sh")],
        cwd=str(ROOT),
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def _snapshot(*rows: str) -> str:
    return "\n".join(rows)


class InstallerDryRunTests(unittest.TestCase):
    def test_unchanged_docker_set_exits_0_and_skips_systemctl(self):
        import tempfile

        with tempfile.TemporaryDirectory() as raw:
            tmp_path = Path(raw)
            snap = _snapshot(
                "radar-core-1 running",
                "desk-hopper exited",
                "pons-grad exited",
                "dormant-pump exited",
                "dafc-hopper exited",
                "instant-sniper exited",
            )
            docker = _fake_docker(tmp_path, snap, snap)
            env = _install_env(tmp_path, docker)
            result = _run_installer(env)
            self.assertEqual(0, result.returncode, result.stderr)
            self.assertFalse((tmp_path / "sysctl.log").exists())
            self.assertFalse((tmp_path / "useradd.log").exists())
            dest_sys = tmp_path / "systemd"
            self.assertTrue((dest_sys / "sleeper-feed.service").is_file())
            self.assertTrue((dest_sys / "sleeper.service").is_file())
            self.assertTrue((dest_sys / "sleeper-healthcheck.service").is_file())
            self.assertTrue((dest_sys / "sleeper-healthcheck.timer").is_file())
            env_file = tmp_path / "var" / "sleeper" / "sleeper.env"
            self.assertTrue(env_file.is_file())
            self.assertEqual(0o600, stat.S_IMODE(env_file.stat().st_mode))
            text = env_file.read_text(encoding="utf-8")
            self.assertIn("SLEEPER_PRIVATE_KEY", text)
            self.assertIn("SLEEPER_CONTROL_TOKEN", text)
            self.assertIn("SLEEPER_FEED_WS=ws://127.0.0.1:9642/feed", text)
            self.assertIn("SLEEPER_LIVE=0", text)
            self.assertIn("TELEGRAM_HEALTH_CHAT_ID", text)
            self.assertTrue((tmp_path / "var" / "sleeper-health").is_dir())

    def test_docker_set_change_exits_1(self):
        import tempfile

        with tempfile.TemporaryDirectory() as raw:
            tmp_path = Path(raw)
            before = _snapshot("radar-core-1 running", "desk-hopper exited")
            after = _snapshot(
                "radar-core-1 running",
                "desk-hopper exited",
                "sleeper-feed running",
            )
            docker = _fake_docker(tmp_path, before, after)
            result = _run_installer(_install_env(tmp_path, docker))
            self.assertEqual(1, result.returncode, result.stdout + result.stderr)

    def test_killed_crate_state_change_exits_1(self):
        import tempfile

        with tempfile.TemporaryDirectory() as raw:
            tmp_path = Path(raw)
            before = _snapshot(
                "desk-hopper exited",
                "pons-grad exited",
                "dormant-pump exited",
                "dafc-hopper exited",
                "instant-sniper exited",
            )
            after = _snapshot(
                "desk-hopper running",
                "pons-grad exited",
                "dormant-pump exited",
                "dafc-hopper exited",
                "instant-sniper exited",
            )
            docker = _fake_docker(tmp_path, before, after)
            result = _run_installer(_install_env(tmp_path, docker))
            self.assertEqual(1, result.returncode, result.stdout + result.stderr)
            self.assertTrue(
                any(name in (result.stdout + result.stderr) for name in KILLED_CRATES)
                or "docker" in (result.stdout + result.stderr).lower()
            )

    def test_does_not_overwrite_existing_env(self):
        import tempfile

        with tempfile.TemporaryDirectory() as raw:
            tmp_path = Path(raw)
            snap = _snapshot("radar-core-1 running")
            docker = _fake_docker(tmp_path, snap, snap)
            env = _install_env(tmp_path, docker)
            env_path = tmp_path / "var" / "sleeper" / "sleeper.env"
            env_path.parent.mkdir(parents=True)
            env_path.write_text("EXISTING=1\n", encoding="utf-8")
            result = _run_installer(env)
            self.assertEqual(0, result.returncode, result.stderr)
            self.assertEqual("EXISTING=1\n", env_path.read_text(encoding="utf-8"))

    def test_missing_relay_binary_extracts_from_pinned_image(self):
        import tempfile

        with tempfile.TemporaryDirectory() as raw:
            tmp_path = Path(raw)
            snap = _snapshot("radar-core-1 running")
            docker = _fake_docker(tmp_path, snap, snap)
            env = _install_env(tmp_path, docker)
            missing = tmp_path / "extracted-relay"
            env["RELAY_BIN"] = str(missing)
            result = _run_installer(env)
            self.assertEqual(0, result.returncode, result.stdout + result.stderr)
            self.assertTrue(missing.is_file())
            combined = result.stdout + result.stderr
            self.assertIn("offchainlabs/nitro-node:v3.11.3-beb2108", combined)
            self.assertNotIn("sleeper-feed running", combined)

    def test_missing_relay_extract_failure_exits_1(self):
        import tempfile

        with tempfile.TemporaryDirectory() as raw:
            tmp_path = Path(raw)
            snap = _snapshot("radar-core-1 running")
            docker = _write_exec(
                tmp_path / "bad-docker",
                """#!/bin/bash
if [[ "$1" == "ps" ]]; then
  echo 'radar-core-1 running'
  exit 0
fi
echo fail-create >&2
exit 1
""",
            )
            env = _install_env(tmp_path, docker)
            env["DOCKER"] = str(docker)
            env["RELAY_BIN"] = str(tmp_path / "no-such-relay")
            result = _run_installer(env)
            self.assertEqual(1, result.returncode)
            combined = result.stdout + result.stderr
            self.assertIn("extract failed", combined)
            self.assertIn("offchainlabs/nitro-node:v3.11.3-beb2108", combined)


if __name__ == "__main__":
    unittest.main()
