#!/usr/bin/env python3
"""Load a v2 Dune export, calibrate, and emit a GMGN shortlist.

Dune emits features; this decides. Calibration uses the ~1,050 wallets
already GMGN-scored in v1, so both tuning knobs (closure threshold,
scorer) are chosen by measurement rather than taste, and neither costs a
Dune round-trip.

    python3 rank.py --features ~/Downloads/dune-v2.csv --calibrate-only
    python3 rank.py --features ~/Downloads/dune-v2.csv --top 300 --controls 50

Public API: `load_features`, `load_labels`, `wr_at`, `calibrate`,
`select`, `to_callers`, `write_ranked_csv`. `calibrate(..., k=300)`
returns a dict with `calibration` in {ok, weak, unknown}.
`best_threshold`, `best_scorer`, and `n_intersection` are absent only
when `calibration` is `"unknown"`. `select` raises if those keys are
missing — it does not default a threshold or a uniform prior.
`main` refuses to write `v2_callers.json` unless `calibration == "ok"`
(or `--force` on a `"weak"` result). `"unknown"` cannot be forced.
"""
from __future__ import annotations

import argparse
import csv
import json
import random

from common import OUT, SEED, log
import wr

THRESHOLDS = [70, 80, 90, 95, 100]
SCORERS = ("raw", "shrunk", "lower_bound")
HIT_WR = 0.80
MIN_RESOLVED_TOKENS = 40
CONTROL_SEED = 20260905
V1_LABEL_FILES = [str(OUT / "dune_scored.json"), str(OUT / "dune_scored_wr70.json")]
# wr.spearman is defined at 3 pairs; that is a formula minimum, not a
# sample you would spend a rate-limited GMGN pass on. 8 is the floor
# at which the large-sample Spearman bar is used rather than an
# anecdote (see SPEARMAN_Z_05). Below this, best_* is still reported
# (the numbers are real) but calibration is "weak".
MIN_INTERSECTION = 8
# One-sided 5% critical value of the standard normal. A Spearman
# coefficient is treated as signal when rho >= SPEARMAN_Z_05 / sqrt(n - 1).
# At n=8 that is ≈ 0.62; at n=693 it is ≈ 0.06. Do not tidy this into
# a "close enough" 1.65 or a two-sided 1.96 — the gate is one-sided.
SPEARMAN_Z_05 = 1.645

# Grinder shape, applied in select() before the sample rail. Seed is the
# standard (60d: 96 tx/day, hold 3,272s, le60 2%, le300 11%). 0x80c9faf6
# is the A-list wallet the operator called "very good" (hold 5,217s,
# le300 22%). Defaults that exclude either are wrong by construction.
#
# Speed: hold 10m–2h and le300 <= 25%. The A-list "terrible" 70% wallets
# held 3–5 minutes with le300 50–64%.
# Recency: hours_since_last <= 168. A-list 2 and 3 had last fills 14
# days ago and still passed days_active.
# n_token_pos_14 >= 15 so wr_last14 is not three lucky tokens.
DEFAULT_GATES = {
    "min_per_day": 25.0,
    "max_per_day": 160.0,
    "min_tokens_per_day": 2.5,
    "max_tokens_per_day": 30.0,
    "min_hold_s": 600.0,
    "max_hold_s": 7200.0,
    "max_le60": 0.25,
    "max_le300": 0.25,
    "max_unresolved": 0.25,
    "max_mixed": 0.10,
    "max_hours_since_last": 168.0,
    "min_n_token_pos_14": 15.0,
}

_TEXT_COLS = {"wallet", "source"}
_LABELS_SKIPPED_WR30 = 0


