import inspect
import json
import tempfile
import time
from pathlib import Path

import dash


def test_dash_never_uses_exec_rpc():
    src = Path(__file__).with_name("dash.py").read_text()
    assert "MIRROR_EXEC_RPC" not in src
    assert "ALCHEMY_RPC" not in src
    assert "eth_getTransactionReceipt" in src
    assert "eth_getBalance" not in src
    assert "Mozilla/5.0" in src
    assert "api.blockscout.com/4663" in src
    assert "BS_TOKEN_MISS_TTL" in src
    assert "RPC_TX_MISS_TTL" in src
    assert '<td colspan="3">flat</td>' not in src
    assert "bagsEmpty" in src
    assert "bags off" in src
    assert "open_book()" not in inspect.getsource(dash.desk_payload)
    assert "swapper − deposits" in src
    assert "cash − deposits" not in src
    assert "incl gas" not in src
    assert "id=\"pnl24\"" not in src
    assert "pending" in src
    assert "match_leader" in src
    assert "match_cap_usdg" in src
    assert 'name="min_eth"' in src
    assert 'name="cap_eth"' in src
    assert "fetching PnL" in src
    assert "PnL fetch failed — retrying" in src
    assert "PnL off" in src
    assert "DASH_PNL" in src
    assert "MIRROR_DASH_PNL" in src
    assert "id=\"sizeStatus\"" in src
    assert "saving…" in src
    assert "saved · cap" in src
    assert "pnl_status" in src
    assert "MIRROR_EXEC_RPC" not in src
    assert "eth_getBalance" not in src
    assert "TAIL.poll()" not in inspect.getsource(dash.snapshot)
    assert "TAIL.poll()" not in inspect.getsource(dash.desk_payload)
    assert "TAIL.poll()" not in inspect.getsource(dash.tape_payload)
    assert "TAIL.poll()" not in inspect.getsource(dash.Handler.do_GET)
    assert "roster_tape_rows" in inspect.getsource(dash.tape_payload)
    assert 'data-tape-sub="roster"' in src
    assert 'data-tape-sub="full"' in src
    assert 'let tapeSub = "roster"' in src
    assert "no roster rows" in src
    assert 'id="patchedBtn"' not in src
    assert "/api/patched-copy" in src
    assert "lastDesk.patched_copy" in src


def test_interesting_includes_gas_and_ghost():
    assert "Skip(GasBudget)" in dash.INTERESTING
    assert "GhostDrop" in dash.INTERESTING
    assert "CatchUp" in dash.INTERESTING
    assert "CatchDown" in dash.INTERESTING
    assert "InvRaise" in dash.INTERESTING
    assert "QueueDrop" in dash.INTERESTING
    assert "Skip(Stale)" in dash.INTERESTING
    assert "NewestFrameOnly" in dash.INTERESTING
    assert "Coalesced" in dash.INTERESTING
    assert "ExitRevert" in dash.INTERESTING
    assert "NeverFilled" in dash.INTERESTING


def test_blockscout_key_allowlist_skips_rpc(tmp_path: Path):
    env = tmp_path / "sleeper.env"
    env.write_text(
        "MIRROR_EXEC_RPC=https://example.invalid\n"
        "MIRROR_WALLET_KEY=secret\n"
        "SLEEPER_BLOCKSCOUT_KEY=proapi_testkey\n"
    )
    assert dash.load_blockscout_key((env,)) == "proapi_testkey"


def test_pick_token_bal_blockscout_shape():
    rows = [
        {
            "token": {"address_hash": dash.USDG, "symbol": "USDG"},
            "value": "3784699",
        },
        {
            "token": {"address": dash.WETH},
            "value": "2000000000000000",
        },
    ]
    assert dash._pick_token_bal(rows, dash.USDG) == 3784699
    assert dash._pick_token_bal(rows, dash.WETH) == 2000000000000000
    assert dash._pick_token_bal([], dash.USDG) == 0
    assert dash._pick_token_bal(None, dash.USDG) is None


def test_transfers_to_summary_buy_and_sell():
    token = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    buy = [
        {
            "token": {"address": dash.USDG},
            "from": {"hash": dash.SWAPPER},
            "to": {"hash": "0x1111111111111111111111111111111111111111"},
            "total": {"value": "500000"},
        },
        {
            "token": {"address": token},
            "from": {"hash": "0x1111111111111111111111111111111111111111"},
            "to": {"hash": dash.SWAPPER},
            "total": {"value": "99"},
        },
    ]
    row = dash.transfers_to_summary("0x" + "ab" * 32, buy, 1700000000, "ok")
    assert row["usdg_out"] == 500000
    assert row["usdg_in"] == 0
    assert row["token"] == token
    assert row["status"] == 1


def test_token_meta_resolves_blockscout_name():
    addr = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    info = dash.parse_token_info(
        {
            "address_hash": addr,
            "name": "Pickles Robinhood Agent",
            "symbol": "PICKLES",
            "decimals": "18",
        }
    )
    assert info["name"] == "Pickles Robinhood Agent"
    assert info["symbol"] == "PICKLES"
    assert dash.meta_resolved(info, addr)
    assert not dash.meta_resolved({"symbol": "82EF", "name": "token"}, addr)
    assert dash.hex_stub(addr) == "82EF"


def test_cache_load_drops_hex_stubs(tmp: Path):
    dash.CACHE = tmp / "dash-cache.json"
    addr = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    good = "0xd39c5ed500000000000000000000000000000000"
    dash.CACHE.write_text(
        json.dumps(
            {
                "tokens": {
                    addr: {"symbol": "82EF", "name": "token", "decimals": 18},
                    good: {"symbol": "REAL", "name": "Real Token", "decimals": 18},
                },
                "txs": {},
            }
        )
    )
    with dash._CACHE_LOCK:
        dash._MEM["tokens"] = {}
    dash._cache_load()
    assert addr not in dash._MEM["tokens"]
    assert dash._MEM["tokens"][good]["name"] == "Real Token"


def test_transfers_ingest_token_name():
    token = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    with dash._CACHE_LOCK:
        dash._MEM["tokens"].pop(token, None)
    dash.transfers_to_summary(
        "0x" + "ab" * 32,
        [
            {
                "token": {
                    "address": token,
                    "name": "Pickles Robinhood Agent",
                    "symbol": "PICKLES",
                },
                "from": {"hash": "0x1111111111111111111111111111111111111111"},
                "to": {"hash": dash.SWAPPER},
                "total": {"value": "99"},
            }
        ],
        1700000000,
        "ok",
    )
    assert dash._MEM["tokens"][token]["symbol"] == "PICKLES"
    assert dash._MEM["tokens"][token]["name"] == "Pickles Robinhood Agent"


def test_fmt_and_parse():
    assert dash.parse_u256("500000") == 500000
    assert dash.parse_u256("0x2") == 2
    assert dash.usdg_fmt(500000) == "0.5"
    assert dash.usdg_fmt(4284699) == "4.284699"
    assert dash.fmt_units(10**18, 18) == "1"
    assert dash.valid_addr("0x1111111111111111111111111111111111111111")
    assert not dash.valid_addr("0x123")


def test_pnl_pct_next_to_amount():
    assert dash.pnl_pct(96068, 500000) == 19.2136
    assert dash.pct_fmt(19.2136) == "+19.2%"
    assert dash.pct_fmt(-8.0) == "-8.0%"
    assert dash.pct_fmt(0.0) == "0.0%"
    assert dash.pnl_pct(None, 500000) is None
    assert dash.pnl_pct(1, 0) is None
    assert dash.pct_fmt(None) == ""


def test_usd_marks_wrap_gas_and_usdg():
    rates = {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}
    wrap = {
        "usdg_out": 500000,
        "usdg_in": 0,
        "weth_out": 202185780883876,
        "weth_in": 202185780883876,
        "fee_wei": 119981717954000,
    }
    legs = dash.tx_to_usd(wrap, rates)
    assert abs(legs["buy_usd"] - 0.5) < 1e-9
    assert legs["sell_usd"] == 0
    assert abs(legs["gas_usd"] - 0.239963435908) < 1e-6
    sell = {
        "usdg_out": 0,
        "usdg_in": 596068,
        "weth_out": 0,
        "weth_in": 0,
        "fee_wei": 119981717954000,
    }
    out = dash.tx_to_usd(sell, rates)
    assert abs(out["sell_usd"] - 0.596068) < 1e-9
    weth_buy = {
        "usdg_out": 0,
        "usdg_in": 0,
        "weth_out": 10**15,
        "weth_in": 0,
        "fee_wei": 0,
    }
    assert abs(dash.tx_to_usd(weth_buy, rates)["buy_usd"] - 2.0) < 1e-9
    assert dash.parse_fee_wei({"fee": {"type": "actual", "value": "119981717954000"}}) == 119981717954000
    assert dash.parse_fee_wei({"gas_used": "2", "gas_price": "3"}) == 6
    assert dash.usd_fmt(0.096068) == "0.0961"
    assert dash.fee_from_transfers([{"transaction": {"fee": {"value": "9"}}}]) == 9


def test_mark_portfolio_usd():
    rates = {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}
    bags = [
        {"token": {"address": dash.USDG, "decimals": "6"}, "value": "3500000"},
        {"token": {"address": dash.WETH, "decimals": "18"}, "value": str(10**15)},
        {
            "token": {"address": "0x82effee58389561a3b9e93ccbaf1129d32ba35fa", "decimals": "18"},
            "value": "99",
        },
    ]
    out = dash.mark_portfolio(10**15, 0, bags, rates)
    assert abs(out["portfolio_usd"] - 7.5) < 1e-9
    assert out["unmarked_bags"] == 0
    assert abs(out["usdg_usd"] - 3.5) < 1e-9


def test_human_usdg_half_is_raw_500000():
    sizes = dash.apply_human_sizes({"usdg": "0.5", "weth": "0.0001", "native": "0.0001"})
    assert sizes["usdg"] == "500000"
    assert sizes["weth"] == "100000000000000"
    assert sizes["native"] == "100000000000000"


def test_human_usdg_20_is_raw_20000000():
    sizes = dash.apply_human_sizes({"usdg": "20"})
    assert sizes["usdg"] == "20000000"
    assert dash.usdg_fmt(20_000_000) == "20"


def test_match_caps_from_human_200_at_4k_eth():
    caps = dash.match_caps_from_human("200", {"usdg": 1.0, "eth": 4000.0, "weth": 4000.0})
    assert caps["usdg"] == "200000000"
    assert caps["weth"] == str(int(0.05 * 10**18))
    assert caps["native"] == caps["weth"]


def test_match_caps_from_human_refuses_missing_eth_px():
    try:
        dash.match_caps_from_human("200", {"usdg": 1.0, "eth": 0.0, "weth": 0.0})
    except ValueError:
        return
    raise AssertionError("expected ValueError")


