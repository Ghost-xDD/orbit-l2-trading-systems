#!/usr/bin/env python3
"""Static guards on dune_grinders_v2.sql. Run: cd research/dune && python3 test_sql.py

The query cannot be executed locally, so these assert on its text — the
same approach mirror/test_dash.py uses. They exist to stop the v1 bugs
being reintroduced by a later edit.
"""
import re
from pathlib import Path

SQL = Path(__file__).with_name("dune_grinders_v2.sql").read_text()
SEED = "0x2a16e2aaa49774d4446b1b5732872cf932396b00"

# Downstream Python consumes these 46 output names. Derived from the
# committed final SELECT; a later deletion or rename must fail here.
EXPORT_COLUMNS = [
    "wallet",
    "source",
    "is_seed",
    "days_active",
    "n_txs",
    "n_fills",
    "n_tokens",
    "n_to",
    "swap_share",
    "med_buy_usd",
    "usdg_share",
    "weth_share",
    "native_share",
    "other_share",
    "routed_share",
    "n_sessions",
    "n_resolved",
    "n_wins",
    "wr_session",
    "med_hold_s",
    "med_hold_win_s",
    "med_hold_loss_s",
    "pct_le_60s",
    "pct_le_300s",
    "mixed_quote_share",
    "session_pnl_usd",
    "n_token_pos",
    "rt70",
    "tw70",
    "rt80",
    "tw80",
    "rt90",
    "tw90",
    "rt95",
    "tw95",
    "rt100",
    "tw100",
    "unresolved_cost_share",
    "clone_overlap",
    "n_shared_tokens",
    "share_of_own_tokens",
    "median_lead_s",
    "same_second_share",
    "hours_since_last",
    "n_token_pos_14",
    "wr_last14",
]


def _quoted_literals(sql: str):
    return re.findall(r"'[^'\n]*'", sql)


def _executable(sql: str) -> str:
    """Drop `--` comments.

    The header comment quotes the v1 clip-band predicate in order to explain
    the bug, so a guard against that predicate has to read executable SQL
    only. No string literal in this query contains `--`, so splitting on it
    is safe here.
    """
    # Self-validating: a literal containing `--` would be silently truncated.
    for lit in _quoted_literals(sql):
        assert "--" not in lit, (
            f"_executable splits on --; a string literal contains it: {lit!r}"
        )
    return "\n".join(line.split("--", 1)[0] for line in sql.splitlines())


CODE = _executable(SQL)

ANCHORS = [
    "0x73a4503a719d0f348ed474aba8915698113c68da",
    "0xf32c4cfc6d9ab56e64267ef0f88e99345e5367c3",
    "0xf7d128a89cdcb2c8a81d0201609fb9217ab24f49",
    "0x8dab8efa3a5f84e7ddf1037744fad0f0db86aede",
    "0x6921853e57ed8214c3b5862a8f82394a53997855",
    "0xa2d9bc3c7a78b964c71ac22a33a53329d452d000",
    "0x4366e7ec027f93c9c84250ac480fc092dbbdc13b",
    "0x2a16e2aaa49774d4446b1b5732872cf932396b00",
    "0x3b5dfcf3c7a7486a7a3a2b2227ba9623e1702d65",
    "0x6ce8fc06f02eefafd150345770a6d8546ec7c22b",
    "0x4205bae03694b1c2a50b9474f17befeafb2eab62",
    "0x547dd6e4b0296446837d15776e1d9318ba20824f",
    "0x19bbfb9277957e67d6324243aeacfc96b68fd52f",
    "0xcdc107a009fa760341142b3b08767a112ff59e6a",
    "0x80c9faf6ee0538f7a11be306e73b365bb092b56f",
    "0x0bbaf9ddcf7775231aadb8ef87618619efa53404",
    "0x1d30c9a006561f6a1b67f5a72ba358c234832d7e",
    "0x62b19c35483f18fb3eda15b50f13e07c8ad3345e",
    "0xae1f07689071029fd617fc3d48c655bec8cb52e9",
    "0x31c8aeaa5adca521157d971fcf922d05f4a4c2a4",
]