def load_features(path: str) -> list[dict]:
    """Read the Dune CSV. Blanks become None so 'absent' stays distinct from 0.

    `tw{t}` / `rt{t}` are SQL COALESCE'd to 0, so a blank in those
    columns is a malformed export, not a legitimate zero sample. They
    stay None here (same as every other numeric blank) and `wr_at`
    raises rather than collapsing None to 0.0 — the two layers agree
    that None means absent, and for COALESCE'd columns absent is an
    error.
    """
    rows = []
    with open(path, newline="") as fh:
        for raw in csv.DictReader(fh):
            row: dict = {}
            for key, val in raw.items():
                if key is None:
                    continue
                s = (val or "").strip()
                if key in _TEXT_COLS:
                    row[key] = s.lower() if key == "wallet" else s
                elif key == "is_seed":
                    row[key] = s.lower() == "true"
                elif s == "":
                    row[key] = None
                else:
                    try:
                        row[key] = float(s)
                    except ValueError:
                        row[key] = s
            rows.append(row)
    return rows


def load_labels(paths: list[str]) -> dict[str, dict]:
    """GMGN labels from the v1 scored files. First file wins on a collision.

    Rows missing `wr30` are skipped (never defaulted to 0.0) and counted
    on `_LABELS_SKIPPED_WR30`. `profit30_usd` / `n_sessions` default.
    """
    global _LABELS_SKIPPED_WR30
    out: dict[str, dict] = {}
    skipped = 0
    for p in paths:
        try:
            data = json.loads(open(p).read())
        except FileNotFoundError:
            log(f"  labels missing, skipped: {p}")
            continue
        for r in data:
            addr = (r.get("addr") or "").lower()
            if not addr or addr in out:
                continue
            if r.get("wr30") is None:
                skipped += 1
                continue
            out[addr] = {
                "wr30": float(r["wr30"]),
                "profit30_usd": float(r.get("profit30_usd") or 0.0),
                "n_sessions": int(r.get("n_sessions") or 0),
            }
    _LABELS_SKIPPED_WR30 = skipped
    if skipped:
        log(f"  labels skipped, missing wr30: {skipped}")
    return out


def wr_at(row: dict, t: int, honest: bool = False) -> tuple[float, float]:
    """(wins, n) at closure threshold t.

    `honest=True` swaps the denominator from `rt{t}` (positions closed
    to at least t%) to `n_token_pos` (every wallet-token pair with a
    priced buy). A position that never closed is then a loss, not a
    non-event. This is the held-loser correction: resolved-only WR
    rewards selling winners and sitting on losers; GMGN's wr30 has the
    same blind spot, which is why the 30-day shortlist was full of
    high-WR bag holders.

    A missing `tw{t}` / `rt{t}` key raises KeyError. A present zero
    count is a legitimate "no sample" and does not raise.

    These columns are SQL COALESCE'd; a blank/None cell is a malformed
    export, not an absence. `load_features` maps blanks to None so the
    two layers agree: None stays None until here, which refuses it.
    `tw{t}` must also be in `[0, n]` — a rate above 1 would put the
    wallet at the head of the queue, and a negative n blows up
    `wr.wr_lower_bound`.
    """
    tw_key = f"tw{t}"
    rt_key = "n_token_pos" if honest else f"rt{t}"
    wins, n = row[tw_key], row[rt_key]
    if wins is None or n is None:
        bad = tw_key if wins is None else rt_key
        raise ValueError(
            f"wallet {row.get('wallet')!r}: blank {bad} "
            f"(SQL COALESCE'd; blank means a malformed export, not zero)"
        )
    wins_f, n_f = float(wins), float(n)
    if wins_f < 0 or n_f < 0 or wins_f > n_f:
        raise ValueError(
            f"wallet {row.get('wallet')!r}: {tw_key}={wins_f} vs {rt_key}={n_f} "
            f"(expected 0 <= {tw_key} <= {rt_key})"
        )
    return (wins_f, n_f)


def _ratio(row: dict, num: str, den: str) -> float | None:
    a, b = row.get(num), row.get(den)
    if a is None or b is None or float(b) <= 0:
        return None
    return float(a) / float(b)


