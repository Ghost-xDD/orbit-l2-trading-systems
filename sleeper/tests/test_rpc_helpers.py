"""Receipt and eth_call helpers. No sockets: the transport is stubbed."""

from __future__ import annotations

from typing import Any

from rpc import JsonRpc

TOKEN = "0x1234567890123456789012345678901234567890"


class _Stub(JsonRpc):
    def __init__(self, result: Any) -> None:
        self.url = "stub"
        self.timeout = 1.0
        self.result = result
        self.calls: list[tuple[str, list]] = []

    def call(self, method: str, params: list | None = None) -> Any:
        self.calls.append((method, params or []))
        return self.result


def test_get_receipt_returns_none_when_not_mined():
    stub = _Stub(None)
    assert stub.get_receipt("0xabc") is None
    assert stub.calls[0][0] == "eth_getTransactionReceipt"


def test_get_receipt_returns_the_receipt_dict():
    stub = _Stub({"status": "0x1", "to": TOKEN})
    receipt = stub.get_receipt("0xabc")
    assert receipt is not None
    assert receipt["to"] == TOKEN


def test_call_contract_decodes_hex_result_to_bytes():
    stub = _Stub("0x" + "00" * 31 + "2a")
    out = stub.call_contract(TOKEN, bytes.fromhex("70a08231"))
    assert int.from_bytes(out, "big") == 42
    method, params = stub.calls[0]
    assert method == "eth_call"
    assert params[0]["data"] == "0x70a08231"
    assert params[1] == "latest"


def test_call_contract_tolerates_empty_result():
    assert _Stub(None).call_contract(TOKEN, b"\x01") == b""