def _cte_span(name: str, src: str) -> tuple[int, int]:
    """`[start, end)` of `<name> AS (` body, exclusive of the wrapping parens.

    Depth-counts parentheses so a nested `),` is not treated as the end.
    """
    m = re.search(rf"\b{re.escape(name)}\s+AS\s*\(", src, re.I)
    if not m:
        raise AssertionError(f"CTE {name!r} not found")
    open_at = m.end() - 1
    depth = 0
    for i in range(open_at, len(src)):
        if src[i] == "(":
            depth += 1
        elif src[i] == ")":
            depth -= 1
            if depth == 0:
                return open_at + 1, i
    raise AssertionError(f"CTE {name!r} is unclosed")


def _cte(name: str, code: str | None = None) -> str:
    """Body of `<name> AS (` through its matching close paren."""
    src = CODE if code is None else code
    start, end = _cte_span(name, src)
    return src[start:end]


def _cte_names(code: str | None = None) -> list[str]:
    """Top-level `<name> AS (` introductions in the WITH list.

    Nested `AS t(` aliases are ignored. A newly added CTE is returned
    automatically so the clip-band scan does not need a hardcoded name list.
    """
    src = CODE if code is None else code
    m = re.search(r"\bWITH\b", src, re.I)
    if not m:
        raise AssertionError(
            "query has no WITH; cannot enumerate CTEs for the clip-band scan"
        )
    names = []
    depth = 0
    i = m.end()
    rx = re.compile(r"\b([A-Za-z_][A-Za-z0-9_]*)\s+AS\s*\(", re.I)
    sel = re.compile(r"\bSELECT\b", re.I)
    while i < len(src):
        if depth == 0:
            if sel.match(src, i):
                break
            m2 = rx.match(src, i)
            if m2:
                names.append(m2.group(1))
                i = m2.end() - 1
                continue
        ch = src[i]
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        i += 1
    if not names:
        raise AssertionError(
            "WITH list produced no CTEs; the clip-band scan would be a no-op"
        )
    return names


def _cte_at(src: str, pos: int) -> str | None:
    """CTE whose body contains `pos`, or None if the point is outside every CTE."""
    for name in _cte_names(src):
        start, end = _cte_span(name, src)
        if start <= pos < end:
            return name
    return None


def _last_top_level(code: str, pattern: str) -> int:
    """Index of the last `pattern` at parenthesis depth 0."""
    depth = 0
    last = None
    i = 0
    rx = re.compile(pattern, re.I)
    while i < len(code):
        ch = code[i]
        if ch == "(":
            depth += 1
            i += 1
            continue
        if ch == ")":
            depth -= 1
            i += 1
            continue
        if depth == 0:
            m = rx.match(code, i)
            if m:
                last = m.start()
                i = m.end()
                continue
        i += 1
    if last is None:
        raise AssertionError(f"no top-level match for {pattern}")
    return last


def _first_top_level_after(code: str, pattern: str, start: int) -> int:
    depth = 0
    i = start
    rx = re.compile(pattern, re.I)
    while i < len(code):
        ch = code[i]
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        elif depth == 0:
            m = rx.match(code, i)
            if m:
                return m.start()
        i += 1
    raise AssertionError(f"no top-level match for {pattern} after {start}")


def _where_of(fragment: str) -> str:
    """Top-level WHERE through the end of `fragment`, or '' if none exists.

    CTEs such as `legs` have no WHERE today; a later insert must still be
    visible to the clip-band scan.
    """
    try:
        return fragment[_last_top_level(fragment, r"\bWHERE\b") :]
    except AssertionError:
        return ""


def _final_where(code: str | None = None) -> str:
    src = CODE if code is None else code
    w = _last_top_level(src, r"\bWHERE\b")
    o = _last_top_level(src, r"\bORDER\s+BY\b")
    return src[w:o]


def _final_order(code: str | None = None) -> str:
    src = CODE if code is None else code
    return src[_last_top_level(src, r"\bORDER\s+BY\b") :]


def _final_select_list(code: str | None = None) -> str:
    src = CODE if code is None else code
    start = _last_top_level(src, r"\bSELECT\b")
    frm = _first_top_level_after(src, r"\bFROM\b", start + 6)
    return src[start + 6 : frm]