def gate_failures(row: dict, gates: dict) -> list[str]:
    """Names of the shape gates `row` fails. A None input fails its gate:
    an unmeasurable wallet is not a verified grinder."""
    def between(v, lo, hi):
        return v is not None and lo <= v <= hi

    def at_most(v, hi):
        return v is not None and v <= hi

    def at_least(v, lo):
        return v is not None and v >= lo

    checks = [
        ("per_day", between(_ratio(row, "n_txs", "days_active"),
                            gates["min_per_day"], gates["max_per_day"])),
        ("tokens_per_day", between(_ratio(row, "n_tokens", "days_active"),
                                   gates["min_tokens_per_day"], gates["max_tokens_per_day"])),
        ("med_hold_s", between(row.get("med_hold_s"), gates["min_hold_s"], gates["max_hold_s"])),
        ("pct_le_60s", at_most(row.get("pct_le_60s"), gates["max_le60"])),
        ("pct_le_300s", at_most(row.get("pct_le_300s"), gates["max_le300"])),
        ("unresolved_cost_share", at_most(row.get("unresolved_cost_share"), gates["max_unresolved"])),
        ("mixed_quote_share", at_most(row.get("mixed_quote_share"), gates["max_mixed"])),
        ("hours_since_last", at_most(row.get("hours_since_last"), gates["max_hours_since_last"])),
        ("n_token_pos_14", at_least(row.get("n_token_pos_14"), gates["min_n_token_pos_14"])),
    ]
    return [name for name, ok in checks if not ok]


def _score(kind: str, wins: float, n: float, prior: tuple[float, float]) -> float:
    if n <= 0:
        return 0.0
    if kind == "raw":
        return wins / n
    if kind == "shrunk":
        return wr.shrunk_rate(wins, n, prior)
    return wr.wr_lower_bound(wins, n, prior)


def _corr(xs: list[float], ys: list[float]) -> float | None:
    if len(xs) < 3:
        return None
    return round(wr.spearman(xs, ys), 4)


def _unknown_calibration(honest: bool = False, **extra) -> dict:
    out = {
        "n_matched": 0,
        "n_hits": 0,
        "base_rate": None,
        "threshold_sweep": {},
        "scorer_sweep": {},
        "prior_a": None,
        "prior_b": None,
        "prior_k": None,
        "calibration": "unknown",
        "honest": honest,
    }
    out.update(extra)
    return out