def test_save_sizes_match_on_writes_caps(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    dash.write_roster([entry])
    dash.DESK.write_text(json.dumps({"usdg": "20000000", "weth": "1", "native": "1"}))
    sizes = dash.save_sizes(
        {
            "address": entry["address"],
            "usdg": "20",
            "weth": "0.0001",
            "native": "0.0001",
            "match_leader": True,
            "match_cap_usdg": "200",
            "cap_eth": "0.05",
        }
    )
    assert sizes["usdg"] == "20000000"
    desk = json.loads(dash.DESK.read_text())
    assert desk["match_leader"] is True
    assert desk["match_cap_usdg"] == "200"
    row = json.loads(dash.ROSTER.read_text())[0]
    assert row["match_leader"] is True
    assert row["match_cap_by_asset"][dash.USDG] == "200000000"
    assert row["match_cap_by_asset"][dash.WETH] == str(int(0.05 * 10**18))
    assert row["match_cap_by_asset"][dash.NATIVE] == str(int(0.05 * 10**18))
    assert row["size_by_asset"][dash.USDG] == "20000000"


def test_save_sizes_match_off_keeps_last_caps(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "timer",
            "reentries": False,
        }
    )
    entry["match_leader"] = True
    entry["match_cap_by_asset"] = {dash.USDG: "200000000"}
    dash.write_roster([entry])
    dash.DESK.write_text(
        json.dumps(
            {
                "usdg": "20000000",
                "weth": "1",
                "native": "1",
                "match_leader": True,
                "match_cap_usdg": "200",
            }
        )
    )
    dash.save_sizes(
        {
            "address": entry["address"],
            "usdg": "20",
            "weth": "0.0001",
            "native": "0.0001",
            "match_leader": False,
        }
    )
    desk = json.loads(dash.DESK.read_text())
    assert desk["match_leader"] is False
    assert desk["match_cap_usdg"] == "200"
    row = json.loads(dash.ROSTER.read_text())[0]
    assert row["match_leader"] is False
    assert row["match_cap_by_asset"][dash.USDG] == "200000000"
    assert row["size_by_asset"][dash.USDG] == "20000000"


def test_cached_usd_rates_none_without_eth():
    dash._MEM["rates"] = {}
    dash._MEM["rates_at"] = 0.0
    assert dash.cached_usd_rates() is None
    dash._MEM["rates"] = {"usdg": 1.0, "eth": 4000.0, "weth": 4000.0}
    got = dash.cached_usd_rates()
    assert got["eth"] == 4000.0
    assert got["usdg"] == 1.0


