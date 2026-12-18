#!/usr/bin/env python3
"""Simulation gate (spec §6.2): eth_call each `mirror-encode` line at a block.

Usage: ./target/release/mirror-encode ... | python3 scripts/simulate_fire.py --from <owner EOA> [--block latest|<n>] [--override-balance 1ether]
Exit 1 if any call reverts with anything other than Slippage(), or if any call came back
as a JSON-RPC error that is not an EVM revert (`rpc_error`, counted separately — never a
fireability verdict). Exit 2 if the transport itself fails after `_post`'s retries.
Never prints the RPC URL (error messages are URL-scrubbed).

`NotPonsCurve()` (kind-3 hop whose meme/quote does not resolve to a Pons curve with that
`pairToken`) is an `other_revert`: it is a decoder/orientation defect, not a dead pool.

`--self-test` runs the offline classifier checks (no RPC) and exits.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from collections import defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from pull_tapes import _post, load_rpc  # noqa: E402

# MirrorSwapper custom errors (validation/src/MirrorSwapper.sol `error …;` block).
# Selectors pinned 2026-09-09 with `cast sig "<Name>()"`.
SLIPPAGE = "0x7dd37f70"

KNOWN = {
    "0x30cd7471": "NotOwner()",
    "0x6c25f7f8": "BadCallback()",
    "0x7dd37f70": "Slippage()",
    "0xd92e233d": "ZeroAddress()",
    "0x20a2d33d": "EmptyPath()",
    "0x6c0b2762": "BadDeltaSign()",
    "0xe8af08ce": "BrokenPath()",
    "0x1f2a2005": "ZeroAmount()",
    # kind 3: meme has no code / curve has no code / curve.factory() != PONS_FACTORY /
    # curve.token() != meme / curve.pairToken() != quote. Counted as other_revert.
    "0xc9a77de6": "NotPonsCurve()",
    # Bubbled from the Pons curve's own `buy`/`sell` guard once the curve has graduated
    # (`cast sig "CurveGraduated()"`). At `latest` this is the normal fate of a days-old
    # curve buy on the tape, not a defect — block-pinned at the leader's block it passes
    # (Task 22 pre-deploy simulation: 204/204). Still counted as other_revert so a live
    # gate run cannot hide behind it.
    "0x025ac17e": "CurveGraduated()",
}


ERROR_STRING = "0x08c379a0"  # Error(string)
PANIC = "0x4e487b71"  # Panic(uint256)
_URL_RE = re.compile(r"https?://\S+")


def _scrub(msg: object) -> str:
    """Never let a provider URL (which may carry a key) reach stdout."""
    return _URL_RE.sub("<url>", str(msg))[:120]


def decode_revert_data(data_hex: str) -> str:
    """Human label for a revert payload: known custom error, Error(string), Panic, or raw selector."""
    sel = data_hex[:10]
    if sel in KNOWN:
        return KNOWN[sel]
    body = data_hex[10:]
    if sel == ERROR_STRING and len(body) >= 128:
        try:
            # ABI: offset (32) | length (32) | bytes
            length = int(body[64:128], 16)
            raw = bytes.fromhex(body[128 : 128 + 2 * length])
            return f'Error("{raw.decode("utf-8", "replace")}")'
        except ValueError:
            pass
    if sel == PANIC and len(body) >= 64:
        return f"Panic(0x{int(body[:64], 16):x})"
    return sel or "?"


def classify_error(err: object) -> tuple[str, str]:
    """Pure classification of a JSON-RPC `error` object.

    A real EVM revert is code 3 or a message containing "execution reverted"/"revert";
    anything else (rate limit, bad params, provider hiccup) is `rpc_error` and must
    not be mistaken for a fireability verdict.
    """
    if not isinstance(err, dict):
        return ("rpc_error", f"code=? {_scrub(err)}")
    code = err.get("code")
    msg = str(err.get("message", ""))
    is_revert = code == 3 or "execution reverted" in msg.lower() or "revert" in msg.lower()
    if not is_revert:
        return ("rpc_error", f"code={code} {_scrub(msg)}".rstrip())
    data = err.get("data")
    data_hex = data if isinstance(data, str) and data.startswith("0x") else ""
    if data_hex:
        return ("revert", decode_revert_data(data_hex))
    return ("revert", _scrub(msg) or "?")


def block_param(block: str) -> str:
    """`eth_call` block parameter: a tag (`latest`, `pending`, …) as is, an integer
    (decimal or 0x-hex) as 0x-hex."""
    b = block.strip().lower()
    if b in ("latest", "pending", "earliest", "safe", "finalized"):
        return b
    return hex(int(b, 0))


def parse_override_wei(s: str) -> int:
    """`1ether` / `0.5ether` / `0x…` / decimal wei → integer wei."""
    raw = s.strip().lower()
    if raw.endswith("ether"):
        n = raw[: -len("ether")].strip()
        if not n:
            raise ValueError("override-balance: missing number before ether")
        if "." in n:
            whole, frac = n.split(".", 1)
            frac = (frac + "0" * 18)[:18]
            return int(whole or "0") * 10**18 + int(frac)
        return int(n) * 10**18
    return int(raw, 0)


def state_override(addr: str, wei: int) -> dict:
    """Alchemy/geth state-override: fund `addr` with `wei` for this eth_call only."""
    return {addr.lower(): {"balance": hex(wei)}}


def call(
    url: str,
    frm: str,
    to: str,
    data: str,
    value: str,
    block: str = "latest",
    override: dict | None = None,
) -> tuple[str, str]:
    params: list = [{"from": frm, "to": to, "data": data, "value": value}, block]
    if override:
        params.append(override)
    payload = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_call",
        "params": params,
    }
    res = _post(url, payload)
    if not isinstance(res, dict):
        return ("rpc_error", f"code=? non-object response ({type(res).__name__})")
    if res.get("error"):
        return classify_error(res["error"])
    return ("ok", str(res.get("result", "")))


def _self_test() -> None:
    """Offline checks of the pure classifier (no RPC)."""
    cases: list[tuple[object, tuple[str, str]]] = [
        ({"code": 3, "message": "execution reverted", "data": "0x7dd37f70"}, ("revert", "Slippage()")),
        ({"code": 3, "message": "execution reverted", "data": "0xc9a77de6"}, ("revert", "NotPonsCurve()")),
        ({"code": 3, "message": "execution reverted", "data": "0xe8af08ce"}, ("revert", "BrokenPath()")),
        ({"code": 3, "message": "execution reverted", "data": "0x025ac17e"}, ("revert", "CurveGraduated()")),
        (
            {
                "code": 3,
                "message": "execution reverted",
                "data": "0x08c379a0"
                + "0000000000000000000000000000000000000000000000000000000000000020"
                + "0000000000000000000000000000000000000000000000000000000000000003"
                + "6162630000000000000000000000000000000000000000000000000000000000",
            },
            ("revert", 'Error("abc")'),
        ),
        (
            {"code": 3, "message": "execution reverted", "data": "0x4e487b71" + "11".rjust(64, "0")},
            ("revert", "Panic(0x11)"),
        ),
        ({"code": 3, "message": "execution reverted", "data": "0xdeadbeef"}, ("revert", "0xdeadbeef")),
        ({"code": -32000, "message": "execution reverted"}, ("revert", "execution reverted")),
        (
            {"code": 429, "message": "rate limited https://x.example/v2/KEY123"},
            ("rpc_error", "code=429 rate limited <url>"),
        ),
        ({"code": -32602, "message": "invalid params"}, ("rpc_error", "code=-32602 invalid params")),
        ("boom", ("rpc_error", "code=? boom")),
    ]
    for err, want in cases:
        got = classify_error(err)
        assert got == want, f"{err!r}: got {got!r} want {want!r}"
        assert "KEY123" not in got[1]
    assert decode_revert_data("0xc9a77de6") == "NotPonsCurve()"
    assert decode_revert_data("0xc9a77de6") != "Slippage()", "NotPonsCurve must count as other_revert"
    assert decode_revert_data("0x025ac17e") == "CurveGraduated()"
    assert decode_revert_data("0x025ac17e") != "Slippage()", "CurveGraduated must count as other_revert"
    assert block_param("latest") == "latest"
    assert block_param("57803392") == "0x3720280"  # the e2a4 live-revert block
    assert block_param("0x3720280") == "0x3720280"
    assert parse_override_wei("1ether") == 10**18
    assert parse_override_wei("0.5ether") == 10**18 // 2
    assert parse_override_wei("0xde0b6b3a7640000") == 10**18
    assert parse_override_wei("1000000000000000000") == 10**18
    ov = state_override("0x2222222222222222222222222222222222222222", 10**18)
    assert ov == {
        "0x2222222222222222222222222222222222222222": {"balance": "0xde0b6b3a7640000"}
    }
    print(f"self-test ok: {len(cases)} classifier cases, KNOWN={len(KNOWN)} selectors")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--from", dest="frm", help="swapper owner EOA (execute is onlyOwner)")
    ap.add_argument("--block", default="latest", help="eth_call block: latest|<n>|0x<hex> (default latest)")
    ap.add_argument(
        "--override-balance",
        default=None,
        help="fund the `to` (swapper) for this eth_call only, e.g. 1ether (Alchemy state override)",
    )
    ap.add_argument("--self-test", action="store_true", help="run the offline classifier checks and exit")
    args = ap.parse_args()
    if args.self_test:
        _self_test()
        return
    if not args.frm:
        ap.error("--from is required")
    block = block_param(args.block)
    override_wei = parse_override_wei(args.override_balance) if args.override_balance else None
    url = load_rpc()
    total = ok = slippage = 0
    bad: list[tuple[str, str, str]] = []
    rpc_errors: list[tuple[str, str, str]] = []
    by_hops: dict[str, list[tuple[str, str, bool]]] = defaultdict(list)
    targets: set[str] = set()
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        row = json.loads(line)
        total += 1
        targets.add(str(row["to"]).lower())
        ov = state_override(str(row["to"]), override_wei) if override_wei is not None else None
        try:
            kind, detail = call(
                url, args.frm, row["to"], row["calldata"], row["value"], block, ov
            )
        except RuntimeError:
            print(f"{row['tx_hash']} transport failure after retries")
            print(
                f"simulate: aborted (rpc transport) total={total} ok={ok} slippage={slippage} "
                f"other_revert={len(bad)} rpc_error={len(rpc_errors)} block={block}"
            )
            raise SystemExit(2)
        if kind == "ok":
            ok += 1
        elif kind == "rpc_error":
            rpc_errors.append((row["tx_hash"], row.get("venue", "?"), detail))
        elif detail == "Slippage()":
            slippage += 1
        else:
            bad.append((row["tx_hash"], row.get("venue", "?"), detail))
            by_hops[json.dumps(row.get("hops"))].append((row["tx_hash"], detail, bool(row.get("is_hooked"))))
        print(
            f"{row['tx_hash']} {row.get('venue','?')} hops={row.get('hops')} "
            f"hooked={row.get('is_hooked')} {kind} {detail if kind != 'ok' else ''}".rstrip(),
            flush=True,
        )
    print(
        f"simulate: total={total} ok={ok} slippage={slippage} other_revert={len(bad)} "
        f"rpc_error={len(rpc_errors)} block={block} to={','.join(sorted(targets)) or '-'}"
    )
    for h, v, d in bad:
        print(f"  FAIL {h} {v} {d}")
    for h, v, d in rpc_errors:
        print(f"  RPC_ERROR {h} {v} {d}")
    if by_hops:
        print("reverts by hops pattern:")
        for pat in sorted(by_hops):
            rows = by_hops[pat]
            hooked = sum(1 for _, _, hk in rows if hk)
            print(f"  hops={pat} count={len(rows)} hooked={hooked}")
            for h, d, hk in rows:
                print(f"    {h} hooked={hk} {d}")
    if bad or rpc_errors:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