def _split_top_level(sql: str, sep: str = ",") -> list[str]:
    parts = []
    buf = []
    depth = 0
    for ch in sql:
        if ch == "(":
            depth += 1
            buf.append(ch)
        elif ch == ")":
            depth -= 1
            buf.append(ch)
        elif ch == sep and depth == 0:
            parts.append("".join(buf))
            buf = []
        else:
            buf.append(ch)
    if buf:
        parts.append("".join(buf))
    return parts


def _output_alias(item: str) -> str:
    item = item.strip()
    m = re.search(r"\bAS\s+([A-Za-z_][A-Za-z0-9_]*)\s*$", item, re.I)
    if m:
        return m.group(1)
    m = re.search(r"([A-Za-z_][A-Za-z0-9_]*)\s*$", item)
    if not m:
        raise AssertionError(f"no alias in select item: {item!r}")
    return m.group(1)


def _assert_rejects(fn, message):
    try:
        fn()
    except AssertionError:
        return
    raise AssertionError(message)


def _has_n_resolved_ratio(fragment: str) -> bool:
    """True when `/` is immediately adjacent to `n_resolved`.

    The identifier may be wrapped in `NULLIF(..., 0)` or `COALESCE(..., 0)`
    — the form the demonstrated WR-sort bypass used. `n_resolved` merely
    present near a `/` (e.g. `n_resolved * 1.0 / n_sessions`, or
    `/ CAST(n_resolved AS DOUBLE)`) is not a match. An unrelated `/` in
    the same clause (e.g. `n_fills / n_txs`) does not trip this.
    """
    ident = r"(?:[A-Za-z_][A-Za-z0-9_]*\s*\.\s*)?n_resolved\b"
    coalesce = rf"COALESCE\s*\(\s*{ident}\s*,\s*0\s*\)"
    inner = rf"(?:{coalesce}|{ident})"
    nullif = rf"NULLIF\s*\(\s*{inner}\s*,\s*0\s*\)"
    operand = rf"(?:{nullif}|{coalesce}|{ident})"
    return re.search(rf"{operand}\s*/|/\s*{operand}", fragment, re.I) is not None


def test_executable_precondition_no_double_dash_in_literals():
    # _executable splits every line on `--`. A quoted `--` would make that
    # split corrupt the query, so the helper asserts this itself; this test
    # keeps the precondition visible in the suite.
    lits = _quoted_literals(SQL)
    assert lits, "expected quoted literals in the query"
    bad = [lit for lit in lits if "--" in lit]
    assert not bad, (
        "_executable splits each line on --; a quoted '--' would truncate "
        f"the query. Found {bad!r}"
    )


def test_no_usd_clip_band_in_executable_sql(code=None):
    # Finding 8: `amount_usd BETWEEN 10 AND 150` on the session path
    # (tape → legs → priced → slegs → sessions → judged) deleted winning
    # sell legs before win/loss was judged. The band is a wallet-level
    # median buy filter now, expressed on med_buy_usd.
    #
    # `amount_usd > 0` is legitimate in qrate's WHERE (rate sample) and
    # tape/legs/qrate/wal mention the column in projections or aggregates.
    # A whole-query or whole-CTE ban is a false positive. Ban the column
    # from every CTE WHERE except qrate's, and pin the occurrence set so
    # a JOIN ON (or any new site) cannot hide the filter outside WHERE.
    #
    # The session path carries per-leg USD as quote_usd, not amount_usd.
    # Ban quote_usd from every CTE WHERE (none mention it today) and ban
    # HAVING on the session path (the query has no HAVING today).
    src = CODE if code is None else code
    names = _cte_names(src)
    for name in names:
        if name.lower() == "qrate":
            continue
        where = _where_of(_cte(name, src)).lower()
        assert "amount_usd" not in where, (
            f"{name} WHERE must not mention amount_usd (v1 clip band); "
            "only qrate may filter on it. A band here deletes sell legs "
            "before win/loss is judged."
        )

    session_path = ("tape", "legs0", "txleg", "legs", "priced", "slegs",
                    "sessions", "judged")
    for name in session_path:
        body = _cte(name, src)
        assert not re.search(r"\bHAVING\b", body, re.I), (
            f"{name} must not have a HAVING (v1 clip band); "
            "a HAVING that filters on leg size deletes sell legs "
            "before win/loss is judged."
        )

    for name in names:
        where = _where_of(_cte(name, src)).lower()
        assert "quote_usd" not in where, (
            f"{name} WHERE must not mention quote_usd (v1 clip band); "
            "the session path carries per-leg USD as quote_usd. "
            "A band here deletes sell legs before win/loss is judged."
        )

    # legs0 is the leg projection; legs re-selects it as l.* and adds
    # is_routed, so it never spells the column out.
    allowed = frozenset({"tape", "legs0", "qrate", "wal"})
    homes = []
    for m in re.finditer(r"\bamount_usd\b", src, re.I):
        home = _cte_at(src, m.start())
        assert home is not None, (
            "amount_usd appeared outside any CTE; only tape, legs0, qrate, "
            "and wal may mention it (v1 clip-band position pin)"
        )
        assert home.lower() in allowed, (
            f"amount_usd in {home} CTE; only tape, legs0, qrate, and wal "
            "may mention it (v1 clip-band position pin)"
        )
        homes.append(home.lower())
    assert len(homes) == 7, (
        "expected 7 amount_usd occurrences in executable SQL "
        "(tape projection, legs0 projection, 2 in qrate, 3 in wal); "
        f"found {len(homes)} in {homes}. A JOIN ON or extra filter "
        "reintroduces the v1 clip band outside WHERE."
    )

    assert "med_buy_usd BETWEEN 10 AND 150" in src, (
        "wallet-level clip must stay on med_buy_usd BETWEEN 10 AND 150; "
        "do not move the 10–150 band onto amount_usd"
    )


