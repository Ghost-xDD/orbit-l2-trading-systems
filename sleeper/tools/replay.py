"""Replay TROBI + FlockFall goldens through CurveModel and fire quote gates.

Fixture-only. No RPC, no deploy, no signing, no send.
"""

from __future__ import annotations

import argparse
import json
import sys
from collections.abc import Iterable, Sequence
from pathlib import Path
from typing import Any, TextIO

from pons import (
    BPS,
    SELECTOR_BUY,
    SELECTOR_SELL,
    CurveModel,
    SnipeTerms,
    decode_launch_and_buy,
)

DEFAULT_BUY_SIZE_WEI = 20_000_000_000_000_000
DEFAULT_HAIRCUT_CEILING_BPS = 900
DEFAULT_SLEEPER_EOA = "0x1111111111111111111111111111111111111111"
GOLDEN_NAMES = ("trobi", "flockfall")
NO_SELL_FIXTURES_NOTE = "not enough sell fixtures; entry-side metrics only"
V1_NOTE = (
    "v1 replay set is the TROBI (bundle) and FlockFall (open) goldens only; "
    "not ten launches"
)

_SELECTOR_BUY_HEX = "0x" + SELECTOR_BUY.hex()
_SELECTOR_SELL_HEX = "0x" + SELECTOR_SELL.hex()


def _hex_input(value: str) -> bytes:
    text = value[2:] if value.startswith("0x") else value
    return bytes.fromhex(text)


def _terms(cohort: dict[str, Any]) -> SnipeTerms:
    live = cohort["factory_snipe_terms_now"]
    return SnipeTerms(start_bps=int(live["start_bps"]), seconds=int(live["seconds"]))


def _cohort_type(exemption_count: int) -> str:
    return "bundle" if exemption_count > 0 else "open"


def _is_curve_buy(row: dict[str, Any]) -> bool:
    selector = str(row.get("selector") or "").lower()
    return selector == _SELECTOR_BUY_HEX and bool(row.get("curve_buys"))


def _is_curve_sell(row: dict[str, Any]) -> bool:
    selector = str(row.get("selector") or "").lower()
    return selector == _SELECTOR_SELL_HEX


def _has_sell_fixtures(cohort: dict[str, Any]) -> bool:
    return any(_is_curve_sell(row) for row in cohort.get("follow_curve_txs") or [])


def _apply_follow_buys(
    model: CurveModel,
    cohort: dict[str, Any],
    call: Any,
    terms: SnipeTerms,
    *,
    elapsed_min: int,
    elapsed_max: int,
) -> None:
    for row in cohort.get("follow_curve_txs") or []:
        elapsed = int(row["elapsed"])
        if elapsed < elapsed_min or elapsed > elapsed_max:
            continue
        if not _is_curve_buy(row):
            continue
        got = row["curve_buys"][0]
        model.apply_buy(
            quote_in=int(got["quoteIn"]),
            recipient=got["recipient"],
            elapsed=elapsed,
            terms=terms,
            creator=cohort["from"],
            creator_fee_recipient=call.params.creator_fee_recipient,
            exemptions=call.snipe_tax_exemptions,
        )