def calibrate(
    rows: list[dict], labels: dict[str, dict], k: int = 300, honest: bool = False
) -> dict:
    """Sweep closure threshold x scorer against the GMGN labels.

    `k` is the top-k width for the scorer sweep (`precision_at_k`),
    capped at `n_matched`. `honest` is passed to `wr_at` and recorded on
    the result so `select` can be held to the same denominator. Note the
    labels are GMGN wr30, a resolved-only rate; in honest mode a low
    Spearman is partly the label's blind spot, not only Dune's noise.

    Return keys always present: `n_matched`, `n_hits`, `base_rate`,
    `threshold_sweep`, `scorer_sweep`, `prior_a`, `prior_b`, `prior_k`,
    `calibration`, `honest`.

    `calibration` is one of `"ok"`, `"weak"`, `"unknown"`:

    - `"unknown"` — no labeled wallet matched a feature row. This is
      the no-data shape: `best_threshold`, `best_scorer`, and
      `n_intersection` are absent; both sweeps are empty; priors are
      None; `n_matched` is 0; `base_rate` is None. (The previous
      second unknown shape — matched wallets, but no threshold cleared
      a coverage floor — is gone. A too-small intersection is `"weak"`
      with `best_*` still present.)
    - `"weak"` / `"ok"` — same key set, including `best_threshold`,
      `best_scorer`, and `n_intersection`. `"weak"` when
      `n_intersection` is below `MIN_INTERSECTION`, the winning
      threshold's selection-set Spearman is below
      `SPEARMAN_Z_05 / sqrt(n_intersection - 1)`, that threshold's
      own-set Spearman is below the same bar at its own
      `n_min_resolved`, or the best `lift_vs_base` is `<= 1.0` (or
      `None` when `base_rate` is 0). `"ok"` when none of those hold.

    Each `threshold_sweep` row keeps that threshold's own full numbers
    (`spearman`, `mean_abs_gap`, `n_min_resolved`) plus
    `selection_spearman` computed on the wallets that meet
    `MIN_RESOLVED_TOKENS` at every candidate threshold. `best_threshold`
    is chosen on that common set; ties go to the lowest threshold in
    `THRESHOLDS` order (the conservative choice: largest own set).
    `spearman` / `selection_spearman` are `None` when there are fewer
    than 3 pairs.
    """
    matched = [r for r in rows if r["wallet"] in labels]
    n = len(matched)
    if n == 0:
        return _unknown_calibration(honest=honest)

    def wr_at_(r: dict, t: int) -> tuple[float, float]:
        return wr_at(r, t, honest=honest)

    hits = [r for r in matched if labels[r["wallet"]]["wr30"] >= HIT_WR]
    base_rate = len(hits) / n

    intersection = [
        r for r in matched
        if all(wr_at_(r, t)[1] >= MIN_RESOLVED_TOKENS for t in THRESHOLDS)
    ]
    n_inter = len(intersection)
    inter_gmgn = [labels[r["wallet"]]["wr30"] for r in intersection]

    thr_sweep = {}
    for t in THRESHOLDS:
        own_pairs = []
        for r in matched:
            w, c = wr_at_(r, t)
            if c >= MIN_RESOLVED_TOKENS:
                own_pairs.append((w / c, labels[r["wallet"]]["wr30"]))
        dune_s = [p[0] for p in own_pairs]
        gmgn_s = [p[1] for p in own_pairs]
        gaps = [abs(d - g) for d, g in zip(dune_s, gmgn_s)]
        sel_dune = []
        for r in intersection:
            w, c = wr_at_(r, t)
            sel_dune.append(w / c)
        thr_sweep[str(t)] = {
            "spearman": _corr(dune_s, gmgn_s),
            "mean_abs_gap": round(sum(gaps) / len(gaps), 4) if gaps else None,
            "n_min_resolved": len(own_pairs),
            "selection_spearman": _corr(sel_dune, inter_gmgn),
        }

    def _sel_key(t: int) -> float:
        sel = thr_sweep[str(t)]["selection_spearman"]
        return sel if sel is not None else float("-inf")

    best_t = max(THRESHOLDS, key=_sel_key)

    # Prior is fitted on wallets deep enough to have a meaningful rate.
    prior = wr.fit_prior([
        w / c for w, c in (wr_at_(r, best_t) for r in matched)
        if c >= MIN_RESOLVED_TOKENS
    ])

    def is_hit(wallet: str) -> bool:
        return labels[wallet]["wr30"] >= HIT_WR

    k_at = min(k, n)
    scorer_sweep = {}
    for kind in SCORERS:
        wrappers = [
            {"_s": _score(kind, *wr_at_(r, best_t), prior), "wallet": r["wallet"]}
            for r in matched
        ]
        prec = wr.precision_at_k(wrappers, k_at, "_s", lambda w: is_hit(w["wallet"]))
        scorer_sweep[kind] = {
            "precision_at_k": round(prec, 4),
            "k": k_at,
            "lift_vs_base": round(prec / base_rate, 2) if base_rate > 0 else None,
        }
    best_scorer = max(SCORERS, key=lambda s: scorer_sweep[s]["precision_at_k"])

    win_spear = thr_sweep[str(best_t)]["selection_spearman"]
    own_spear = thr_sweep[str(best_t)]["spearman"]
    n_own = thr_sweep[str(best_t)]["n_min_resolved"]
    lifts = [scorer_sweep[s]["lift_vs_base"] for s in SCORERS]
    best_lift = None if any(v is None for v in lifts) else max(lifts)

    def _below_bar(rho: float | None, n: int) -> bool:
        return rho is not None and n >= 2 and rho < SPEARMAN_Z_05 / (n - 1) ** 0.5

    weak = (
        n_inter < MIN_INTERSECTION
        or _below_bar(win_spear, n_inter)
        or _below_bar(own_spear, n_own)
        or best_lift is None
        or best_lift <= 1.0
    )

    return {
        "n_matched": n,
        "n_hits": len(hits),
        "base_rate": round(base_rate, 4),
        "threshold_sweep": thr_sweep,
        "scorer_sweep": scorer_sweep,
        "best_threshold": best_t,
        "best_scorer": best_scorer,
        "n_intersection": n_inter,
        "prior_a": round(prior[0], 4),
        "prior_b": round(prior[1], 4),
        "prior_k": round(wr.prior_strength(prior), 4),
        "calibration": "weak" if weak else "ok",
        "honest": honest,
    }


