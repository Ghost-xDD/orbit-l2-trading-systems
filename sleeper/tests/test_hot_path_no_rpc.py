"""Healthy scheduled shadow fire must not touch RPC; fallback is injected."""

from __future__ import annotations

from pathlib import Path

from tests.test_fire_predicate import (
    FEED_ENVELOPE,
    _cohort,
    arm_clock,
    launch_batch,
    make_fire,
)
from state import SKIPPED_LATE


class RpcSpy:
    def __init__(self, blocks: dict | None = None) -> None:
        self.calls: list[tuple] = []
        self.blocks = blocks or {}

    def get_block(self, block_id):
        self.calls.append(("eth_getBlockByNumber", block_id))
        return self.blocks.get(block_id)

    def eth_getTransactionReceipt(self, *_a, **_k):
        self.calls.append(("eth_getTransactionReceipt",))
        raise AssertionError("receipt is not on the shadow path")

    def getLaunchedToken(self, *_a, **_k):
        self.calls.append(("getLaunchedToken",))
        raise AssertionError("getLaunchedToken is not on the shadow path")

    def eth_getLogs(self, *_a, **_k):
        self.calls.append(("eth_getLogs",))
        raise AssertionError("eth_getLogs is not on the shadow path")


def test_scheduled_shadow_does_not_call_block_receipt_or_logs(tmp_path: Path):
    cohort = _cohort("flockfall")
    spy = RpcSpy()
    fire, fake, owner = make_fire(
        tmp_path, armed={cohort["from"]}, get_block=spy.get_block
    )
    arm_clock(fake, cohort["timestamp"])
    fire.on_batch(launch_batch(cohort))
    fake._wall = cohort["timestamp"] + 1.025
    fire.tick()
    assert spy.calls == []
    assert fire.intents
    assert owner.peek_next() == 0
    src = Path(__file__).resolve().parents[1] / "fire.py"
    text = src.read_text()
    assert "eth_getBlockByNumber" not in text
    assert "eth_getTransactionReceipt" not in text
    assert "getLaunchedToken" not in text
    assert "eth_getLogs" not in text
    assert "eth_sendRawTransaction" not in text
    assert "SLEEPER_PRIVATE_KEY" not in text


def test_rpc_fallback_after_five_second_silence_crawls_latest_minus_two(tmp_path: Path):
    cohort = _cohort("flockfall")
    ts = int(cohort["timestamp"])
    rpc_tx = {
        "hash": cohort["launch_tx"],
        "from": cohort["from"],
        "to": cohort["to"],
        "input": cohort["launch_input"],
        "value": hex(int(cohort["launch_value"])),
    }
    spy = RpcSpy(
        blocks={
            "latest": {"number": 100, "timestamp": ts, "transactions": []},
            98: {"number": 98, "timestamp": ts, "transactions": [rpc_tx]},
        }
    )
    fire, fake, _owner = make_fire(
        tmp_path, armed={cohort["from"]}, get_block=spy.get_block
    )
    fire.ingest(FEED_ENVELOPE.read_text())
    fake._monotonic += 5.0
    fake._wall = ts + 1.025
    fire.tick()
    assert ("eth_getBlockByNumber", "latest") in spy.calls
    assert ("eth_getBlockByNumber", 98) in spy.calls
    assert not any(call[0] == "eth_getTransactionReceipt" for call in spy.calls)
    assert fire.intents
    assert fire.intents[0].detect_source == "rpc"
    assert fire.intents[0].to.lower() == cohort["curve"].lower()


def test_rpc_fallback_after_deadline_tapes_skipped_late_only(tmp_path: Path):
    cohort = _cohort("flockfall")
    ts = int(cohort["timestamp"])
    rpc_tx = {
        "hash": cohort["launch_tx"],
        "from": cohort["from"],
        "to": cohort["to"],
        "input": cohort["launch_input"],
        "value": hex(int(cohort["launch_value"])),
    }
    spy = RpcSpy(
        blocks={
            "latest": {"number": 50, "timestamp": ts + 5, "transactions": []},
            48: {"number": 48, "timestamp": ts, "transactions": [rpc_tx]},
        }
    )
    fire, fake, owner = make_fire(
        tmp_path, armed={cohort["from"]}, get_block=spy.get_block
    )
    fire.ingest(FEED_ENVELOPE.read_text())
    fake._monotonic += 5.0
    fake._wall = ts + 2.0
    fire.tick()
    assert fire.intents == []
    reasons = [row.reason for row in owner.snapshot().tape]
    assert reasons == [SKIPPED_LATE]
    assert cohort["launch_tx"] not in owner.snapshot().attempted