def test_save_sizes_match_on_uses_cached_eth(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    dash.write_roster([entry])
    dash.DESK.write_text(json.dumps({"usdg": "20000000", "weth": "1", "native": "1"}))
    dash._MEM["rates"] = {}
    dash._MEM["rates_at"] = 0.0
    called = []
    real = dash.usd_rates
    dash.usd_rates = lambda: called.append("live") or {"usdg": 1.0, "eth": 1.0, "weth": 1.0}
    try:
        sizes = dash.save_sizes(
            {
                "address": entry["address"],
                "usdg": "20",
                "weth": "0.0001",
                "native": "0.0001",
                "match_leader": True,
                "match_cap_usdg": "200",
                "cap_eth": "0.05",
            }
        )
        assert sizes["usdg"] == "20000000"
        assert called == []
        row = json.loads(dash.ROSTER.read_text())[0]
        assert row["match_cap_by_asset"][dash.USDG] == "200000000"
        assert row["match_cap_by_asset"][dash.WETH] == str(int(0.05 * 10**18))
    finally:
        dash.usd_rates = real


def test_save_sizes_match_on_no_cached_eth_writes_usdg(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    dash.write_roster([entry])
    dash.DESK.write_text(json.dumps({"usdg": "20000000", "match_leader": False}))
    dash._MEM["rates"] = {}
    dash._MEM["rates_at"] = 0.0
    called = []
    real = dash.usd_rates
    dash.usd_rates = lambda: called.append("live") or {"usdg": 1.0, "eth": 4000.0, "weth": 4000.0}
    try:
        dash.save_sizes(
            {
                "address": entry["address"],
                "usdg": "20",
                "weth": "0.0001",
                "native": "0.0001",
                "match_leader": True,
                "match_cap_usdg": "200",
            }
        )
        assert called == []
        row = dash.load_roster_entries()[0]
        assert row["match_cap_by_asset"][dash.USDG] == "200000000"
        assert dash.WETH not in (row.get("match_cap_by_asset") or {})
    finally:
        dash.usd_rates = real


def _desk_tmp(tmp: Path) -> None:
    dash.STATE = tmp / "state.json"
    dash.CONTROL = tmp / "control.json"
    dash.DESK = tmp / "desk.json"
    dash.ROSTER = tmp / "roster.json"
    dash.BOOK = tmp / "book.json"
    dash.BALANCES = tmp / "balances.json"
    dash.TAPE = tmp / "tape.jsonl"
    dash.PID = tmp / "detect.pid"
    dash.STATE.write_text(json.dumps({"paused": False, "shadow": False, "seen": []}))
    dash.CONTROL.write_text(json.dumps({"paused": False}))
    dash.DESK.write_text(
        json.dumps(
            {
                "usdg": "15000000",
                "weth": "100000000000000",
                "native": "100000000000000",
                "match_leader": True,
                "match_cap_usdg": "200",
            }
        )
    )
    dash.ROSTER.write_text("[]")
    dash.BOOK.write_text(
        json.dumps(
            {
                "positions": [
                    {
                        "token": "0x82effee58389561a3b9e93ccbaf1129d32ba35fa",
                        "amount": "50",
                        "exit_mode": "mirror_proportion",
                        "leader": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
                    }
                ]
            }
        )
    )
    dash.BALANCES.write_text(
        json.dumps(
            {
                "ts": time.time(),
                "eoa_eth": str(10**15),
                "swapper_eth": "0",
                "usdg": "148341416",
                "weth": str(10**15),
            }
        )
    )
    dash.TAPE.write_text("")
    dash.TAIL.reset()
    dash._MEM["pnl_status"] = "fetching"
    dash._MEM["pnl"] = {}
    dash._MEM["rates"] = {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}
    dash._MEM["rates_at"] = time.time()


def test_live_balances_sidecar_no_blockscout(tmp: Path):
    dash.BALANCES = tmp / "balances.json"
    dash.BALANCES.write_text(
        json.dumps(
            {
                "ts": time.time() - 4,
                "eoa_eth": str(10**15),
                "swapper_eth": "0",
                "usdg": "148341416",
                "weth": str(10**15),
            }
        )
    )
    dash._MEM["rates"] = {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}
    dash._MEM["rates_at"] = time.time()
    calls = []
    real_bs = dash._bs_get
    real_rates = dash.usd_rates
    dash._bs_get = lambda *a, **k: calls.append("bs") or (_ for _ in ()).throw(RuntimeError("bs"))
    dash.usd_rates = lambda: calls.append("rates") or (_ for _ in ()).throw(RuntimeError("rates"))
    try:
        out = dash.live_balances()
        assert calls == []
        assert out["source"] == "detect"
        assert out["usdg"] == 148341416
    finally:
        dash._bs_get = real_bs
        dash.usd_rates = real_rates


def test_desk_payload_fetching_is_local_only(tmp: Path):
    _desk_tmp(tmp)
    calls = []
    real_bs = dash._bs_get
    real_rpc = dash._rpc_result
    real_rates = dash.usd_rates
    real_fund = dash.load_funding
    real_enrich = dash.enrich_rounds
    dash._bs_get = lambda *a, **k: calls.append("bs") or (_ for _ in ()).throw(RuntimeError("bs"))
    dash._rpc_result = lambda *a, **k: calls.append("rpc") or (_ for _ in ()).throw(RuntimeError("rpc"))
    dash.usd_rates = lambda: calls.append("rates") or (_ for _ in ()).throw(RuntimeError("rates"))
    dash.load_funding = lambda: calls.append("fund") or (_ for _ in ()).throw(RuntimeError("fund"))
    dash.enrich_rounds = lambda *a, **k: calls.append("enrich") or (_ for _ in ()).throw(RuntimeError("enrich"))
    try:
        s = dash.desk_payload()
        assert calls == []
        assert s["pnl_status"] == "fetching"
        assert s["paused"] is False
        assert s["match_cap_usdg"] == "200"
        assert s["positions"] == []
        assert s["balances"]["usdg"] == 148341416
        assert s["pnl_total"] is None
        assert s["trades"] == []
        assert s["funded_fmt"] is None
    finally:
        dash._bs_get = real_bs
        dash._rpc_result = real_rpc
        dash.usd_rates = real_rates
        dash.load_funding = real_fund
        dash.enrich_rounds = real_enrich


def test_desk_payload_attaches_published_ready(tmp: Path):
    _desk_tmp(tmp)
    dash.publish_pnl(
        "ready",
        {
            "pnl_total": 1.5,
            "pnl_total_fmt": "1.5",
            "pnl_kind": "cash",
            "trades": [{"token": "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"}],
            "funded_fmt": "10",
            "funded_ok": True,
        },
    )
    s = dash.desk_payload()
    assert s["pnl_status"] == "ready"
    assert s["pnl_total"] == 1.5
    assert s["trades"][0]["token"].endswith("ba35fa")
    assert s["funded_fmt"] == "10"


def test_desk_payload_failed_clears_numbers(tmp: Path):
    _desk_tmp(tmp)
    dash.publish_pnl("ready", {"pnl_total": 1.5, "pnl_total_fmt": "1.5", "trades": [{}]})
    dash.publish_pnl("failed", None)
    s = dash.desk_payload()
    assert s["pnl_status"] == "failed"
    assert s["pnl_total"] is None
    assert s["trades"] == []


def test_desk_payload_off_is_local_only(tmp: Path):
    _desk_tmp(tmp)
    dash.publish_pnl("off", None)
    calls = []
    real_bs = dash._bs_get
    real_rpc = dash._rpc_result
    real_rates = dash.usd_rates
    real_fund = dash.load_funding
    real_enrich = dash.enrich_rounds
    dash._bs_get = lambda *a, **k: calls.append("bs") or (_ for _ in ()).throw(RuntimeError("bs"))
    dash._rpc_result = lambda *a, **k: calls.append("rpc") or (_ for _ in ()).throw(RuntimeError("rpc"))
    dash.usd_rates = lambda: calls.append("rates") or (_ for _ in ()).throw(RuntimeError("rates"))
    dash.load_funding = lambda: calls.append("fund") or (_ for _ in ()).throw(RuntimeError("fund"))
    dash.enrich_rounds = lambda *a, **k: calls.append("enrich") or (_ for _ in ()).throw(RuntimeError("enrich"))
    try:
        s = dash.desk_payload()
        assert calls == []
        assert s["pnl_status"] == "off"
        assert s["paused"] is False
        assert s["pnl_total"] is None
        assert s["trades"] == []
        assert s["positions"] == []
    finally:
        dash._bs_get = real_bs
        dash._rpc_result = real_rpc
        dash.usd_rates = real_rates
        dash.load_funding = real_fund
        dash.enrich_rounds = real_enrich


def test_desk_payload_skips_book(tmp: Path):
    _desk_tmp(tmp)
    dash.BOOK.write_text("{")  # would throw if parsed
    real = dash.open_book
    dash.open_book = lambda: (_ for _ in ()).throw(RuntimeError("book"))
    try:
        s = dash.desk_payload()
        assert s["positions"] == []
        assert s["paused"] is False
    finally:
        dash.open_book = real


def test_ingest_skips_uncapped_events_when_pnl_off(tmp: Path):
    _tape_tmp(tmp)
    prev = dash.DASH_PNL
    dash.DASH_PNL = False
    try:
        dash.TAPE.write_text(
            json.dumps({"decision": "WouldFire", "tx_hash": "0x" + "ab" * 32}) + "\n"
            + json.dumps({"decision": "OurFill", "our_hash": "0x" + "cd" * 32}) + "\n"
        )
        dash.TAIL.poll()
        assert dash.TAIL.events_copy() == []
        assert dash.TAIL.view()["tape_rows"] == 2
        assert dash.TAIL.view()["hits"]
    finally:
        dash.DASH_PNL = prev
        dash.TAIL.reset()


def test_ingest_keeps_events_when_pnl_on(tmp: Path):
    _tape_tmp(tmp)
    prev = dash.DASH_PNL
    dash.DASH_PNL = True
    try:
        dash.TAPE.write_text(json.dumps({"decision": "WouldFire", "tx_hash": "0x" + "ab" * 32}) + "\n")
        dash.TAIL.poll()
        assert len(dash.TAIL.events_copy()) == 1
        assert dash.TAIL.events_copy()[0]["decision"] == "WouldFire"
    finally:
        dash.DASH_PNL = prev
        dash.TAIL.reset()


def test_run_pnl_pass_ready_and_failed(tmp: Path):
    _desk_tmp(tmp)
    real_enrich = dash.enrich_rounds
    real_fund = dash.load_funding
    real_bal = dash.fetch_balances
    dash.fetch_balances = lambda: {"usdg_usd": 10.0, "weth_usd": 0.0}
    dash.load_funding = lambda: {"ok": True, "usdg": 0, "weth": 0}
    dash.enrich_rounds = lambda rounds: {
        "trades": [{"token": "0xabc"}],
        "rates": {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0},
        "pnl_total": 2.0,
        "pnl_total_fmt": "2",
        "pnl_24h": 2.0,
        "pnl_24h_fmt": "2",
        "pnl_closed": 1,
        "pnl_omitted": 0,
        "pnl_open": 0,
        "pnl_orphaned": 0,
    }
    try:
        assert dash.run_pnl_pass() == "ready"
        s = dash.desk_payload()
        assert s["pnl_status"] == "ready"
        assert s["tape_pnl"] == 2.0
        assert abs(s["pnl_total"] - 10.0) < 1e-9
        dash.enrich_rounds = lambda rounds: (_ for _ in ()).throw(RuntimeError("boom"))
        assert dash.run_pnl_pass() == "failed"
        s = dash.desk_payload()
        assert s["pnl_status"] == "failed"
        assert s["pnl_total"] is None
    finally:
        dash.enrich_rounds = real_enrich
        dash.load_funding = real_fund
        dash.fetch_balances = real_bal


def _tape_tmp(tmp: Path) -> None:
    dash.TAPE = tmp / "tape.jsonl"
    dash.TAIL.reset()


def test_poll_stops_at_chunk_and_sets_caught_up(tmp: Path):
    _tape_tmp(tmp)
    a = json.dumps({"decision": "WouldFire", "token": "0x" + "aa" * 20}) + "\n"
    b = json.dumps({"decision": "OurFill", "token": "0x" + "bb" * 20}) + "\n"
    dash.TAPE.write_bytes((a + b).encode())
    old = dash.TAPE_POLL_CHUNK
    dash.TAPE_POLL_CHUNK = len(a.encode())
    try:
        assert dash.TAPE_POLL_CHUNK < len((a + b).encode())
        assert dash.TAIL.poll() is True
        assert dash.TAIL.caught_up is False
        assert dash.TAIL.offset < dash.TAPE.stat().st_size
        assert dash.TAIL.poll() is True
        assert dash.TAIL.caught_up is True
        assert dash.TAIL.rows == 2
        assert dash.TAIL.poll() is False
        assert dash.TAIL.caught_up is True
    finally:
        dash.TAPE_POLL_CHUNK = old


def test_poll_holds_split_json_line(tmp: Path):
    _tape_tmp(tmp)
    line = json.dumps({"decision": "WouldFire", "token": "0x" + "cc" * 20}) + "\n"
    raw = line.encode()
    old = dash.TAPE_POLL_CHUNK
    dash.TAPE_POLL_CHUNK = max(8, len(raw) - 1)
    try:
        dash.TAPE.write_bytes(raw)
        assert dash.TAIL.poll() is False
        assert dash.TAIL.rows == 0
        assert dash.TAIL.leftover
        assert dash.TAIL.caught_up is False
        assert dash.TAIL.poll() is True
        assert dash.TAIL.rows == 1
        assert dash.TAIL.leftover == b""
        assert dash.TAIL.caught_up is True
    finally:
        dash.TAPE_POLL_CHUNK = old


def test_poll_missing_tape_is_caught_up(tmp: Path):
    _tape_tmp(tmp)
    assert not dash.TAPE.exists()
    assert dash.TAIL.poll() is False
    assert dash.TAIL.caught_up is True


def test_request_payloads_do_not_poll(tmp: Path):
    _desk_tmp(tmp)
    dash.TAPE.write_text(json.dumps({"decision": "WouldFire", "token": "0x" + "aa" * 20}) + "\n")

    def boom(*a, **k):
        raise RuntimeError("poll")

    real = dash.TAIL.poll
    dash.TAIL.poll = boom
    try:
        s = dash.snapshot()
        d = dash.desk_payload()
        t = dash.tape_payload()
        assert s["paused"] is False
        assert d["pnl_status"] == "fetching"
        assert "tape_rows" in t
    finally:
        dash.TAIL.poll = real


def test_tape_payload_prefix_after_partial_poll(tmp: Path):
    _tape_tmp(tmp)
    dash.STATE = tmp / "state.json"
    dash.CONTROL = tmp / "control.json"
    dash.STATE.write_text(json.dumps({"paused": False, "shadow": True, "seen": []}))
    dash.CONTROL.write_text(json.dumps({"paused": False}))
    a = json.dumps({"decision": "WouldFire", "token": "0x" + "aa" * 20}) + "\n"
    b = json.dumps({"decision": "OurFill", "token": "0x" + "bb" * 20}) + "\n"
    dash.TAPE.write_bytes((a + b).encode())
    old = dash.TAPE_POLL_CHUNK
    dash.TAPE_POLL_CHUNK = len(a.encode())
    try:
        dash.TAIL.poll()
        t = dash.tape_payload()
        assert t["tape_rows"] < 2
        assert dash.TAIL.caught_up is False
    finally:
        dash.TAPE_POLL_CHUNK = old


def test_run_pnl_pass_does_not_poll(tmp: Path):
    _desk_tmp(tmp)
    dash.TAIL.caught_up = True
    called = []
    real_poll = dash.TAIL.poll
    dash.TAIL.poll = lambda: called.append("poll")
    real_enrich = dash.enrich_rounds
    real_fund = dash.load_funding
    real_bal = dash.fetch_balances
    dash.fetch_balances = lambda: {"usdg_usd": 10.0, "weth_usd": 0.0}
    dash.load_funding = lambda: {"ok": True, "usdg": 0, "weth": 0}
    dash.enrich_rounds = lambda rounds: {
        "trades": [],
        "rates": {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0},
        "pnl_total": 0.0,
        "pnl_total_fmt": "0",
        "pnl_24h": 0.0,
        "pnl_24h_fmt": "0",
        "pnl_closed": 0,
        "pnl_omitted": 0,
        "pnl_open": 0,
        "pnl_orphaned": 0,
    }
    try:
        assert dash.run_pnl_pass() == "ready"
        assert called == []
    finally:
        dash.TAIL.poll = real_poll
        dash.enrich_rounds = real_enrich
        dash.load_funding = real_fund
        dash.fetch_balances = real_bal


def test_pnl_loop_waits_until_caught_up(tmp: Path):
    _tape_tmp(tmp)
    assert dash.TAIL.ingest_caught_up() is False
    dash.TAPE.write_text("")
    assert dash.TAIL.poll() is False
    assert dash.TAIL.ingest_caught_up() is True


def test_source_starts_ingest_worker():
    src = Path(__file__).with_name("dash.py").read_text()
    assert "def start_ingest_worker" in src
    assert "start_ingest_worker()" in src
    assert "dash-ingest" in src
    assert dash.DASH_PNL is False
    main_src = inspect.getsource(dash.main)
    assert "if DASH_PNL:" in main_src
    assert "start_pnl_worker()" in main_src
    assert 'publish_pnl("off", None)' in main_src
    assert "TAIL.poll()" not in inspect.getsource(dash.run_pnl_pass)
    assert "TAIL.poll()" not in inspect.getsource(dash._pnl_loop)


def test_decorate_roster_shows_human_usdg():
    rows = dash.decorate_roster(
        [
            {
                "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
                "size_by_asset": {dash.USDG: "20000000"},
            }
        ]
    )
    assert rows[0]["usdg_fmt"] == "20"
    assert rows[0]["size_by_asset"][dash.USDG] == "20000000"


def test_pair_rounds_buy_then_sell():
    token = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    leader = "0x2a16e2aaa49774d4446b1b5732872cf932396b00"
    ev = [
        {
            "decision": "OurFill",
            "token": token,
            "leader": leader,
            "our_hash": "0x" + "ab" * 32,
            "entry_delta": 1,
        },
        {
            "decision": "OurExit",
            "token": token,
            "leader": leader,
            "tx_hash": "0x" + "cd" * 32,
        },
        {
            "decision": "OurFill",
            "token": token,
            "leader": leader,
            "our_hash": "0x" + "11" * 32,
        },
    ]
    rounds = dash.pair_rounds(ev)
    assert len(rounds) == 2
    closed = [r for r in rounds if r["state"] == "closed"]
    opened = [r for r in rounds if r["state"] == "open"]
    orphaned = [r for r in rounds if r["state"] == "orphaned"]
    assert len(closed) == 1 and len(opened) == 0 and len(orphaned) == 1
    assert closed[0]["buy_hashes"][0].startswith("0xabab")
    assert closed[0]["sell_hashes"][0].startswith("0xcdcd")
    assert closed[0]["entry_delta"] == 1
    assert orphaned[0].get("entry_delta") is None
    held = dash.pair_rounds(ev, {token})
    assert [r["state"] for r in held if r["buy_hashes"][0].startswith("0x11")] == ["open"]
    twice = dash.pair_rounds(ev + ev)
    assert len([r for r in twice if r["state"] == "closed"]) == 1
    assert len([r for r in twice if r["state"] == "orphaned"]) == 1


def test_open_book_skips_blank_and_empty_book(tmp: Path):
    dash.BOOK = tmp / "book.json"
    real = dash.token_meta
    dash.token_meta = lambda addr, network=True: {"symbol": "X", "name": "X", "decimals": 18}
    try:
        dash.BOOK.write_text(
            json.dumps(
                {
                    "positions": [
                        {"token": "", "amount": "1", "exit_mode": "timer"},
                        {
                            "token": "0x82effee58389561a3b9e93ccbaf1129d32ba35fa",
                            "amount": "50",
                            "exit_mode": "mirror_proportion",
                        },
                    ]
                }
            )
        )
        rows = dash.open_book()
        assert len(rows) == 1
        assert rows[0]["token"].endswith("ba35fa")
        dash.BOOK.write_text(json.dumps({"positions": [], "inventory": [{"token": "0x1"}]}))
        assert dash.open_book() == []
    finally:
        dash.token_meta = real


def test_write_control_does_not_touch_state(tmp: Path):
    state = tmp / "state.json"
    state.write_text(json.dumps({"paused": False, "shadow": False, "seen": ["0x1"]}))
    dash.CONTROL = tmp / "control.json"
    dash.STATE = state
    dash.write_control(True)
    assert json.loads((tmp / "control.json").read_text()) == {
        "paused": True,
        "patched_copy": False,
    }
    assert json.loads(state.read_text())["seen"] == ["0x1"]
    assert dash.control_paused(False) is True


def test_pause_write_keeps_patched_copy(tmp: Path):
    dash.CONTROL = tmp / "control.json"
    dash.CONTROL.write_text(json.dumps({"paused": False, "patched_copy": True}))
    dash.write_control(True)
    assert json.loads(dash.CONTROL.read_text()) == {
        "paused": True,
        "patched_copy": False,
    }


def test_write_patched_copy_keeps_paused(tmp: Path):
    dash.CONTROL = tmp / "control.json"
    dash.CONTROL.write_text(json.dumps({"paused": False, "patched_copy": False}))
    dash.write_patched_copy(True)
    assert json.loads(dash.CONTROL.read_text()) == {
        "paused": False,
        "patched_copy": False,
    }
    assert dash.control_patched_copy(False) is False


def test_snapshot_exposes_patched_copy(tmp: Path):
    _desk_tmp(tmp)
    dash.CONTROL.write_text(json.dumps({"paused": False, "patched_copy": True}))
    s = dash.snapshot()
    assert s["paused"] is False
    assert s["patched_copy"] is True


def test_validate_leader_and_remove(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    assert entry["reentries"] is True
    dash.write_roster([entry])
    out = dash.upsert_leader({"remove": entry["address"]})
    assert out == []


def test_validate_leader_stores_name():
    entry = dash.validate_leader({
        "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
        "exit_mode": "mirror_proportion",
        "reentries": True,
        "name": "  1c66  ",
    })
    assert entry["name"] == "1c66"
    assert "name" not in dash.validate_leader({
        "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })


def test_validate_leader_rejects_long_name():
    try:
        dash.validate_leader({
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "timer",
            "name": "x" * 49,
        })
        raise AssertionError("expected ValueError")
    except ValueError as e:
        assert "name" in str(e)


def test_patch_leader_renames_and_clears(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    first = dash.validate_leader({
        "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
        "exit_mode": "mirror_proportion",
        "reentries": True,
        "name": "old",
    })
    dash.write_roster([first])
    out = dash.patch_leader({"address": first["address"], "name": "new"})
    assert out[0]["name"] == "new"
    out = dash.patch_leader({"address": first["address"], "name": ""})
    assert "name" not in out[0] or not out[0].get("name")
    rows = json.loads(dash.ROSTER.read_text())
    assert not rows[0].get("name")


def test_leaders_name_ui():
    src = Path(__file__).with_name("dash.py").read_text()
    assert 'name="name"' in src
    assert "leader-name" in src
    assert "data-name-addr=" in src


def test_validate_leader_max_adds_one(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
            "max_adds": "1",
        }
    )
    assert entry["max_adds"] == 1
    other = dash.validate_leader(
        {
            "address": "0x547dd6e4b0296446837d15776e1d9318ba20824f",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    assert other.get("max_adds") is None
    dash.write_roster([entry, other])
    rows = json.loads(dash.ROSTER.read_text())
    assert rows[0]["max_adds"] == 1
    assert rows[1]["max_adds"] is None


def test_validate_leader_max_adds_zero():
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
            "max_adds": 0,
        }
    )
    assert entry["max_adds"] == 0


def test_validate_leader_empty_max_adds_clears(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    first = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
            "max_adds": "1",
        }
    )
    dash.write_roster([first])
    cleared = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
            "max_adds": "",
        }
    )
    assert cleared["max_adds"] is None
    dash.upsert_leader(cleared)
    row = json.loads(dash.ROSTER.read_text())[0]
    assert row.get("max_adds") in (None,)


def test_validate_leader_rejects_bad_max_adds():
    for bad in ("-1", "1.5", "x"):
        try:
            dash.validate_leader(
                {
                    "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
                    "exit_mode": "timer",
                    "reentries": False,
                    "max_adds": bad,
                }
            )
        except ValueError:
            continue
        raise AssertionError(f"expected ValueError for {bad!r}")


def test_dash_html_has_max_adds_field():
    src = Path(__file__).with_name("dash.py").read_text()
    assert 'name="max_adds"' in src
    assert "<th>Adds</th>" in src
    assert "data-max-adds=" in src
    assert "max_adds: maxAdds ? maxAdds.value" in src


def test_patch_leader_sets_max_adds_one_row_only(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    a = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    b = dash.validate_leader(
        {
            "address": "0x547dd6e4b0296446837d15776e1d9318ba20824f",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    dash.write_roster([a, b])
    out = dash.patch_leader(
        {
            "address": a["address"],
            "exit_mode": "mirror_proportion",
            "max_adds": "1",
        }
    )
    by = {dash._norm(r["address"]): r for r in out}
    assert by[dash._norm(a["address"])]["max_adds"] == 1
    assert by[dash._norm(b["address"])].get("max_adds") is None
    rows = json.loads(dash.ROSTER.read_text())
    assert rows[0]["max_adds"] == 1
    assert rows[1].get("max_adds") is None


def test_patch_leader_empty_max_adds_clears(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    first = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
            "max_adds": "1",
        }
    )
    dash.write_roster([first])
    out = dash.patch_leader(
        {
            "address": first["address"],
            "max_adds": "",
        }
    )
    assert out[0]["max_adds"] is None


def test_patch_leader_max_adds_zero(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    first = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    dash.write_roster([first])
    out = dash.patch_leader({"address": first["address"], "max_adds": 0})
    assert out[0]["max_adds"] == 0


def test_patch_leader_rejects_bad_max_adds(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    first = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "timer",
            "reentries": False,
        }
    )
    dash.write_roster([first])
    for bad in ("-1", "1.5", "x"):
        try:
            dash.patch_leader({"address": first["address"], "max_adds": bad})
        except ValueError:
            continue
        raise AssertionError(f"expected ValueError for {bad!r}")
    assert dash.load_roster_entries()[0].get("max_adds") is None


def test_patch_leader_omits_max_adds_leaves_existing(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    first = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
            "max_adds": "1",
        }
    )
    dash.write_roster([first])
    out = dash.patch_leader(
        {
            "address": first["address"],
            "exit_mode": "packed",
        }
    )
    assert out[0]["exit_mode"] == "packed"
    assert out[0]["max_adds"] == 1


def test_validate_leader_lane_a_arms():
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_or_timer",
            "reentries": False,
            "hold": 480,
            "tp_bps": 3000,
            "sl_bps": 5000,
        }
    )
    assert entry["hold"] == 480
    assert entry["tp_bps"] == 3000
    assert entry["sl_bps"] == 5000
    assert "sell_after_blocks" not in entry


def test_validate_leader_rejects_tp_bps_on_packed():
    try:
        dash.validate_leader(
            {
                "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
                "exit_mode": "packed",
                "reentries": False,
                "tp_bps": 3000,
            }
        )
    except ValueError as e:
        assert "tp_bps" in str(e)
        return
    raise AssertionError("expected ValueError")


def test_validate_leader_rejects_sell_after_on_timer():
    try:
        dash.validate_leader(
            {
                "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
                "exit_mode": "timer",
                "reentries": False,
                "sell_after_blocks": 2,
            }
        )
    except ValueError as e:
        assert "sell_after_blocks" in str(e)
        return
    raise AssertionError("expected ValueError")


def test_validate_leader_packed_omits_absent_sell_after():
    entry = dash.validate_leader(
        {
            "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
            "exit_mode": "packed",
            "reentries": False,
        }
    )
    assert "sell_after_blocks" not in entry


def test_validate_leader_packed_sell_after_blocks():
    entry = dash.validate_leader(
        {
            "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
            "exit_mode": "packed",
            "reentries": False,
            "sell_after_blocks": 2,
        }
    )
    assert entry["sell_after_blocks"] == 2
    assert "tp_bps" not in entry


def test_dash_html_has_lane_knobs():
    src = Path(dash.__file__).read_text()
    assert 'id="tpLabel"' in src
    assert 'id="slLabel"' in src
    assert 'id="sellAfterLabel"' in src
    assert 'id="tpBps"' in src
    assert 'id="tpLadder"' in src
    assert "data-tp-add" in src


def test_validate_leader_proportion_tps():
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
            "tps": [
                {"bps": 5000, "sell_bps": 2500},
                {"bps": 10000, "sell_bps": 2500},
            ],
        }
    )
    assert entry["tps"] == [
        {"bps": 5000, "sell_bps": 2500},
        {"bps": 10000, "sell_bps": 2500},
    ]