def select(
    rows: list[dict], cal: dict, top: int, controls: int,
    honest: bool = False, gates: dict | None = None,
    recent: bool = False,
) -> tuple[list[dict], dict]:
    """Top-N by the calibrated scorer, plus a uniform control sample.

    The controls exist because the 1,050 labels came from the seed-shaped
    slice, so calibration flatters the region already explored. Without a
    uniform draw a headline hit rate is unfalsifiable.

    `gates` (see DEFAULT_GATES) is applied before the sample rail; rows
    failing any gate are dropped and counted per gate in the meta. The
    seed is never dropped: it is the yardstick, and a seed that fails a
    gate is reported on `seed_failed_gates` so the defaults can be seen
    to be wrong. `honest` must match the calibration's denominator.

    Works on copies. Input rows are not mutated. Ties break on `wallet`
    so a fixed CONTROL_SEED is enough under a shuffled export.
    """
    missing = [k for k in ("best_threshold", "best_scorer", "prior_a", "prior_b")
               if cal.get(k) is None]
    if missing:
        raise ValueError(
            f"cannot select on an uncalibrated result; missing {missing}. "
            "Re-run calibrate() and check n_matched."
        )
    t = int(cal["best_threshold"])
    kind = cal["best_scorer"]
    prior = (float(cal["prior_a"]), float(cal["prior_b"]))

    judgeable, railed, shape_out = [], 0, 0
    by_gate: dict[str, int] = {}
    seed_failed: list[str] = []
    for r in rows:
        item = dict(r)
        if gates is not None:
            failed = gate_failures(item, gates)
            if failed and item.get("is_seed"):
                seed_failed = failed
            elif failed:
                shape_out += 1
                for g in failed:
                    by_gate[g] = by_gate.get(g, 0) + 1
                continue
        wins, n = wr_at(item, t, honest=honest)
        if n < MIN_RESOLVED_TOKENS and not item.get("is_seed"):
            railed += 1
            continue
        if recent:
            wr14, n14 = item.get("wr_last14"), item.get("n_token_pos_14")
            if wr14 is None or n14 is None:
                railed += 1
                continue
            item["score"] = float(wr14)
            item["score_wins"] = float(wr14) * float(n14)
            item["score_n"] = float(n14)
        else:
            item["score"] = _score(kind, wins, n, prior)
            item["score_wins"] = wins
            item["score_n"] = n
        item["is_control"] = False
        judgeable.append(item)

    judgeable.sort(key=lambda r: (-r["score"], r["wallet"]))
    picked = judgeable[:top]
    chosen = {r["wallet"] for r in picked}

    seed = next((r for r in judgeable if r.get("is_seed")), None)
    if seed is not None and seed["wallet"] not in chosen:
        picked.append(seed)
        chosen.add(seed["wallet"])

    rest = [r for r in judgeable if r["wallet"] not in chosen]
    rng = random.Random(CONTROL_SEED)
    drawn = rng.sample(rest, min(controls, len(rest))) if controls > 0 else []
    for r in drawn:
        r["is_control"] = True
    picked.extend(drawn)

    meta = {
        "threshold": t,
        "scorer": kind,
        "honest": honest,
        "recent": recent,
        "gates": gates,
        "n_rows": len(rows),
        "n_shape_out": shape_out,
        "shape_out_by_gate": by_gate,
        "seed_failed_gates": seed_failed,
        "n_judgeable": len(judgeable),
        "n_railed_out": railed,
        "n_top": min(top, len(judgeable)),
        "n_controls": len(drawn),
        "n_picked": len(picked),
        "by_source": {
            s: sum(1 for r in picked if r.get("source") == s)
            for s in sorted({r.get("source") or "?" for r in picked})
        },
    }
    return picked, meta