def test_header_explains_why_the_tape_is_unfiltered(sql=None, code=None):
    # Pin the quoted v1 predicate, not the token "finding 8" (that also
    # appears on the tape CTE comment, so deleting the header stayed green).
    raw = SQL if sql is None else sql
    exe = CODE if code is None else code
    quoted = "`amount_usd BETWEEN 10 AND 150`"
    assert quoted in raw, "header must quote the v1 clip-band predicate"
    assert quoted not in exe, "quoted v1 predicate must not be executable"


def test_outcomes_use_a_proportional_cost_basis(code=None):
    # Reverting is_win to v1 `quote_out > quote_in` while leaving LEAST
    # elsewhere would pass a fragment check. Pin the full expression at
    # session, token, and last-14d token level.
    src = CODE if code is None else code
    compact = re.sub(r"\s+", " ", src)
    expr = "quote_out > quote_in * LEAST(1.0, qty_sold / qty_bought)"
    assert compact.count(expr) == 3, (
        "expected the proportional-basis expression exactly three times "
        f"(judged + tok_j + tok14_j): {expr!r}. Whitespace "
        "normalization collapses runs of space but cannot recover "
        "qty_sold/qty_bought; keep spaces around `/` or this guard "
        "fails and the v1 `quote_out > quote_in` test slips back in."
    )


def test_query_never_sorts_or_filters_on_win_rate(code=None):
    # Features only; ranking belongs to rank.py. Guard BOTH the sort and
    # the final WHERE. `n_resolved >= 8` is a sample-size rail, not a WR gate.
    src = CODE if code is None else code
    order = _final_order(src).lower()
    where = _final_where(src).lower()
    banned_outright = (
        "wr_",
        "tw70",
        "tw80",
        "tw90",
        "tw95",
        "tw100",
        "n_wins",
    )
    for banned in banned_outright:
        assert banned not in order, (
            f"ORDER BY must not mention {banned} (win-rate sort; "
            "ranking belongs to rank.py)"
        )
        assert banned not in where, (
            f"final WHERE must not mention {banned} (win-rate gate; "
            "ranking belongs to rank.py)"
        )
    assert not _has_n_resolved_ratio(order), (
        "ORDER BY must not divide with n_resolved as a numerator or "
        "denominator (win-rate sort). n_resolved as a sample-size "
        "tie-break is allowed."
    )
    assert not _has_n_resolved_ratio(where), (
        "final WHERE must not divide with n_resolved as a numerator or "
        "denominator (win-rate gate). n_resolved >= 8 is a sample-size "
        "rail; an unrelated `/` (e.g. n_fills / n_txs) is not a WR ratio."
    )


def test_all_five_closure_thresholds_are_emitted():
    for n in (70, 80, 90, 95, 100):
        assert f"rt{n}" in CODE and f"tw{n}" in CODE, (
            f"query must emit rt{n} and tw{n} so rank.py can sweep the "
            "closure threshold without re-running Dune"
        )


