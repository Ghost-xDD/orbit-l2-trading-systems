import os
import unittest
from unittest import mock

from deploy.radar_healthcheck import (
    BACKLOG_SQL,
    build_failures,
    count_capacity_signal_lines,
    notification_for,
    outcome_tracker_is_enabled,
)


class BuildFailuresTests(unittest.TestCase):
    def test_backlog_query_uses_current_outcomes_schema(self):
        self.assertIn("o.return_5m IS NULL", BACKLOG_SQL)
        self.assertNotIn("o.horizon", BACKLOG_SQL)

    def test_backlog_query_excludes_rows_without_a_price_baseline(self):
        self.assertIn("l.launch_price_weth IS NOT NULL", BACKLOG_SQL)

    def test_backlog_query_excludes_given_up_poison_pills(self):
        # A token the tracker has given up on (eval_failures past the threshold)
        # is not drainable backlog; counting it would keep this alert stuck red.
        self.assertIn("eval_failures", BACKLOG_SQL)

    def test_healthy_inputs_have_no_failures(self):
        failures = build_failures(
            health={"status": "ok", "tasks": [{"name": "ingestion", "healthy": True}]},
            containers={"radar-core-1": "running", "radar-db-1": "running",
                        "radar-terminal-1": "running", "radar-bot-1": "running"},
            disk_percent=40,
            capacity_signals=0,
            outcome_timeouts=2,
            outcome_backlog=100,
        )
        self.assertEqual([], failures)

    def test_reports_each_unhealthy_signal(self):
        failures = build_failures(
            health={"status": "degraded", "tasks": [{"name": "ingestion", "healthy": False}]},
            containers={"radar-core-1": "exited"},
            disk_percent=95,
            capacity_signals=3,
            outcome_timeouts=25,
            outcome_backlog=250,
        )
        self.assertIn("core health status is degraded", failures)
        self.assertIn("health task ingestion is unhealthy", failures)
        self.assertIn("container radar-core-1 is exited", failures)
        self.assertIn("container radar-db-1 is missing", failures)
        self.assertIn("root disk usage exceeds 90%", failures)
        self.assertIn("Alchemy capacity errors detected", failures)
        self.assertIn("outcome timeout volume is high", failures)
        self.assertIn("outcome backlog exceeds 200", failures)

    def test_capacity_failure_fingerprint_is_stable_as_count_changes(self):
        common = {
            "health": {"status": "ok", "tasks": []},
            "containers": {name: "running" for name in (
                "radar-core-1", "radar-db-1", "radar-terminal-1", "radar-bot-1"
            )},
            "disk_percent": 40,
            "outcome_timeouts": 0,
            "outcome_backlog": 0,
        }
        first = build_failures(capacity_signals=3, **common)
        second = build_failures(capacity_signals=4, **common)
        self.assertEqual(first, second)

    def test_capacity_counter_ignores_info_noise_and_needs_capacity_phrase(self):
        logs = (
            # Real capacity signals on WARN/ERROR lines.
            "radar-core-1  | 2026-07-13T09:00:00.100Z  WARN radar_core::chain: "
            "alloy transport: HTTP error 429 Too Many Requests\n"
            "radar-core-1  | 2026-07-13T09:00:01.200Z  ERROR radar_core::chain: "
            "rate limit hit: exceeded its compute units per second capacity\n"
            # INFO noise: '429' only appears in the microsecond timestamp and a
            # wei amount. This was the false-positive source; must NOT count.
            "radar-core-1  | 2026-07-13T09:00:00.429871Z  INFO radar_core::pipeline: "
            "paper buy 429000000000000 wei\n"
            # A WARN line with no capacity phrase must NOT count.
            "radar-core-1  | 2026-07-13T09:00:02.000Z  WARN radar_core::pipeline: "
            "gate rejected token 0x429abc\n"
        )
        self.assertEqual(2, count_capacity_signal_lines(logs))

    def test_outcome_checks_are_skipped_while_tracker_is_disabled(self):
        # OUTCOME_TRACKER_ENABLED=false in prod since 2026-07-14 — once
        # nothing drains the backlog it sits permanently above 200, so both
        # outcome-related checks must go quiet rather than alert forever.
        failures = build_failures(
            health={"status": "ok", "tasks": []},
            containers={name: "running" for name in (
                "radar-core-1", "radar-db-1", "radar-terminal-1", "radar-bot-1"
            )},
            disk_percent=40,
            capacity_signals=0,
            outcome_timeouts=999,
            outcome_backlog=99999,
            outcome_tracker_enabled=False,
        )
        self.assertEqual([], failures)

    def test_outcome_checks_still_fire_when_tracker_is_enabled(self):
        failures = build_failures(
            health={"status": "ok", "tasks": []},
            containers={name: "running" for name in (
                "radar-core-1", "radar-db-1", "radar-terminal-1", "radar-bot-1"
            )},
            disk_percent=40,
            capacity_signals=0,
            outcome_timeouts=25,
            outcome_backlog=250,
            outcome_tracker_enabled=True,
        )
        self.assertIn("outcome timeout volume is high", failures)
        self.assertIn("outcome backlog exceeds 200", failures)

    def test_capacity_below_threshold_does_not_alert(self):
        failures = build_failures(
            health={"status": "ok", "tasks": []},
            containers={name: "running" for name in (
                "radar-core-1", "radar-db-1", "radar-terminal-1", "radar-bot-1"
            )},
            disk_percent=40,
            capacity_signals=2,
            outcome_timeouts=0,
            outcome_backlog=0,
        )
        self.assertEqual([], failures, "a couple of transient 429s must not alert")


class OutcomeTrackerEnabledTests(unittest.TestCase):
    def test_defaults_true_when_unset(self):
        with mock.patch.dict("os.environ", {}, clear=False):
            os.environ.pop("OUTCOME_TRACKER_ENABLED", None)
            self.assertTrue(outcome_tracker_is_enabled())

    def test_false_string_disables(self):
        with mock.patch.dict("os.environ", {"OUTCOME_TRACKER_ENABLED": "false"}):
            self.assertFalse(outcome_tracker_is_enabled())

    def test_true_string_enables(self):
        with mock.patch.dict("os.environ", {"OUTCOME_TRACKER_ENABLED": "true"}):
            self.assertTrue(outcome_tracker_is_enabled())


class NotificationTests(unittest.TestCase):
    def test_first_failure_notifies(self):
        notice, state = notification_for({}, ["core unavailable"], now=1000)
        self.assertEqual("failure", notice)
        self.assertEqual(1000, state["last_notified"])

    def test_identical_failure_is_suppressed_during_cooldown(self):
        previous = {"failures": ["core unavailable"], "last_notified": 900}
        notice, state = notification_for(previous, ["core unavailable"], now=1000)
        self.assertIsNone(notice)
        self.assertEqual(900, state["last_notified"])

    def test_changed_failure_notifies_immediately(self):
        previous = {"failures": ["core unavailable"], "last_notified": 990}
        notice, _ = notification_for(previous, ["database unavailable"], now=1000)
        self.assertEqual("failure", notice)

    def test_recovery_notifies_once(self):
        previous = {"failures": ["core unavailable"], "last_notified": 990}
        notice, state = notification_for(previous, [], now=1000)
        self.assertEqual("recovery", notice)
        self.assertEqual([], state["failures"])

    def test_healthy_state_stays_silent(self):
        notice, _ = notification_for({"failures": []}, [], now=1000)
        self.assertIsNone(notice)


if __name__ == "__main__":
    unittest.main()