def _score_cmd(n_callers: int) -> str:
    # --max-fund-l1 2 disables score.py's mix gate and keeps caller order.
    # --top must be at least the caller count or the control group is gutted.
    # --min-days 10 matches lane C's SQL floor; score.py defaults to 18, which
    # is lane A's floor, and drops everything below it as a silent `continue`.
    # Measured: on a lane-C book at days_active 12 the default kept 1 of 31
    # callers and zero controls, which destroys the uniform base rate.
    top = max(n_callers, 9999)
    return (
        "python3 score.py --callers out/v2_callers.json "
        "--out out/v2_scored.json "
        f"--max-fund-l1 2 --top {top} --min-days 10 --pages 8 --workers 2 "
        "--min-wr30 0.80 --near-wr30 0.70"
    )


def to_callers(picked: list[dict], honest: bool = False, gates: dict | None = None) -> dict:
    """Shape score.py's shortlist_onchain expects."""
    callers = []
    for r in picked:
        callers.append({
            "addr": r["wallet"],
            "n": int(r.get("n_txs") or 0),
            "days_active": int(r.get("days_active") or 0),
            "swaps_per_day": round(
                (r.get("n_txs") or 0) / max(1.0, r.get("days_active") or 1.0), 2
            ),
            "native_share": r.get("native_share") or 0.0,
            "weth_share": r.get("weth_share") or 0.0,
            "usdg_share": r.get("usdg_share") or 0.0,
            "other_share": r.get("other_share") or 0.0,
            "token_hits": int(r.get("n_tokens") or 0),
            "is_seed": bool(r.get("is_seed")),
            "v2_source": r.get("source"),
            "v2_score": round(r.get("score") or 0.0, 4),
            "v2_wins": r.get("score_wins"),
            "v2_n": r.get("score_n"),
            "v2_control": bool(r.get("is_control")),
        })
    n = len(callers)
    denom = "n_token_pos (open bags count as losses)" if honest else "resolved tokens"
    shape = (
        "; grinder gates " + json.dumps(gates, sort_keys=True)
        if gates is not None else "; no shape gates"
    )
    return {
        "seed": SEED,
        "source": "dune_grinders_v2.sql",
        "filters": (
            "v2 features; proportional-basis outcomes; routed txs excluded; "
            f"calibrated scorer over {denom}; "
            f"sample >= {MIN_RESOLVED_TOKENS}{shape}; uniform controls included"
        ),
        "honest": honest,
        "gates": gates,
        "n_callers": n,
        "recommended_score_cmd": _score_cmd(n),
        "score_py_note": (
            "Run recommended_score_cmd as-is. --max-fund-l1 2 preserves "
            "v2_score order and the control group; --min-days 10 matches "
            "lane C's SQL floor (score.py defaults to 18 and drops the rest "
            "silently). --min-swaps 80 cannot bind: the SQL already requires "
            "n_txs >= 200."
        ),
        "callers": callers,
    }