def test_validate_leader_rejects_tps_on_timer():
    try:
        dash.validate_leader(
            {
                "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
                "exit_mode": "timer",
                "reentries": False,
                "tps": [{"bps": 5000, "sell_bps": 2500}],
            }
        )
    except ValueError as e:
        assert "tps" in str(e)
        return
    raise AssertionError("expected ValueError")


def test_patch_leader_sets_and_clears_tps(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    first = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        }
    )
    dash.write_roster([first])
    out = dash.patch_leader(
        {
            "address": first["address"],
            "tps": [{"bps": 5000, "sell_bps": 5000}],
        }
    )
    assert out[0]["tps"] == [{"bps": 5000, "sell_bps": 5000}]
    cleared = dash.patch_leader(
        {"address": first["address"], "exit_mode": "timer", "tps": []}
    )
    assert "tps" not in cleared[0]


def test_validate_leader_mirror_or_timer_defaults_hold_900(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_or_timer",
            "reentries": False,
        }
    )
    assert entry["exit_mode"] == "mirror_or_timer"
    assert entry["reentries"] is False
    assert entry["hold"] == 900


def test_validate_leader_mirror_or_timer_keeps_explicit_hold():
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "mirror_or_timer",
            "reentries": False,
            "hold": 600,
        }
    )
    assert entry["hold"] == 600