def test_final_select_emits_the_contracted_columns(code=None):
    # rtNN/twNN (and 24 other names) can be computed then dropped from the
    # output; later tasks read these aliases. Pin the final SELECT list.
    src = CODE if code is None else code
    items = [p for p in _split_top_level(_final_select_list(src)) if p.strip()]
    aliases = [_output_alias(item) for item in items]
    assert aliases == EXPORT_COLUMNS, (
        "final SELECT aliases must match the 46-name export contract "
        f"{EXPORT_COLUMNS}; got {aliases}. Later tasks read these names; "
        "computing rtNN/twNN then dropping them from the list is a break."
    )
    assert len(aliases) == 46, (
        f"final SELECT must emit 46 columns (export contract); got {len(aliases)}"
    )


def test_seed_and_all_twenty_anchors_are_present(code=None):
    # `CODE.count(SEED) >= 2` stayed green after deleting one bypass
    # (count is 4: anchors, eligible, is_seed, final WHERE). Pin the two
    # filter bypasses that keep the seed in the export.
    src = CODE if code is None else code
    assert f"w.wallet = {SEED}" in _cte("eligible", src), (
        f"eligible must keep the seed via `w.wallet = {SEED}` (alias w "
        "from `wal w`). Renaming the alias drops this bypass and the "
        "seed can fall out of the export."
    )
    assert f"s.wallet = {SEED}" in _final_where(src), (
        f"final WHERE must keep the seed via `s.wallet = {SEED}` so the "
        "seed row cannot be filtered out of the export"
    )
    for a in ANCHORS:
        assert a in src, f"missing anchor {a}"


def test_gate_mode_is_documented():
    # Lives in a comment by design: it is an instruction to the operator.
    assert "GATE MODE" in SQL, (
        "header must document GATE MODE so an operator can scope a run "
        "to the seed without guessing which OR block to comment out"
    )


def test_both_lanes_are_tagged():
    assert "AS source" in CODE, (
        "export must tag the lane as `source`; later tasks group on it"
    )
    assert "'lane_a'" in CODE and "'lane_c'" in CODE, (
        "both lane_a and lane_c tags must remain; dropping one collapses "
        "the two discovery paths into a single unlabeled stream"
    )


def test_held_loser_inputs_are_emitted_for_the_deferred_work():
    assert "unresolved_cost_share" in CODE, (
        "unresolved_cost_share must stay; deferred held-loser work reads it"
    )
    assert "med_hold_win_s" in CODE and "med_hold_loss_s" in CODE, (
        "med_hold_win_s and med_hold_loss_s must stay; deferred hold-time "
        "work splits wins from losses"
    )


def test_token_to_token_legs_are_classified_not_dropped():
    # Memecoin -> memecoin is the routing/arb-bot signature. v1 let these
    # vanish silently; v2 labels them 'swap' and gates on swap_share.
    assert "'swap'" in CODE, (
        "memecoin-to-memecoin legs must be labeled 'swap', not dropped; "
        "that routing/arb signature is the v1 silent-loss bug"
    )
    assert "swap_share <= 0.50" in CODE, (
        "eligible/lane_c must keep swap_share <= 0.50 so labeled swaps "
        "are gated instead of vanishing from the tape"
    )


def test_routed_txs_are_excluded_from_outcomes_and_reported(code=None):
    # A tx with a 'swap' leg AND a quote leg is a multi-hop route; its sell
    # leg books another token's proceeds onto this one as a free win. The
    # 30-day export showed every Dune/GMGN disagreement carried this
    # fingerprint. The outcome path (priced) must drop routed legs; the
    # shape path (wal) must keep them and report how much was set aside.
    src = CODE if code is None else code
    txleg = _cte("txleg", src)
    assert "'swap'" in txleg and "'buy', 'sell'" in txleg, (
        "txleg must flag a tx on both a swap leg and a buy/sell leg; either "
        "alone is a benign standalone rotation or a clean swap"
    )
    assert "has_swap = 1 AND x.has_quote_leg = 1" in _cte("legs", src), (
        "legs.is_routed must require BOTH flags; one flag alone would "
        "either exclude the seed's standalone rotations or catch nothing"
    )
    assert "NOT l.is_routed" in _cte("priced", src), (
        "priced must exclude routed legs or multi-hop exits keep booking "
        "free wins onto the wrong token"
    )
    assert "AS routed_share" in _cte("wal", src), (
        "wal must report routed_share so the excluded volume is visible"
    )
    assert "routed_share" in _final_select_list(src), (
        "routed_share must be exported; rank.py gates on it"
    )