_RANKED_COLS = [
    "wallet", "source", "is_control", "score", "score_wins", "score_n",
    "wr_session", "n_resolved", "n_token_pos", "days_active", "n_txs", "n_tokens",
    "med_buy_usd", "med_hold_s", "med_hold_win_s", "med_hold_loss_s",
    "pct_le_60s", "pct_le_300s", "unresolved_cost_share", "mixed_quote_share",
    "routed_share", "swap_share", "hours_since_last", "n_token_pos_14", "wr_last14",
    "clone_overlap", "n_shared_tokens", "median_lead_s", "share_of_own_tokens",
    "same_second_share",
]


def write_ranked_csv(picked: list[dict], path) -> None:
    with open(path, "w", newline="") as fh:
        w = csv.DictWriter(fh, fieldnames=_RANKED_COLS, extrasaction="ignore")
        w.writeheader()
        for r in picked:
            w.writerow({c: r.get(c) for c in _RANKED_COLS})


def _cell(v, spec: str) -> str:
    """Format a nullable calibration number. None becomes a width-matched dash."""
    if v is None:
        width = 0
        for ch in spec.lstrip(">"):
            if ch.isdigit():
                width = width * 10 + int(ch)
            else:
                break
        return f"{'-':>{width}}" if width else "-"
    return format(v, spec)