def test_validate_leader_timer_omitted_hold_has_no_hold_key():
    entry = dash.validate_leader(
        {
            "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
            "exit_mode": "timer",
            "reentries": False,
        }
    )
    assert "hold" not in entry


def test_validate_leader_rejects_unknown_mode():
    try:
        dash.validate_leader(
            {
                "address": "0x2a16E2aAA49774d4446b1B5732872CF932396b00",
                "exit_mode": "nonesuch",
            }
        )
    except ValueError as e:
        assert "exit_mode" in str(e)
        return
    raise AssertionError("expected ValueError")


def test_upsert_timer_drops_stale_hold_from_mirror_or_timer(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    addr = "0x2a16E2aAA49774d4446b1B5732872CF932396b00"
    dash.upsert_leader(
        {
            "address": addr,
            "exit_mode": "mirror_or_timer",
            "reentries": False,
        }
    )
    out = dash.upsert_leader(
        {
            "address": addr,
            "exit_mode": "timer",
            "reentries": False,
        }
    )
    assert len(out) == 1
    assert out[0]["exit_mode"] == "timer"
    assert "hold" not in out[0]


def test_validate_leader_accepts_packed(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    entry = dash.validate_leader({
        "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
        "exit_mode": "packed",
        "reentries": False,
    })
    assert entry["exit_mode"] == "packed"
    assert entry["reentries"] is False


def test_patch_leader_changes_mode_keeps_size(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
        "exit_mode": "timer",
        "reentries": False,
    })
    e["size_by_asset"] = {dash.WETH: "2100000000000000"}
    dash.write_roster([e])
    out = dash.patch_leader({
        "address": e["address"],
        "exit_mode": "packed",
    })
    assert out[0]["exit_mode"] == "packed"
    assert out[0]["size_by_asset"][dash.WETH] == "2100000000000000"


def test_save_sizes_one_row_only(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    a = dash.validate_leader({
        "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
        "exit_mode": "packed",
        "reentries": False,
    })
    b = dash.validate_leader({
        "address": "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3",
        "exit_mode": "packed",
        "reentries": False,
    })
    b["size_by_asset"] = {}
    dash.write_roster([a, b])
    dash.save_sizes({
        "address": a["address"],
        "weth": "0.0021",
        "native": "0.0021",
        "match_leader": False,
    })
    rows = dash.load_roster_entries()
    by = {dash._norm(r["address"]): r for r in rows}
    assert by[dash._norm(a["address"])]["size_by_asset"][dash.WETH] == "2100000000000000"
    assert by[dash._norm(b["address"])].get("size_by_asset") in ({}, None) or \
        not by[dash._norm(b["address"])]["size_by_asset"]


def test_save_sizes_without_address_still_400(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    dash.write_roster([dash.validate_leader({
        "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
        "exit_mode": "packed",
        "reentries": False,
    })])
    try:
        dash.save_sizes({"weth": "0.0021", "native": "0.0021", "match_leader": False})
        raise AssertionError("expected ValueError")
    except ValueError as e:
        assert "address" in str(e).lower()


def test_save_sizes_apply_all_armed_and_disarmed(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    dash._MEM["rates"] = {}
    a = dash.validate_leader({
        "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
        "exit_mode": "packed",
        "reentries": False,
    })
    b = dash.validate_leader({
        "address": "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3",
        "exit_mode": "packed",
        "reentries": False,
    })
    b["last_size_by_asset"] = dict(b.get("size_by_asset") or {})
    b["size_by_asset"] = {}
    dash.write_roster([a, b])
    out = dash.save_sizes({
        "apply_all": True,
        "weth": "0.003",
        "native": "0.003",
        "usdg": "1",
        "match_leader": False,
    })
    assert out["applied"] == 2
    rows = dash.load_roster_entries()
    by = {dash._norm(r["address"]): r for r in rows}
    assert dash.leader_armed(by[dash._norm(a["address"])])
    assert by[dash._norm(a["address"])]["size_by_asset"][dash.WETH] == "3000000000000000"
    assert not dash.leader_armed(by[dash._norm(b["address"])])
    assert (by[dash._norm(b["address"])].get("size_by_asset") or {}) == {}
    assert by[dash._norm(b["address"])]["last_size_by_asset"][dash.WETH] == "3000000000000000"
    desk = json.loads(dash.DESK.read_text())
    assert desk["weth"] == "3000000000000000"


def test_apply_all_ui():
    src = Path(__file__).with_name("dash.py").read_text()
    assert "Apply to all" in src
    assert "apply_all: true" in src


def test_fills_payload_missing_file_is_empty(tmp: Path):
    dash.FILLS = tmp / "fills.jsonl"
    dash.ROSTER = tmp / "roster.json"
    dash.write_roster([])
    assert dash.fills_payload() == {"fills": []}


def test_fills_payload_newest_first_dedup_our_hash(tmp: Path):
    dash.FILLS = tmp / "fills.jsonl"
    dash.ROSTER = tmp / "roster.json"
    leader = "0x1c66ae54d5e4ee86980c90edbc55ddb29161b4ea"
    dash.write_roster([{"address": leader, "name": "1c66", "size_by_asset": {}}])
    tok = "0x8fb94c4a78b487c64ec2eb0f2559415f8e203d45"
    h1 = "0x" + "11" * 32
    h2 = "0x" + "22" * 32
    dash.FILLS.write_text("\n".join([
        json.dumps({"ts": 1, "token": tok, "leader": leader, "our_hash": h1, "entry_delta": 1}),
        json.dumps({"ts": 2, "token": tok, "leader": leader, "our_hash": h1, "entry_delta": 1}),
        json.dumps({"ts": 3, "token": tok, "leader": leader, "our_hash": h2, "entry_delta": 2}),
    ]) + "\n")
    fills = dash.fills_payload()["fills"]
    assert [r["our_hash"] for r in fills] == [h2, h1]
    assert fills[1]["name"] == "1c66"
    assert fills[0]["gmgn"] == dash.GMGN + tok
    assert "book.json" not in inspect.getsource(dash.fills_payload)
    assert "TAPE" not in inspect.getsource(dash.fills_payload)
    assert "_bs_get" not in inspect.getsource(dash.fills_payload)
    assert "_rpc_result" not in inspect.getsource(dash.fills_payload)
    assert "TAIL.poll()" not in inspect.getsource(dash.fills_payload)


def test_fills_ui():
    src = Path(__file__).with_name("dash.py").read_text()
    assert 'data-tab="fills"' in src
    assert 'id="fillsBody"' in src
    assert "no fills yet" in src
    assert "/api/fills" in src
    assert "robin.etherscan.io/tx/" in src


def test_save_sizes_min_eth_no_rates(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    dash._MEM["rates"] = {}
    dash._MEM["rates_at"] = 0.0
    called = []
    real = dash.usd_rates
    dash.usd_rates = lambda: called.append("live") or {"usdg": 1.0, "eth": 4000.0, "weth": 4000.0}
    try:
        e = dash.validate_leader({
            "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        })
        dash.write_roster([e])
        dash.save_sizes({
            "address": e["address"],
            "weth": "0.0022",
            "native": "0.001",
            "match_leader": False,
            "min_eth": "0.0041",
        })
        row = dash.load_roster_entries()[0]
        assert row["min_leader_wei"] == "4100000000000000"
        assert called == []
    finally:
        dash.usd_rates = real


def test_save_sizes_empty_min_eth_is_zero(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })
    e["min_leader_wei"] = "4100000000000000"
    dash.write_roster([e])
    dash.save_sizes({
        "address": e["address"],
        "weth": "0.0022",
        "native": "0.001",
        "match_leader": False,
        "min_eth": "",
    })
    assert dash.load_roster_entries()[0]["min_leader_wei"] == "0"


def test_add_without_min_preserves_existing_min(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    e = dash.validate_leader({
        "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })
    e["min_leader_wei"] = "4100000000000000"
    dash.write_roster([e])
    dash.upsert_leader({
        "address": e["address"],
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })
    assert dash.load_roster_entries()[0]["min_leader_wei"] == "4100000000000000"


def test_disarm_preserves_min_leader_wei(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })
    e["min_leader_wei"] = "4100000000000000"
    e["size_by_asset"] = {dash.WETH: "2200000000000000", dash.NATIVE: "1000000000000000"}
    dash.write_roster([e])
    off = dash.patch_leader({"address": e["address"], "disarm": True})
    assert off[0]["min_leader_wei"] == "4100000000000000"


def test_save_sizes_match_on_cap_eth_no_rates(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    dash._MEM["rates"] = {}
    dash._MEM["rates_at"] = 0.0
    called = []
    real = dash.usd_rates
    dash.usd_rates = lambda: called.append("live") or {"usdg": 1.0, "eth": 4000.0, "weth": 4000.0}
    try:
        e = dash.validate_leader({
            "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
            "exit_mode": "mirror_proportion",
            "reentries": True,
        })
        dash.write_roster([e])
        dash.save_sizes({
            "address": e["address"],
            "weth": "0.0022",
            "native": "0.001",
            "match_leader": True,
            "match_cap_usdg": "200",
            "cap_eth": "0.05",
            "min_eth": "0.0041",
        })
        row = dash.load_roster_entries()[0]
        assert row["match_leader"] is True
        assert row["match_cap_by_asset"][dash.USDG] == "200000000"
        assert row["match_cap_by_asset"][dash.WETH] == "50000000000000000"
        assert row["match_cap_by_asset"][dash.NATIVE] == "50000000000000000"
        assert called == []
    finally:
        dash.usd_rates = real


def test_save_sizes_empty_cap_eth_keeps_weth(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })
    e["match_cap_by_asset"] = {
        dash.USDG: "200000000",
        dash.WETH: "50000000000000000",
        dash.NATIVE: "50000000000000000",
    }
    dash.write_roster([e])
    dash.save_sizes({
        "address": e["address"],
        "weth": "0.0022",
        "native": "0.001",
        "match_leader": True,
        "match_cap_usdg": "200",
        "cap_eth": "",
    })
    row = dash.load_roster_entries()[0]
    assert row["match_cap_by_asset"][dash.WETH] == "50000000000000000"
    assert row["match_cap_by_asset"][dash.NATIVE] == "50000000000000000"
    assert row["match_cap_by_asset"][dash.USDG] == "200000000"


def test_save_sizes_match_off_cap_eth_still_writes(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })
    dash.write_roster([e])
    dash.save_sizes({
        "address": e["address"],
        "weth": "0.0022",
        "native": "0.001",
        "match_leader": False,
        "cap_eth": "0.05",
    })
    row = dash.load_roster_entries()[0]
    assert row["match_leader"] is False
    assert row["match_cap_by_asset"][dash.WETH] == "50000000000000000"
    assert row["match_cap_by_asset"][dash.NATIVE] == "50000000000000000"


def test_disarm_preserves_eth_cap(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
        "exit_mode": "mirror_proportion",
        "reentries": True,
    })
    e["size_by_asset"] = {dash.WETH: "2200000000000000", dash.NATIVE: "1000000000000000"}
    e["match_cap_by_asset"] = {dash.WETH: "50000000000000000", dash.NATIVE: "50000000000000000"}
    dash.write_roster([e])
    off = dash.patch_leader({"address": e["address"], "disarm": True})
    assert off[0]["last_match_cap_by_asset"][dash.WETH] == "50000000000000000"
    on = dash.patch_leader({"address": e["address"], "arm": True})
    assert on[0]["match_cap_by_asset"][dash.WETH] == "50000000000000000"


def test_decorate_roster_cap_eth_fmt():
    rows = dash.decorate_roster(
        [
            {
                "address": "0x3a1345bc81e8479438234826f52e885f6817e4ef",
                "match_cap_by_asset": {dash.WETH: "50000000000000000"},
            },
            {
                "address": "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3",
                "match_cap_by_asset": {},
            },
        ]
    )
    assert rows[0]["cap_eth_fmt"] == "0.05"
    assert rows[1]["cap_eth_fmt"] == ""


def test_disarm_stashes_and_arm_restores(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
        "exit_mode": "packed",
        "reentries": False,
    })
    e["size_by_asset"] = {
        dash.WETH: "2100000000000000",
        dash.NATIVE: "2100000000000000",
    }
    e["match_leader"] = False
    dash.write_roster([e])
    off = dash.patch_leader({"address": e["address"], "disarm": True})
    assert off[0]["size_by_asset"] == {}
    assert off[0]["last_size_by_asset"][dash.WETH] == "2100000000000000"
    assert dash.leader_armed(off[0]) is False
    on = dash.patch_leader({"address": e["address"], "arm": True})
    assert on[0]["size_by_asset"][dash.WETH] == "2100000000000000"
    assert on[0]["size_by_asset"][dash.NATIVE] == "2100000000000000"
    assert dash.leader_armed(on[0]) is True


def test_arm_without_saved_sizes_raises(tmp: Path):
    dash.ROSTER = tmp / "roster.json"
    dash.DESK = tmp / "desk.json"
    e = dash.validate_leader({
        "address": "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3",
        "exit_mode": "packed",
        "reentries": False,
    })
    e["size_by_asset"] = {}
    dash.write_roster([e])
    try:
        dash.patch_leader({"address": e["address"], "arm": True})
    except ValueError as err:
        assert "saved sizes" in str(err)
    else:
        raise AssertionError("expected ValueError")


def test_decorate_roster_marks_armed_and_size_fmt():
    rows = dash.decorate_roster(
        [
            {
                "address": "0xd20dd65c55188862eaa022009102d2438a8691d6",
                "size_by_asset": {dash.WETH: "2100000000000000"},
            },
            {
                "address": "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3",
                "size_by_asset": {},
            },
        ]
    )
    assert rows[0]["armed"] is True
    assert "WETH" in rows[0]["size_fmt"]
    assert rows[1]["armed"] is False
    assert rows[1]["size_fmt"] == "off"


def test_leaders_enable_disable_ui():
    src = Path(dash.__file__).read_text()
    assert "data-enable" in src
    assert "setLeaderArmed" in src
    assert 'data-arm="' not in src
    assert "armLeader(" not in src
    assert "<th>On</th>" in src
    assert "first sell or clock" in src
    assert 'id="holdLabel"' in src


def test_leaders_armed_only_ui():
    src = Path(dash.__file__).read_text()
    assert 'let showOff = false' in src
    assert "function renderLeaders" in src
    assert "id=\"leaderOffBtn\"" in src
    assert "Show ${off.length} off" in src
    assert "Hide off" in src
    assert "no armed leaders" in src
    assert "roster.filter((r) => r.armed)" in src
    assert "on.concat(off)" in src


def test_tape_subtabs_ui():
    src = Path(dash.__file__).read_text()
    assert 'data-tape-sub="roster"' in src
    assert 'data-tape-sub="full"' in src
    assert 'id="tapeSubnav"' in src
    assert 'let tapeSub = "roster"' in src
    assert "t.roster" in src
    assert "t.recent" in src
    assert "no roster rows" in src


def test_roster_tape_rows_filters_leaders():
    on = "0xD20dD65C55188862EAa022009102d2438a8691d6"
    off = "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3"
    rows = [
        {"decision": "WouldFire", "leader": on, "token": "0x" + "aa" * 20},
        {"decision": "Skip(Stale)", "leader": None, "token": "0x" + "bb" * 20},
        {"decision": "WouldFire", "leader": off.upper(), "token": "0x" + "cc" * 20},
        {"decision": "OurFill", "leader": on.lower(), "token": "0x" + "dd" * 20},
    ]
    addrs = dash.roster_addrs([{"address": on}])
    out = dash.roster_tape_rows(rows, addrs)
    assert [r["token"] for r in out] == ["0x" + "aa" * 20, "0x" + "dd" * 20]
    assert dash.roster_tape_rows(rows, set()) == []


def test_tape_payload_splits_roster_and_full(tmp: Path):
    _desk_tmp(tmp)
    on = "0xd20dd65c55188862eaa022009102d2438a8691d6"
    other = "0x4d9644d05fe2123b4eafa8d7fd31b0ea430726f3"
    dash.ROSTER.write_text(json.dumps([{"address": on, "size_by_asset": {}}]))
    dash.TAPE.write_text(
        json.dumps({"decision": "WouldFire", "leader": on, "token": "0x" + "aa" * 20})
        + "\n"
        + json.dumps({"decision": "WouldFire", "leader": other, "token": "0x" + "bb" * 20})
        + "\n"
        + json.dumps({"decision": "Skip(Stale)", "token": "0x" + "cc" * 20})
        + "\n"
    )
    dash.TAIL.poll()
    t = dash.tape_payload()
    assert len(t["recent"]) == 3
    assert [r["token"] for r in t["roster"]] == ["0x" + "aa" * 20]
    assert t["recent"][0]["token"] == "0x" + "cc" * 20
    assert "roster" in t
    assert t["tape_rows"] == 3


def test_tape_payload_carries_patched_skip_and_ours(tmp: Path):
    # KnownUnadapted on a rostered leader must say why PatchedCopy declined, and
    # a WouldFire we signed must expose our hash next to the leader's.
    _desk_tmp(tmp)
    on = "0x7f08779b038a081ededc171a6401d54c7db41ee5"
    dash.ROSTER.write_text(json.dumps([{"address": on, "size_by_asset": {}}]))
    dash.TAPE.write_text(
        json.dumps({
            "decision": "Skip(KnownUnadapted)", "leader": on, "venue": "unknown",
            "tx_hash": "0x" + "fa" * 32, "unadapted_reason": "no_pool_in_calldata",
            "patched_skip": "not_a_buy",
        }) + "\n"
        + json.dumps({
            "decision": "WouldFire", "leader": on, "venue": "patched",
            "tx_hash": "0x" + "c5" * 32, "our_hash": "0x" + "db" * 32,
        }) + "\n"
        + json.dumps({
            "decision": "WouldFire", "leader": on, "venue": "patched",
            "tx_hash": "0x" + "b5" * 32,
        }) + "\n"
    )
    dash.TAIL.poll()
    t = dash.tape_payload()
    by_tx = {r["tx_hash"]: r for r in t["roster"]}
    assert by_tx["0x" + "fa" * 32]["patched_skip"] == "not_a_buy"
    assert by_tx["0x" + "fa" * 32]["unadapted_reason"] == "no_pool_in_calldata"
    assert by_tx["0x" + "c5" * 32]["our_hash"] == "0x" + "db" * 32
    assert by_tx["0x" + "b5" * 32]["our_hash"] is None
    assert by_tx["0x" + "b5" * 32]["patched_skip"] is None


def test_tape_ui_renders_patched_skip_and_ours():
    src = Path(dash.__file__).read_text()
    assert "r.patched_skip" in src
    assert "r.unadapted_reason" in src
    assert "r.our_hash" in src
    assert "ours" in src


def _padded(addr: str) -> str:
    return "0x" + "0" * 24 + dash._norm(addr)[2:]


def _transfer_log(token: str, frm: str, to: str, amt: int) -> dict:
    return {
        "address": token,
        "topics": [dash.TRANSFER_TOPIC, _padded(frm), _padded(to)],
        "data": hex(amt),
    }


def test_receipt_logs_sum_swapper_legs():
    token = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    pool = "0x1111111111111111111111111111111111111111"
    receipt = {
        "status": "0x1",
        "gasUsed": "0x2",
        "effectiveGasPrice": "0x3",
        "timestamp": hex(1_700_000_000),
        "logs": [
            _transfer_log(dash.USDG, dash.SWAPPER, pool, 20_000_000),
            _transfer_log(token, pool, dash.SWAPPER, 99),
        ],
    }
    row = dash.receipt_to_summary("0x" + "ab" * 32, receipt)
    assert row["usdg_out"] == 20_000_000
    assert row["usdg_in"] == 0
    assert row["token"] == token
    assert row["fee_wei"] == 6
    assert row["status"] == 1
    assert row["ts"] == 1_700_000_000
    assert dash.tx_row_complete(row)
    assert not dash.tx_row_complete(
        {"usdg_in": 0, "usdg_out": 0, "weth_in": 0, "weth_out": 0, "fee_wei": 0}
    )


def test_bs_404_does_not_backoff():
    assert dash.bs_http_error_backoff(404) is None
    assert dash.bs_http_error_backoff(400) is None
    assert dash.bs_http_error_backoff(401) == 300.0
    assert dash.bs_http_error_backoff(402) == 300.0
    assert dash.bs_http_error_backoff(429, "12") == 12.0
    assert dash.bs_http_error_backoff(503) == 30.0


def test_cache_load_drops_empty_tx_stubs(tmp: Path):
    dash.CACHE = tmp / "dash-cache.json"
    h = "0x" + "ab" * 32
    dash.CACHE.write_text(
        json.dumps(
            {
                "tokens": {},
                "txs": {
                    h: {
                        "hash": h,
                        "usdg_in": 0,
                        "usdg_out": 0,
                        "weth_in": 0,
                        "weth_out": 0,
                        "fee_wei": 0,
                    }
                },
            }
        )
    )
    with dash._CACHE_LOCK:
        dash._MEM["tokens"] = {}
        dash._MEM["txs"] = {}
    dash._cache_load()
    assert h not in dash._MEM["txs"]


def test_tx_summary_uses_receipt_not_blockscout(tmp: Path):
    dash.CACHE = tmp / "dash-cache.json"
    h = "0x" + "ab" * 32
    pool = "0x1111111111111111111111111111111111111111"
    real_bs = dash._bs_get
    real_rpc = dash._rpc_result

    def boom(path: str, timeout: float = 12.0):
        raise AssertionError(f"blockscout {path}")

    def fake_rpc(method: str, params: list, timeout: float = 8.0):
        assert method == "eth_getTransactionReceipt"
        return {
            "status": "0x1",
            "gasUsed": hex(10**6),
            "effectiveGasPrice": hex(10**9),
            "timestamp": hex(1_700_000_000),
            "logs": [
                _transfer_log(dash.USDG, dash.SWAPPER, pool, 20_000_000),
            ],
        }

    dash._bs_get = boom
    dash._rpc_result = fake_rpc
    dash._MEM["try_txs"] = {}
    dash._MEM["txs"] = {}
    try:
        row = dash.tx_summary(h, [8])
        assert row["usdg_out"] == 20_000_000
        assert row["fee_wei"] == 10**6 * 10**9
        assert dash._MEM["txs"][h]["usdg_out"] == 20_000_000
        dash._rpc_result = lambda *a, **k: (_ for _ in ()).throw(AssertionError("cached"))
        again = dash.tx_summary(h, [8])
        assert again["usdg_out"] == 20_000_000
    finally:
        dash._bs_get = real_bs
        dash._rpc_result = real_rpc


def test_tx_summary_does_not_cache_null_receipt():
    h = "0x" + "cd" * 32
    real = dash._rpc_result
    dash._rpc_result = lambda *a, **k: None
    dash._MEM["try_txs"] = {}
    dash._MEM["txs"] = {}
    try:
        assert dash.tx_summary(h, [8]) is None
        assert h not in dash._MEM["txs"]
    finally:
        dash._rpc_result = real


def test_blockscout_misses_are_rate_limited():
    real_bs = dash._bs_get
    real_rpc = dash._rpc_result
    bs_calls: list[str] = []
    rpc_calls: list[tuple] = []

    def fake_bs(path: str, timeout: float = 12.0):
        bs_calls.append(path)
        return None

    def fake_rpc(method: str, params: list, timeout: float = 8.0):
        rpc_calls.append((method, params[0] if params else None))
        return None

    dash._bs_get = fake_bs
    dash._rpc_result = fake_rpc
    dash._MEM["try_tokens"] = {}
    dash._MEM["try_txs"] = {}
    dash._MEM["bs_backoff_until"] = 0.0
    dash._MEM["tokens"] = {}
    dash._MEM["txs"] = {}
    addr = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    h = "0x" + "ab" * 32
    try:
        dash.token_meta(addr)
        dash.token_meta(addr)
        dash.tx_summary(h, [8])
        dash.tx_summary(h, [8])
        assert bs_calls.count(f"/tokens/{addr}") == 1
        assert all("token-transfers" not in p for p in bs_calls)
        assert rpc_calls.count(("eth_getTransactionReceipt", h)) == 1
    finally:
        dash._bs_get = real_bs
        dash._rpc_result = real_rpc


def test_balances_ttl_skips_blockscout(tmp: Path):
    real = dash._bs_get
    calls: list[str] = []

    def fake(path: str, timeout: float = 12.0):
        calls.append(path)
        if "token-balances" in path:
            return []
        return {"coin_balance": "0", "exchange_rate": "2000"}

    dash._bs_get = fake
    dash.BALANCES = tmp / "missing-balances.json"
    dash._MEM["rpc_at"] = 0.0
    dash._MEM["rpc"] = {}
    dash._MEM["rates"] = {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}
    dash._MEM["rates_at"] = time.time()
    dash._MEM["bs_backoff_until"] = 0.0
    try:
        dash.fetch_balances()
        first = len(calls)
        dash.fetch_balances()
        assert len(calls) == first
        assert first == 3
        assert dash.BS_BAL_TTL >= 30
    finally:
        dash._bs_get = real


def test_sidecar_balances_skip_blockscout(tmp: Path):
    dash.BALANCES = tmp / "balances.json"
    dash.BALANCES.write_text(
        json.dumps(
            {
                "ts": time.time() - 4,
                "eoa_eth": str(10**15),
                "swapper_eth": "0",
                "usdg": "148341416",
                "weth": str(10**15),
            }
        )
    )
    real = dash._bs_get
    calls: list[str] = []

    def fake(path: str, timeout: float = 12.0):
        calls.append(path)
        return None

    dash._bs_get = fake
    dash._MEM["rates"] = {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}
    dash._MEM["rates_at"] = time.time()
    try:
        out = dash.fetch_balances()
        assert calls == []
        assert out["source"] == "detect"
        assert out["usdg"] == 148341416
        assert out["usdg_fmt"] == "148.341416"
        assert abs(out["portfolio_usd"] - 152.341416) < 1e-6
        assert out["age_s"] >= 4
    finally:
        dash._bs_get = real


def test_enrich_omits_unindexed_and_subtracts_gas():
    token = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    buy_h = "0x" + "ab" * 32
    sell_h = "0x" + "cd" * 32
    rounds = [
        {
            "leader": "0x2a16e2aaa49774d4446b1b5732872cf932396b00",
            "token": token,
            "buy_hashes": [buy_h],
            "sell_hashes": [sell_h],
            "open": False,
            "state": "closed",
            "venue": "e492",
            "entry_delta": 1,
        }
    ]
    real_tx = dash.tx_summary
    real_meta = dash.token_meta
    real_rates = dash.usd_rates
    dash.token_meta = lambda addr, network=True: {"symbol": "X", "name": "X", "decimals": 18}
    dash.usd_rates = lambda: {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}

    def missing(h, budget=None):
        return None

    dash.tx_summary = missing
    try:
        out = dash.enrich_rounds(rounds)
        assert out["pnl_total"] == 0
        assert out["pnl_omitted"] == 1
        assert out["pnl_closed"] == 1
        assert out["trades"][0]["state"] == "closed"
        assert out["trades"][0]["pnl_usd"] is None
        assert out["trades"][0]["pnl_fmt"] == ""
    finally:
        pass

    def legs(h, budget=None):
        if h == buy_h:
            return {
                "usdg_out": 20_000_000,
                "usdg_in": 0,
                "weth_out": 0,
                "weth_in": 0,
                "fee_wei": 10**15,
                "ts": int(time.time()),
                "status": 1,
            }
        return {
            "usdg_out": 0,
            "usdg_in": 21_000_000,
            "weth_out": 0,
            "weth_in": 0,
            "fee_wei": 10**15,
            "ts": int(time.time()),
            "status": 1,
        }

    dash.tx_summary = legs
    try:
        out = dash.enrich_rounds(rounds)
        # +1 USDG minus 0.001 ETH * $2000 * 2 txs = +1 - 4
        assert abs(out["pnl_total"] - (-3.0)) < 1e-9
        assert out["pnl_closed"] == 1
        assert out["trades"][0]["pnl_usdg"] == 1_000_000
        assert abs(out["trades"][0]["gas_usd"] - 4.0) < 1e-9
        assert abs(out["trades"][0]["pnl_usd"] - (-3.0)) < 1e-9
    finally:
        dash.tx_summary = real_tx
        dash.token_meta = real_meta
        dash.usd_rates = real_rates


def test_funding_identity_nets_eoa_desk_and_skips_internal_eth():
    funder = "0x3333333333333333333333333333333333333333"
    pool = "0x8366a39cc670b4001a1121b8f6a443a643e40951"
    usdg = [
        {
            "token": {"address": dash.USDG},
            "from": {"hash": funder},
            "to": {"hash": dash.SWAPPER},
            "total": {"value": "149562641"},
        },
        {
            "token": {"address": dash.USDG},
            "from": {"hash": dash.SWAPPER},
            "to": {"hash": funder},
            "total": {"value": "20000000"},
        },
        {
            "token": {"address": dash.USDG},
            "from": {"hash": pool},
            "to": {"hash": dash.SWAPPER},
            "total": {"value": "50000000"},
        },
    ]
    known = {
        dash._norm(funder): False,
        dash._norm(pool): True,
        dash._norm(dash.EOA): False,
    }
    txs = [
        {
            "from": {"hash": "0x" + "aa" * 20},
            "to": {"hash": dash.EOA},
            "value": str(10**16),
            "status": "ok",
        },
        {
            "from": {"hash": dash.EOA},
            "to": {"hash": "0x" + "bb" * 20},
            "value": str(10**15),
            "status": "ok",
        },
        {
            "from": {"hash": dash.EOA},
            "to": {"hash": dash.SWAPPER},
            "value": str(10**18),
            "status": "ok",
        },
        {
            "from": {"hash": "0x" + "cc" * 20},
            "to": {"hash": dash.EOA},
            "value": str(10**18),
            "status": "error",
        },
    ]
    fund = dash.funding_from_pages(usdg, [], txs, True, known)
    assert fund["ok"] is True
    assert fund["usdg"] == 129_562_641
    assert fund["eth"] == 9 * 10**15
    no_eth = dash.funding_from_pages(usdg, [], [], True, known)
    assert no_eth["ok"] is True
    assert no_eth["eth"] == 0
    missed = dash.funding_from_pages([], [], [], True, known)
    assert missed["ok"] is False
    truncated = dash.funding_from_pages(usdg, [], txs, False, known)
    assert truncated["ok"] is False
    unknown = dash.funding_from_pages(usdg, [], txs, True, {dash._norm(pool): True})
    assert unknown["ok"] is False


def test_cash_pnl_is_portfolio_minus_deposits():
    rates = {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}
    out = dash.cash_vs_funded(
        {"portfolio_usd": 148.34, "usdg_usd": 148.34, "weth_usd": 0.0},
        {"ok": True, "usdg": 100_000_000, "weth": 0, "eth": 0},
        rates,
    )
    assert out["pnl_kind"] == "cash"
    assert abs(out["pnl_total"] - 48.34) < 1e-9
    assert abs(out["usdg_pnl"] - 48.34) < 1e-9
    assert abs(out["funded_usd"] - 100.0) < 1e-9
    unset = dash.cash_vs_funded(
        {"portfolio_usd": 148.34, "usdg_usd": 148.34},
        {"ok": False, "usdg": 0, "weth": 0, "eth": 0},
        rates,
    )
    assert unset["pnl_total"] is None
    assert unset["pnl_kind"] == "unset"
    swept = dash.cash_vs_funded(
        {"portfolio_usd": 0.0, "usdg_usd": 0.0, "weth_usd": 0.0},
        {"ok": True, "usdg": -50_000_000, "weth": 0, "eth": 0},
        rates,
    )
    assert abs(swept["pnl_total"] - 50.0) < 1e-9
    gas_topup = dash.cash_vs_funded(
        {
            "portfolio_usd": 171.28,
            "usdg_usd": 148.34,
            "weth_usd": 0.0,
            "eoa_usd": 22.94,
        },
        {"ok": True, "usdg": 100_000_000, "weth": 0, "eth": 10**16},
        rates,
    )
    assert abs(gas_topup["pnl_total"] - 48.34) < 1e-9
    assert gas_topup["funded_eth"] == 0
    leftover_weth = dash.cash_vs_funded(
        {"usdg_usd": 100.0, "weth_usd": 4.0, "portfolio_usd": 130.0},
        {"ok": True, "usdg": 100_000_000, "weth": -13 * 10**15, "eth": 0},
        rates,
    )
    assert abs(leftover_weth["pnl_total"] - 4.0) < 1e-9
    assert leftover_weth["funded_weth"] == -13 * 10**15


def test_tape_tail_occupancy_by_leader():
    t = dash.TapeTail()
    t.ingest({"decision": "WouldFire", "leader": "0x" + "aa" * 20})
    t.ingest({"decision": "Skip(NoWallet)", "leader": "0x" + "AA" * 20})
    t.ingest({"decision": "Skip(InFlight)", "leader": "0x" + "bb" * 20})
    t.ingest({"decision": "Skip(AlreadyHeld)", "leader": "0x" + "aa" * 20})
    occ = t.view()["occupancy"]
    aa = ("0x" + "aa" * 20).lower()
    bb = ("0x" + "bb" * 20).lower()
    assert occ[aa]["would_fire"] == 1
    assert occ[aa]["no_wallet"] == 1
    assert occ[aa]["in_flight"] == 0
    assert occ[bb]["in_flight"] == 1
    assert occ[bb]["would_fire"] == 0


def test_decorate_roster_copies_occupancy():
    occ = {
        ("0x" + "aa" * 20): {"would_fire": 3, "no_wallet": 1, "in_flight": 0},
    }
    rows = dash.decorate_roster(
        [{"address": "0x" + "AA" * 20, "exit_mode": "mirror_or_timer", "reentries": False}],
        occupancy=occ,
    )
    assert rows[0]["would_fire"] == 3
    assert rows[0]["no_wallet"] == 1
    assert rows[0]["in_flight"] == 0


def test_leaders_table_has_occupancy_columns():
    src = Path(__file__).with_name("dash.py").read_text()
    assert "<th>WF</th>" in src
    assert "<th>NoWallet</th>" in src
    assert "<th>InFlight</th>" in src
    assert "r.would_fire" in src
    assert "r.no_wallet" in src
    assert "r.in_flight" in src


def test_enrich_orphan_shows_buy_not_in_total():
    token = "0x82effee58389561a3b9e93ccbaf1129d32ba35fa"
    buy_h = "0x" + "11" * 32
    rounds = [
        {
            "leader": "0x2a16e2aaa49774d4446b1b5732872cf932396b00",
            "token": token,
            "buy_hashes": [buy_h],
            "sell_hashes": [],
            "open": False,
            "state": "orphaned",
            "venue": "e492",
            "entry_delta": None,
        }
    ]
    real_tx = dash.tx_summary
    real_meta = dash.token_meta
    real_rates = dash.usd_rates
    dash.token_meta = lambda addr, network=True: {"symbol": "X", "name": "X", "decimals": 18}
    dash.usd_rates = lambda: {"usdg": 1.0, "eth": 2000.0, "weth": 2000.0}

    def legs(h, budget=None):
        return {
            "usdg_out": 20_000_000,
            "usdg_in": 0,
            "weth_out": 0,
            "weth_in": 0,
            "fee_wei": 10**15,
            "ts": int(time.time()),
            "status": 1,
        }

    dash.tx_summary = legs
    try:
        out = dash.enrich_rounds(rounds)
        assert out["pnl_total"] == 0
        assert out["pnl_orphaned"] == 1
        assert out["pnl_closed"] == 0
        assert abs(out["trades"][0]["buy_usd"] - 20.0) < 1e-9
        assert out["trades"][0]["buy_fmt"] == "20"
        assert out["trades"][0]["pnl_usd"] is None
        assert out["trades"][0]["state"] == "orphaned"
    finally:
        dash.tx_summary = real_tx
        dash.token_meta = real_meta
        dash.usd_rates = real_rates


if __name__ == "__main__":
    test_dash_never_uses_exec_rpc()
    test_interesting_includes_gas_and_ghost()
    test_blockscout_key_allowlist_skips_rpc(Path(tempfile.mkdtemp()))
    test_pick_token_bal_blockscout_shape()
    test_transfers_to_summary_buy_and_sell()
    test_token_meta_resolves_blockscout_name()
    with tempfile.TemporaryDirectory() as d:
        test_cache_load_drops_hex_stubs(Path(d))
    test_transfers_ingest_token_name()
    test_fmt_and_parse()
    test_pnl_pct_next_to_amount()
    test_usd_marks_wrap_gas_and_usdg()
    test_mark_portfolio_usd()
    test_human_usdg_half_is_raw_500000()
    test_human_usdg_20_is_raw_20000000()
    test_match_caps_from_human_200_at_4k_eth()
    test_match_caps_from_human_refuses_missing_eth_px()
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_match_on_writes_caps(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_match_off_keeps_last_caps(Path(d))
    test_cached_usd_rates_none_without_eth()
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_match_on_uses_cached_eth(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_match_on_no_cached_eth_writes_usdg(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_live_balances_sidecar_no_blockscout(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_desk_payload_fetching_is_local_only(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_desk_payload_attaches_published_ready(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_desk_payload_failed_clears_numbers(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_desk_payload_off_is_local_only(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_desk_payload_skips_book(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_ingest_skips_uncapped_events_when_pnl_off(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_ingest_keeps_events_when_pnl_on(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_run_pnl_pass_ready_and_failed(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_poll_stops_at_chunk_and_sets_caught_up(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_poll_holds_split_json_line(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_poll_missing_tape_is_caught_up(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_request_payloads_do_not_poll(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_tape_payload_prefix_after_partial_poll(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_run_pnl_pass_does_not_poll(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_pnl_loop_waits_until_caught_up(Path(d))
    test_source_starts_ingest_worker()
    test_decorate_roster_shows_human_usdg()
    test_pair_rounds_buy_then_sell()
    with tempfile.TemporaryDirectory() as d:
        test_write_control_does_not_touch_state(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_pause_write_keeps_patched_copy(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_write_patched_copy_keeps_paused(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_snapshot_exposes_patched_copy(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_open_book_skips_blank_and_empty_book(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_validate_leader_and_remove(Path(d))
    test_validate_leader_stores_name()
    test_validate_leader_rejects_long_name()
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_renames_and_clears(Path(d))
    test_leaders_name_ui()
    with tempfile.TemporaryDirectory() as d:
        test_validate_leader_max_adds_one(Path(d))
    test_validate_leader_max_adds_zero()
    with tempfile.TemporaryDirectory() as d:
        test_validate_leader_empty_max_adds_clears(Path(d))
    test_validate_leader_rejects_bad_max_adds()
    test_dash_html_has_max_adds_field()
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_sets_max_adds_one_row_only(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_empty_max_adds_clears(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_max_adds_zero(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_rejects_bad_max_adds(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_omits_max_adds_leaves_existing(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_validate_leader_mirror_or_timer_defaults_hold_900(Path(d))
    test_validate_leader_mirror_or_timer_keeps_explicit_hold()
    test_validate_leader_lane_a_arms()
    test_validate_leader_rejects_tp_bps_on_packed()
    test_validate_leader_rejects_sell_after_on_timer()
    test_validate_leader_packed_omits_absent_sell_after()
    test_validate_leader_packed_sell_after_blocks()
    test_dash_html_has_lane_knobs()
    test_validate_leader_proportion_tps()
    test_validate_leader_rejects_tps_on_timer()
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_sets_and_clears_tps(Path(d))
    test_validate_leader_timer_omitted_hold_has_no_hold_key()
    test_validate_leader_rejects_unknown_mode()
    with tempfile.TemporaryDirectory() as d:
        test_upsert_timer_drops_stale_hold_from_mirror_or_timer(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_validate_leader_accepts_packed(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_patch_leader_changes_mode_keeps_size(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_one_row_only(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_without_address_still_400(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_apply_all_armed_and_disarmed(Path(d))
    test_apply_all_ui()
    with tempfile.TemporaryDirectory() as d:
        test_fills_payload_missing_file_is_empty(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_fills_payload_newest_first_dedup_our_hash(Path(d))
    test_fills_ui()
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_min_eth_no_rates(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_empty_min_eth_is_zero(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_add_without_min_preserves_existing_min(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_disarm_preserves_min_leader_wei(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_match_on_cap_eth_no_rates(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_empty_cap_eth_keeps_weth(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_save_sizes_match_off_cap_eth_still_writes(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_disarm_preserves_eth_cap(Path(d))
    test_decorate_roster_cap_eth_fmt()
    with tempfile.TemporaryDirectory() as d:
        test_disarm_stashes_and_arm_restores(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_arm_without_saved_sizes_raises(Path(d))
    test_decorate_roster_marks_armed_and_size_fmt()
    test_leaders_enable_disable_ui()
    test_leaders_armed_only_ui()
    test_tape_subtabs_ui()
    test_tape_ui_renders_patched_skip_and_ours()
    with tempfile.TemporaryDirectory() as d:
        test_tape_payload_carries_patched_skip_and_ours(Path(d))
    test_roster_tape_rows_filters_leaders()
    with tempfile.TemporaryDirectory() as d:
        test_tape_payload_splits_roster_and_full(Path(d))
    test_receipt_logs_sum_swapper_legs()
    test_bs_404_does_not_backoff()
    with tempfile.TemporaryDirectory() as d:
        test_cache_load_drops_empty_tx_stubs(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_tx_summary_uses_receipt_not_blockscout(Path(d))
    test_tx_summary_does_not_cache_null_receipt()
    test_blockscout_misses_are_rate_limited()
    with tempfile.TemporaryDirectory() as d:
        test_balances_ttl_skips_blockscout(Path(d))
    with tempfile.TemporaryDirectory() as d:
        test_sidecar_balances_skip_blockscout(Path(d))
    test_enrich_omits_unindexed_and_subtracts_gas()
    test_funding_identity_nets_eoa_desk_and_skips_internal_eth()
    test_cash_pnl_is_portfolio_minus_deposits()
    test_tape_tail_occupancy_by_leader()
    test_decorate_roster_copies_occupancy()
    test_leaders_table_has_occupancy_columns()
    test_enrich_orphan_shows_buy_not_in_total()
    print("ok")