def test_window_is_sixty_days_with_scaled_caps():
    assert CODE.count("INTERVAL '60' DAY") == 2, (
        "bounds must use a 60-day window on both start_ts and start_month"
    )
    for lit, why in (
        ("w.n_txs >= 160", "lane floors scale 2x with the window"),
        ("w.n_txs < 16000", "ceiling scales 2x with the window"),
        ("w.n_txs >= 400", "final cadence floor scales 2x with the window"),
    ):
        assert lit in CODE, f"{lit}: {why}"
    assert CODE.count("w.n_txs < 16000") == 2, (
        "eligible and lane_c ceilings must stay in lockstep"
    )


def test_recency_and_last14_honest_wr_are_emitted(code=None):
    # 2 and 3 on the A-list had last fills 14 days ago; 5 printed 61%
    # over 60 days and 42% on GMGN with dumps. hours_since_last drops
    # the quiet ones; wr_last14 is honest (open bags = losses) on
    # last-14d legs only, and tok14_j requires a buy so an orphan sell
    # of an older bag cannot book a free win.
    src = CODE if code is None else code
    assert "AS last_ts" in _cte("wal", src), (
        "wal must emit last_ts so hours_since_last is max(block_time), "
        "not days_active"
    )
    assert "hours_since_last" in _final_select_list(src), (
        "hours_since_last must be exported; rank.py gates at 7 days"
    )
    assert "DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) <= 168" in _final_where(src), (
        "final WHERE must drop wallets silent more than 7 days so they "
        "do not consume the LIMIT 5000. Seed bypass stays."
    )
    tok14 = _cte("tok14", src)
    assert "INTERVAL '14' DAY" in tok14, (
        "tok14 must restrict slegs to the last 14 days"
    )
    assert "qty_bought > 0" in _cte("tok14_j", src), (
        "tok14_j must require a buy in the 14-day window; an orphan sell "
        "is the free-win bug on a shorter tape"
    )
    stats = _cte("tok14_stats", src)
    assert "AS n_token_pos_14" in stats, (
        "tok14_stats must count every bought token (honest denominator)"
    )
    assert "AS wr_last14" in stats, (
        "wr_last14 must be computed as wins / n_token_pos_14, not "
        "wins / resolved"
    )
    assert "n_token_pos_14" in _final_select_list(src)
    assert "wr_last14" in _final_select_list(src)


def test_mixed_quote_sessions_are_counted_and_converted():
    # A session with both USDG and WETH legs needs a common numeraire, and
    # we must be able to see how many sessions leaned on it.
    assert "n_quote_buckets" in CODE, (
        "sessions must count n_quote_buckets so mixed USDG/WETH sessions "
        "are visible"
    )
    assert "mixed_quote_share" in CODE, (
        "mixed_quote_share must stay so we can see how many sessions "
        "leaned on the cross-quote conversion"
    )
    assert "usd_per_unit" in CODE, (
        "qrate must emit usd_per_unit; mixed-quote sessions need a "
        "common numeraire"
    )


