"""JSON-RPC helper for RH exec send + balance + latest-2 fallback."""

from __future__ import annotations

from typing import Any

import httpx
from eth_utils import to_checksum_address

CHAIN_ID = 4663
SEQUENCER_HTTP = "https://sequencer.mainnet.chain.robinhood.com"


def _hex_int(value: Any) -> int:
    if value is None:
        return 0
    if isinstance(value, int):
        return value
    text = str(value)
    if text.startswith(("0x", "0X")):
        return int(text, 16)
    return int(text)


class JsonRpc:
    """One keep-alive client per endpoint.

    A `httpx.Client` per call cost a fresh DNS/TCP/TLS handshake on every
    request, including inside the 225ms entry window. The connection is
    established once and kept warm.
    """

    def __init__(self, url: str, timeout: float = 8.0) -> None:
        self.url = url
        self.timeout = timeout
        limits = httpx.Limits(max_keepalive_connections=4, max_connections=8)
        self._client = httpx.Client(
            timeout=timeout,
            limits=limits,
            headers={"content-type": "application/json"},
        )

    def call(self, method: str, params: list[Any] | None = None) -> Any:
        payload = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params or []}
        response = self._client.post(self.url, json=payload)
        response.raise_for_status()
        body = response.json()
        if body.get("error"):
            raise RuntimeError(body["error"])
        return body.get("result")

    def warm(self) -> bool:
        """Open the socket before the hot path needs it."""
        try:
            self.call("eth_chainId")
            return True
        except Exception:
            return False

    def close(self) -> None:
        self._client.close()

    def get_block(self, number: Any) -> dict[str, Any] | None:
        tag = number
        if isinstance(number, int):
            tag = hex(number)
        result = self.call("eth_getBlockByNumber", [tag, True])
        return result if isinstance(result, dict) else None

    def get_balance(self, addr: str) -> int:
        result = self.call("eth_getBalance", [to_checksum_address(addr), "latest"])
        return _hex_int(result)

    def get_receipt(self, tx_hash: str) -> dict[str, Any] | None:
        """None means "not mined yet", never "failed". A raise means transport."""
        result = self.call("eth_getTransactionReceipt", [tx_hash])
        return result if isinstance(result, dict) else None

    def call_contract(self, to: str, data: bytes) -> bytes:
        result = self.call(
            "eth_call",
            [{"to": to_checksum_address(to), "data": "0x" + data.hex()}, "latest"],
        )
        text = str(result or "0x")
        return bytes.fromhex(text[2:]) if text.startswith("0x") else b""

    def send_raw(self, raw: bytes) -> str:
        hex_raw = "0x" + raw.hex()
        result = self.call("eth_sendRawTransaction", [hex_raw])
        return str(result)


_CLIENTS: dict[str, JsonRpc] = {}


def client_for(url: str) -> JsonRpc:
    """Reuse one warm client per endpoint. Never build one inside a send."""
    existing = _CLIENTS.get(url)
    if existing is None:
        existing = JsonRpc(url)
        _CLIENTS[url] = existing
    return existing


def send_raw_exec_then_sequencer(
    raw: bytes,
    *,
    exec_url: str,
    sequencer_url: str = SEQUENCER_HTTP,
) -> str:
    try:
        return client_for(exec_url).send_raw(raw)
    except Exception:
        return client_for(sequencer_url).send_raw(raw)