def replay_cohort(
    cohort: dict[str, Any],
    *,
    tax_ceilings: Sequence[int],
    hold_secs: Sequence[int],
    buy_size_wei: int = DEFAULT_BUY_SIZE_WEI,
    sleeper_eoa: str = DEFAULT_SLEEPER_EOA,
    haircut_ceiling_bps: int = DEFAULT_HAIRCUT_CEILING_BPS,
) -> dict[str, Any]:
    call = decode_launch_and_buy(_hex_input(cohort["launch_input"]))
    if call is None:
        raise ValueError(f"cannot decode launch for {cohort.get('name')}")
    terms = _terms(cohort)
    model = CurveModel.from_pins(creator_tax_bps=call.params.creator_tax_bps)
    model.apply_buy(
        quote_in=call.quote_in,
        recipient=call.recipient,
        elapsed=0,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    _apply_follow_buys(model, cohort, call, terms, elapsed_min=0, elapsed_max=0)

    quoted = model.quote_buy(
        quote_in=buy_size_wei,
        recipient=sleeper_eoa,
        elapsed=1,
        terms=terms,
        creator=cohort["from"],
        creator_fee_recipient=call.params.creator_fee_recipient,
        exemptions=call.snipe_tax_exemptions,
    )
    snipe_bps = quoted.snipe * BPS // buy_size_wei if buy_size_wei else 0
    haircut_bps = (
        (quoted.fee + quoted.snipe + quoted.tax) * BPS // buy_size_wei
        if buy_size_wei
        else 0
    )
    tax_rows = []
    for ceiling in tax_ceilings:
        snipe_ok = snipe_bps <= int(ceiling)
        gates_ok = snipe_ok and haircut_bps <= haircut_ceiling_bps and quoted.refund == 0
        tax_rows.append(
            {
                "ceiling_bps": int(ceiling),
                "pass": bool(gates_ok),
                "snipe_pass": bool(snipe_ok),
            }
        )

    sell_fixtures = _has_sell_fixtures(cohort)
    hold_rows: list[dict[str, Any]] = []
    for hold in hold_secs:
        row: dict[str, Any] = {
            "hold_secs": int(hold),
            "exit": None,
            "net_return": None,
        }
        if sell_fixtures:
            held = CurveModel(
                token_reserve=model.token_reserve,
                real_quote_reserve=model.real_quote_reserve,
                phantom_quote=model.phantom_quote,
                total_supply=model.total_supply,
                graduation_threshold=model.graduation_threshold,
                fee_bps=model.fee_bps,
                creator_tax_bps=model.creator_tax_bps,
                k=model.k,
            )
            held.apply_buy(
                quote_in=buy_size_wei,
                recipient=sleeper_eoa,
                elapsed=1,
                terms=terms,
                creator=cohort["from"],
                creator_fee_recipient=call.params.creator_fee_recipient,
                exemptions=call.snipe_tax_exemptions,
            )
            _apply_follow_buys(
                held, cohort, call, terms, elapsed_min=1, elapsed_max=int(hold)
            )
            sold = held.quote_sell(quoted.tokens_out)
            row["exit"] = {
                "quote_out": sold.quote_out,
                "fee": sold.fee,
                "tax": sold.tax,
            }
        else:
            row["note"] = NO_SELL_FIXTURES_NOTE
        hold_rows.append(row)

    exemptions = call.snipe_tax_exemptions
    return {
        "name": cohort["name"],
        "type": _cohort_type(len(exemptions)),
        "allowlist_len": len(exemptions),
        "entry": {
            "elapsed_s": 1,
            "predicted_snipe_bps": snipe_bps,
            "total_haircut_bps": haircut_bps,
            "tokens_out": quoted.tokens_out,
            "tax_ceilings": tax_rows,
        },
        "holds": hold_rows,
    }


def replay_goldens(
    *,
    tax_ceilings: Sequence[int],
    hold_secs: Sequence[int],
    fixtures_dir: Path,
    buy_size_wei: int = DEFAULT_BUY_SIZE_WEI,
    sleeper_eoa: str = DEFAULT_SLEEPER_EOA,
    haircut_ceiling_bps: int = DEFAULT_HAIRCUT_CEILING_BPS,
) -> dict[str, Any]:
    cohorts: list[dict[str, Any]] = []
    for name in GOLDEN_NAMES:
        path = Path(fixtures_dir) / name / "cohort.json"
        payload = json.loads(path.read_text())
        cohorts.append(
            replay_cohort(
                payload,
                tax_ceilings=tax_ceilings,
                hold_secs=hold_secs,
                buy_size_wei=buy_size_wei,
                sleeper_eoa=sleeper_eoa,
                haircut_ceiling_bps=haircut_ceiling_bps,
            )
        )
    return {
        "launch_count": len(cohorts),
        "note": V1_NOTE,
        "cohorts": cohorts,
        "tax_ceilings": [int(x) for x in tax_ceilings],
        "hold_secs": [int(x) for x in hold_secs],
    }


def _parse_int_list(text: str) -> list[int]:
    return [int(part.strip()) for part in text.split(",") if part.strip()]


def render_text(report: dict[str, Any]) -> str:
    lines = [
        f"replay launches={report['launch_count']} ({report['note']})",
        f"tax ceilings={report['tax_ceilings']} hold_secs={report['hold_secs']}",
    ]
    for row in report["cohorts"]:
        entry = row["entry"]
        ceiling_bits = ", ".join(
            f"{item['ceiling_bps']}={'pass' if item['pass'] else 'fail'}"
            for item in entry["tax_ceilings"]
        )
        lines.append(
            f"{row['name']} {row['type']} allowlist={row['allowlist_len']} "
            f"snipe={entry['predicted_snipe_bps']}bps "
            f"haircut={entry['total_haircut_bps']}bps "
            f"tokensOut={entry['tokens_out']} ceilings[{ceiling_bits}]"
        )
        for hold in row["holds"]:
            extra = hold.get("note") or "exit quoted"
            lines.append(f"  hold {hold['hold_secs']}s: {extra}")
    return "\n".join(lines)


def main(
    argv: Iterable[str] | None = None,
    *,
    stdout: TextIO | None = None,
    stderr: TextIO | None = None,
) -> int:
    parser = argparse.ArgumentParser(description="Offline Pons sleeper replay")
    parser.add_argument("--tax-ceilings", default="700,50")
    parser.add_argument("--hold-secs", default="3,4")
    parser.add_argument(
        "--fixtures",
        default=str(Path(__file__).resolve().parents[1] / "tests" / "fixtures"),
    )
    args = parser.parse_args(list(argv) if argv is not None else None)
    report = replay_goldens(
        tax_ceilings=_parse_int_list(args.tax_ceilings),
        hold_secs=_parse_int_list(args.hold_secs),
        fixtures_dir=Path(args.fixtures),
    )
    out = stdout or sys.stdout
    err = stderr or sys.stderr
    json.dump(report, out)
    out.write("\n")
    err.write(render_text(report) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