def _report(cal: dict, meta: dict) -> None:
    label = cal.get("calibration", "?")
    best_t = cal.get("best_threshold")
    sweep = cal.get("threshold_sweep") or {}
    win = sweep.get(str(best_t), {}) if best_t is not None else {}
    log(
        f"calibration: {label}   "
        f"n_intersection: {_cell(cal.get('n_intersection'), 'd')}   "
        f"selection_spearman: {_cell(win.get('selection_spearman'), '.4f')}   "
        f"own spearman: {_cell(win.get('spearman'), '.4f')}"
    )
    log(
        f"labeled: {cal.get('n_matched', 0)}, hits: {cal.get('n_hits', 0)}, "
        f"base rate {_cell(cal.get('base_rate'), '.3f')}, "
        f"prior k {_cell(cal.get('prior_k'), '.4f')}"
    )
    log(f"{'closure':>8}{'spearman':>10}{'sel_spear':>10}{'mean|gap|':>11}{'n_min_res':>10}")
    for t in THRESHOLDS:
        s = sweep.get(str(t))
        if not s:
            log(f"{t:>8}{_cell(None, '>10')}{_cell(None, '>10')}"
                f"{_cell(None, '>11')}{_cell(None, '>10')}")
            continue
        log(
            f"{t:>8}"
            f"{_cell(s.get('spearman'), '>10.3f')}"
            f"{_cell(s.get('selection_spearman'), '>10.3f')}"
            f"{_cell(s.get('mean_abs_gap'), '>11.3f')}"
            f"{_cell(s.get('n_min_resolved'), '>10d')}"
        )
    log(f"\n{'scorer':>12}{'prec@k':>9}{'lift':>7}")
    scorer_sweep = cal.get("scorer_sweep") or {}
    for kind in SCORERS:
        s = scorer_sweep.get(kind)
        if not s:
            log(f"{kind:>12}{_cell(None, '>9')}{_cell(None, '>7')}")
            continue
        log(
            f"{kind:>12}"
            f"{_cell(s.get('precision_at_k'), '>9.3f')}"
            f"{_cell(s.get('lift_vs_base'), '>7.2f')}"
        )
    if best_t is not None:
        log(f"\nchosen: closure {best_t}, scorer {cal.get('best_scorer')}")
    else:
        log("\nchosen: (none — calibration unknown)")
    log(
        f"denominator: {'n_token_pos (honest)' if cal.get('honest') else 'resolved tokens'}"
        f"{'  score: wr_last14' if meta.get('recent') else ''}"
    )
    if meta.get("gates") is not None:
        log(
            f"shape gates dropped {meta.get('n_shape_out', 0)} of {meta.get('n_rows', 0)}: "
            f"{meta.get('shape_out_by_gate', {})}"
        )
        if meta.get("seed_failed_gates"):
            log(f"WARNING seed kept but fails gates: {meta['seed_failed_gates']}")
    log(
        f"picked {meta.get('n_picked', 0)} = top {meta.get('n_top', 0)} + "
        f"{meta.get('n_controls', 0)} controls"
        f"  (railed out {meta.get('n_railed_out', 0)} of {meta.get('n_rows', 0)})"
    )
    log(f"by source: {meta.get('by_source', {})}")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--features", required=True, help="v2 Dune CSV export")
    ap.add_argument("--labels", action="append", default=None,
                    help="v1 scored JSON (repeatable). Defaults to both v1 files.")
    ap.add_argument("--top", type=int, default=300)
    ap.add_argument("--controls", type=int, default=50)
    ap.add_argument("--calibrate-only", action="store_true")
    ap.add_argument("--force", action="store_true",
                    help="Write callers even when calibration is weak. "
                         "Unknown still refuses.")
    ap.add_argument("--out-callers", default=str(OUT / "v2_callers.json"))
    ap.add_argument("--out-calibration", default=str(OUT / "v2_calibration.json"))
    ap.add_argument("--out-ranked", default=str(OUT / "v2_ranked.csv"))
    ap.add_argument("--honest", action="store_true",
                    help="Score over n_token_pos so open bags count as losses.")
    ap.add_argument("--recent", action="store_true",
                    help="Rank by wr_last14 (honest last-14d), not the 60-day rate.")
    ap.add_argument("--no-shape-gates", action="store_true",
                    help="Skip the grinder shape gates (DEFAULT_GATES).")
    for key, val in DEFAULT_GATES.items():
        ap.add_argument(f"--{key.replace('_', '-')}", type=float, default=val)
    args = ap.parse_args()
    gates = None if args.no_shape_gates else {
        key: getattr(args, key) for key in DEFAULT_GATES
    }

    rows = load_features(args.features)
    labels = load_labels(args.labels or V1_LABEL_FILES)
    log(f"{len(rows)} feature rows, {len(labels)} GMGN labels")
    if not any(r.get("is_seed") for r in rows):
        raise SystemExit("seed missing from the export -- throw the CSV out")

    cal = calibrate(rows, labels, honest=args.honest)
    open(args.out_calibration, "w").write(json.dumps(cal, indent=2))

    empty_meta = {
        "n_picked": 0, "n_top": 0, "n_controls": 0,
        "n_railed_out": 0, "n_rows": len(rows), "by_source": {},
    }

    if args.calibrate_only:
        _report(cal, empty_meta)
        log(f"\ncalibration -> {args.out_calibration}")
        return

    if cal["calibration"] == "unknown":
        write_ranked_csv([], args.out_ranked)
        _report(cal, empty_meta)
        raise SystemExit(
            "calibration is unknown; refusing to write callers "
            "(no best_threshold to rank on, even with --force)"
        )

    picked, meta = select(rows, cal, args.top, args.controls,
                          honest=args.honest, gates=gates, recent=args.recent)
    write_ranked_csv(picked, args.out_ranked)

    if cal["calibration"] != "ok" and not args.force:
        _report(cal, meta)
        raise SystemExit(
            "calibration is weak; refusing to write callers. "
            "pass --force to override"
        )

    payload = to_callers(picked, honest=args.honest, gates=gates)
    if args.force:
        payload["calibration"] = cal["calibration"]
        payload["forced"] = True
    open(args.out_callers, "w").write(json.dumps(payload, indent=2))
    _report(cal, meta)
    log(f"\n{args.out_callers}\n{args.out_ranked}\n{args.out_calibration}")


if __name__ == "__main__":
    main()