def test_guards_reject_demonstrated_bypasses():
    # In-memory mutations a review used to keep the old suite green.
    # Do not write these to disk; they exist only to prove the guards bite.
    tape_anchor = "AND t.tx_from NOT IN (SELECT addr FROM skip_from)"
    mut_lower_between = CODE.replace(
        tape_anchor,
        tape_anchor + "\n      AND t.amount_usd between 10 and 150",
        1,
    )
    _assert_rejects(
        lambda: test_no_usd_clip_band_in_executable_sql(mut_lower_between),
        "lowercase amount_usd BETWEEN in tape WHERE must fail",
    )

    mut_paired = CODE.replace(
        tape_anchor,
        tape_anchor + "\n      AND t.amount_usd >= 10 AND t.amount_usd <= 150",
        1,
    )
    _assert_rejects(
        lambda: test_no_usd_clip_band_in_executable_sql(mut_paired),
        "paired amount_usd comparisons in tape WHERE must fail",
    )

    legs_anchor = "    FROM tape\n),"
    mut_legs = CODE.replace(
        legs_anchor,
        "    FROM tape\n    WHERE amount_usd BETWEEN 10 AND 150\n),",
        1,
    )
    assert mut_legs != CODE, "legs FROM tape anchor must match once"
    _assert_rejects(
        lambda: test_no_usd_clip_band_in_executable_sql(mut_legs),
        "amount_usd BETWEEN on legs (no WHERE today) must fail",
    )

    priced_anchor = "      AND l.quote_qty > 0"
    mut_priced = CODE.replace(
        priced_anchor,
        priced_anchor + "\n      AND l.amount_usd BETWEEN 10 AND 150",
        1,
    )
    assert mut_priced != CODE, "priced quote_qty anchor must match once"
    _assert_rejects(
        lambda: test_no_usd_clip_band_in_executable_sql(mut_priced),
        "amount_usd BETWEEN appended to priced WHERE must fail",
    )

    mut_join = CODE.replace(
        "CROSS JOIN bounds b",
        "JOIN bounds b ON t.amount_usd BETWEEN 10 AND 150",
        1,
    )
    assert mut_join != CODE, "CROSS JOIN bounds b anchor must match once"
    _assert_rejects(
        lambda: test_no_usd_clip_band_in_executable_sql(mut_join),
        "amount_usd BETWEEN in tape JOIN ON (outside WHERE) must fail",
    )

    slegs_anchor = "    FROM priced p\n    JOIN sources s ON p.wallet = s.wallet\n),"
    mut_slegs = CODE.replace(
        slegs_anchor,
        "    FROM priced p\n    JOIN sources s ON p.wallet = s.wallet\n"
        "    WHERE p.quote_usd BETWEEN 10 AND 150\n),",
        1,
    )
    assert mut_slegs != CODE, "slegs FROM priced anchor must match once"
    _assert_rejects(
        lambda: test_no_usd_clip_band_in_executable_sql(mut_slegs),
        "quote_usd BETWEEN on slegs (no WHERE today) must fail",
    )

    sessions_anchor = (
        "    FROM numbered\n    WHERE session_id > 0\n    GROUP BY 1, 2, 3\n),"
    )
    mut_sessions = CODE.replace(
        sessions_anchor,
        "    FROM numbered\n    WHERE session_id > 0\n    GROUP BY 1, 2, 3\n"
        "    HAVING SUM(CASE WHEN side='sell' THEN quote_usd ELSE 0 END) <= 150\n),",
        1,
    )
    assert mut_sessions != CODE, "sessions GROUP BY anchor must match once"
    _assert_rejects(
        lambda: test_no_usd_clip_band_in_executable_sql(mut_sessions),
        "HAVING on quote_usd in sessions must fail",
    )

    where_anchor = "AND w.n_txs >= 400"
    mut_wr_where = CODE.replace(
        where_anchor,
        where_anchor + "\n        AND ss.n_wins * 1.0 / ss.n_resolved >= 0.70",
        1,
    )
    _assert_rejects(
        lambda: test_query_never_sorts_or_filters_on_win_rate(mut_wr_where),
        "n_wins / n_resolved gate in final WHERE must fail",
    )

    mut_fills_ratio = CODE.replace(
        where_anchor,
        where_anchor + "\n        AND w.n_fills * 1.0 / w.n_txs < 5",
        1,
    )
    assert mut_fills_ratio != CODE, "n_txs WHERE anchor must match once"
    test_query_never_sorts_or_filters_on_win_rate(mut_fills_ratio)

    mut_nr_where = CODE.replace(
        where_anchor,
        where_anchor + "\n        AND 1.0 / NULLIF(ss.n_resolved, 0) < 0.2",
        1,
    )
    _assert_rejects(
        lambda: test_query_never_sorts_or_filters_on_win_rate(mut_nr_where),
        "n_resolved as a division operand in final WHERE must fail",
    )

    order_anchor = "ORDER BY\n    is_seed DESC,"
    mut_wr_order = CODE.replace(
        order_anchor,
        "ORDER BY\n    ROUND(COALESCE(ss.n_wins,0)*1.0/NULLIF(ss.n_resolved,0),4) DESC,\n    is_seed DESC,",
        1,
    )
    _assert_rejects(
        lambda: test_query_never_sorts_or_filters_on_win_rate(mut_wr_order),
        "n_wins/n_resolved sort must fail",
    )

    mut_nr_sort = CODE.replace(
        order_anchor,
        "ORDER BY\n    n_resolved DESC,\n    is_seed DESC,",
        1,
    )
    test_query_never_sorts_or_filters_on_win_rate(mut_nr_sort)

    mut_nr_ratio_order = CODE.replace(
        order_anchor,
        "ORDER BY\n    1.0 / NULLIF(ss.n_resolved, 0) DESC,\n    is_seed DESC,",
        1,
    )
    _assert_rejects(
        lambda: test_query_never_sorts_or_filters_on_win_rate(mut_nr_ratio_order),
        "n_resolved as a division operand in ORDER BY must fail",
    )

    headerless = SQL.replace("`amount_usd BETWEEN 10 AND 150`", "")
    _assert_rejects(
        lambda: test_header_explains_why_the_tape_is_unfiltered(sql=headerless),
        "deleting the quoted v1 predicate from the header must fail",
    )

    # Routing guard: dropping the priced filter, or weakening is_routed
    # to a single flag, must both fail.
    mut_unrouted = CODE.replace("      AND NOT l.is_routed\n", "", 1)
    assert mut_unrouted != CODE, "priced routed filter anchor must match once"
    _assert_rejects(
        lambda: test_routed_txs_are_excluded_from_outcomes_and_reported(mut_unrouted),
        "removing NOT l.is_routed from priced must fail",
    )
    mut_one_flag = CODE.replace(
        "(x.has_swap = 1 AND x.has_quote_leg = 1) AS is_routed",
        "(x.has_swap = 1) AS is_routed",
        1,
    )
    assert mut_one_flag != CODE, "is_routed anchor must match once"
    _assert_rejects(
        lambda: test_routed_txs_are_excluded_from_outcomes_and_reported(mut_one_flag),
        "is_routed on has_swap alone (would drop the seed's rotations) must fail",
    )
    mut_no_share = CODE.replace(
        "    ROUND(w.routed_share, 4) AS routed_share,\n", "", 1
    )
    assert mut_no_share != CODE, "routed_share export anchor must match once"
    _assert_rejects(
        lambda: test_final_select_emits_the_contracted_columns(mut_no_share),
        "dropping routed_share from the export must fail",
    )

    mut_no_14 = CODE.replace(
        "    ROUND(t14.wr_last14, 4)         AS wr_last14\n", "", 1
    )
    assert mut_no_14 != CODE, "wr_last14 export anchor must match once"
    _assert_rejects(
        lambda: test_final_select_emits_the_contracted_columns(mut_no_14),
        "dropping wr_last14 from the export must fail",
    )
    mut_quiet = CODE.replace(
        "        AND DATE_DIFF('hour', w.last_ts, CURRENT_TIMESTAMP) <= 168\n",
        "",
        1,
    )
    assert mut_quiet != CODE, "7-day recency WHERE anchor must match once"
    _assert_rejects(
        lambda: test_recency_and_last14_honest_wr_are_emitted(mut_quiet),
        "removing the 7-day last-fill gate from final WHERE must fail",
    )


if __name__ == "__main__":
    test_executable_precondition_no_double_dash_in_literals()
    test_no_usd_clip_band_in_executable_sql()
    test_header_explains_why_the_tape_is_unfiltered()
    test_outcomes_use_a_proportional_cost_basis()
    test_query_never_sorts_or_filters_on_win_rate()
    test_all_five_closure_thresholds_are_emitted()
    test_final_select_emits_the_contracted_columns()
    test_seed_and_all_twenty_anchors_are_present()
    test_gate_mode_is_documented()
    test_both_lanes_are_tagged()
    test_held_loser_inputs_are_emitted_for_the_deferred_work()
    test_token_to_token_legs_are_classified_not_dropped()
    test_mixed_quote_sessions_are_counted_and_converted()
    test_routed_txs_are_excluded_from_outcomes_and_reported()
    test_window_is_sixty_days_with_scaled_caps()
    test_recency_and_last14_honest_wr_are_emitted()
    test_guards_reject_demonstrated_bypasses()
    print("ok")
