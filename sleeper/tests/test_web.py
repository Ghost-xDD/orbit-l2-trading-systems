"""Dashboard HTTP: status, mutations, Host/Origin, prod docs off."""

from __future__ import annotations

from pathlib import Path

from fastapi.testclient import TestClient

from state import SetLeader, SetMaster, StateOwner, UpsertCandidate
from web import DumpCommand, Settings, create_app

TOKEN = "test-control-token"
LEADER = "0x00fd13758751bc179794e47a97d7237e3c64b6a9"
DEST = "0xae60166000000000000000000000000000000001"
HASH_A = "0x" + "aa" * 32


def _settings(**kwargs) -> Settings:
    values = {"control_token": TOKEN, "env": "dev"}
    values.update(kwargs)
    return Settings(**values)


def _app(
    tmp_path: Path,
    *,
    state: StateOwner | None = None,
    settings: Settings | None = None,
    detector=None,
    dump_log: list | None = None,
    feed_health=None,
    clock_offset_ms: float = 0.0,
    detect_source: str | None = None,
    get_live=None,
    set_live=None,
    wallet=None,
):
    owner = state or StateOwner(path=tmp_path / "state.json")
    sink: list = dump_log if dump_log is not None else []
    app = create_app(
        state=owner,
        settings=settings or _settings(),
        detector=detector,
        dump_log=sink,
        feed_health=feed_health,
        clock_offset_ms=clock_offset_ms,
        detect_source=detect_source,
        get_live=get_live,
        set_live=set_live,
        wallet=wallet,
    )
    client = TestClient(app, base_url="http://127.0.0.1:8788")
    return client, owner, sink


def _auth(**extra) -> dict[str, str]:
    headers = {"X-Sleeper-Token": TOKEN}
    headers.update(extra)
    return headers


def test_settings_live_defaults_off_and_bind_localhost():
    settings = Settings(control_token=TOKEN)
    assert settings.live is False
    assert settings.bind_host == "127.0.0.1"
    assert settings.bind_port == 8788
    assert settings.exec_rpc == ""
    assert Settings.model_config.get("env_prefix") == "SLEEPER_"
    env_file = Settings.model_config.get("env_file")
    assert env_file in (None, "", ())
    assert "/opt/radar/.env" not in str(env_file or "")


def test_settings_do_not_load_radar_dotenv():
    web_src = Path(__file__).resolve().parents[1] / "web.py"
    app_src = Path(__file__).resolve().parents[1] / "app.py"
    for path in (web_src, app_src):
        text = path.read_text(encoding="utf-8")
        assert "/opt/radar/.env" not in text
        assert "SLEEPER_PRIVATE_KEY" not in text


def test_status_fresh_boot_effective_paused_when_requested_was_armed(tmp_path: Path):
    path = tmp_path / "state.json"
    owner = StateOwner(path=path)
    owner.submit(SetMaster("armed"))
    owner.submit(SetLeader(LEADER))
    owner.drain()
    reloaded = StateOwner(path=path)
    client, _, _ = _app(tmp_path, state=reloaded)

    body = client.get("/api/status").json()
    assert body["leader"] == LEADER
    assert body["requested_master"] == "armed"
    assert body["effective_master"] == "paused"


def test_status_includes_knobs_feed_health_clock_offset_detect_source(tmp_path: Path):
    client, _, _ = _app(
        tmp_path,
        feed_health={
            "relay": "down",
            "last_sequence_age_s": None,
            "fallback": "idle",
            "sequence": None,
            "watermark": None,
            "last_l2_ts": None,
            "feed_lag_ms": None,
        },
        clock_offset_ms=4.5,
        detect_source="feed",
    )
    body = client.get("/api/status").json()
    knobs = body["knobs"]
    assert knobs["buy_size_eth"] == 0.02
    assert knobs["slippage_pct"] == 20
    assert knobs["max_snipe_tax_bps"] == 700
    assert knobs["max_total_haircut_bps"] == 900
    assert knobs["boundary_guard_ms"] == 25
    assert knobs["entry_deadline_ms"] == 250
    assert knobs["backfill_hours"] == 6
    assert knobs["candidates_page_size"] == 25
    assert knobs["exit"]["mode"] == "hold_secs"
    assert knobs["exit"]["hold_secs"] == 4
    assert body["feed"]["relay"] == "down"
    assert body["feed"]["fallback"] == "idle"
    assert "last_sequence_age_s" in body["feed"]
    assert "sequence" in body["feed"]
    assert "feed_lag_ms" in body["feed"]
    assert body["clock_offset_ms"] == 4.5
    assert body["detect_source"] == "feed"
    assert body["live"] is False
    assert body["send_mode"] == "SHADOW"
    assert body["wallet"]["eoa"] is None
    assert body["wallet"]["balance_eth"] is None


def test_status_wallet_exposes_eoa_balance_and_usd(tmp_path: Path):
    wallet = {
        "eoa": DEST,
        "balance_eth": 0.5,
        "eth_usd": 2000.0,
        "balance_usd": 1000.0,
    }
    client, _, _ = _app(tmp_path, wallet=wallet)
    body = client.get("/api/status").json()
    assert body["wallet"] == wallet
    html = client.get("/").text
    assert 'id="eoa"' in html
    assert 'id="copy-eoa"' in html
    assert "navigator.clipboard" in html
    assert 'id="bal_eth"' in html
    assert 'id="bal_usd"' in html


def test_status_send_mode_live_when_settings_live(tmp_path: Path):
    client, _, _ = _app(tmp_path, settings=_settings(live=True))
    body = client.get("/api/status").json()
    assert body["live"] is True
    assert body["send_mode"] == "LIVE"


def test_set_send_mode_toggles_without_env(tmp_path: Path):
    holder = {"live": False}

    client, _, _ = _app(
        tmp_path,
        get_live=lambda: holder["live"],
        set_live=lambda value: holder.update(live=value),
    )
    assert client.get("/api/status").json()["send_mode"] == "SHADOW"
    ok = client.post("/api/send_mode", json={"mode": "LIVE"}, headers=_auth())
    assert ok.status_code == 200
    assert ok.json()["send_mode"] == "LIVE"
    assert holder["live"] is True
    assert client.get("/api/status").json()["send_mode"] == "LIVE"
    client.post("/api/send_mode", json={"mode": "SHADOW"}, headers=_auth())
    assert holder["live"] is False
    assert client.get("/api/status").json()["send_mode"] == "SHADOW"


def test_set_send_mode_rejects_bad_value(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    response = client.post("/api/send_mode", json={"mode": "maybe"}, headers=_auth())
    assert response.status_code == 400
    assert client.get("/api/status").json()["send_mode"] == "SHADOW"


def test_candidates_lists_rows(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.submit(
        UpsertCandidate(
            addr=DEST,
            leader=LEADER,
            arm_eth=0.09,
            lifecycle="armed",
            armed=True,
        )
    )
    owner.drain()
    client, _, _ = _app(tmp_path, state=owner)
    rows = client.get("/api/candidates").json()
    assert isinstance(rows, list)
    assert len(rows) == 1
    assert rows[0]["addr"].lower() == DEST.lower()
    assert rows[0]["armed"] is True
    assert rows[0]["lifecycle"] == "armed"
    assert rows[0]["arm_eth"] == 0.09


def test_tape_lists_entries(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.record_skip(HASH_A, "skipped:paused")
    client, _, _ = _app(tmp_path, state=owner)
    tape = client.get("/api/tape").json()
    assert tape[0]["leader_tx_hash"] == HASH_A
    assert tape[0]["reason"] == "skipped:paused"


def test_position_none_when_flat(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    body = client.get("/api/position").json()
    assert body["position"] is None


def test_position_returns_open(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.claim_attempt(HASH_A)
    owner.confirm_fill(
        leader_tx_hash=HASH_A,
        token="0x" + "aa" * 20,
        curve="0x" + "bb" * 20,
        hold_deadline_unix=1_700_000_004.0,
        entry_tx_hash="0x" + "cc" * 32,
    )
    client, _, _ = _app(tmp_path, state=owner)
    pos = client.get("/api/position").json()["position"]
    assert pos["leader_tx_hash"] == HASH_A
    assert pos["token"].lower() == ("0x" + "aa" * 20)
    assert pos["curve"].lower() == ("0x" + "bb" * 20)
    assert pos["exit"]["mode"] == "hold_secs"


def test_position_endpoint_exposes_the_pending_entry(tmp_path: Path):
    from state import EntryPlan

    client, owner, _ = _app(tmp_path)
    owner.claim_attempt(
        "0x" + "aa" * 32,
        raw_tx=b"\x01",
        nonce=0,
        plan=EntryPlan(
            entry_tx_hash="0x" + "ee" * 32,
            hold_deadline_unix=1_700_000_005.0,
            curve="0xAAaAaAAAaAAaAaAaAaAAAAAAAAaaaAaaAAAaAAaA",
        ),
    )

    body = client.get("/api/position").json()

    assert body["position"] is None
    assert body["pending"]["leader_tx_hash"] == "0x" + "aa" * 32
    assert body["pending"]["entry_tx_hash"] == "0x" + "ee" * 32
    assert body["pending"]["unresolvable"] is False


def test_pending_without_a_plan_is_unresolvable(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    owner.claim_attempt("0x" + "aa" * 32, raw_tx=b"\x01", nonce=0)

    body = client.get("/api/position").json()

    assert body["pending"]["unresolvable"] is True


def test_manual_position_past_its_deadline_is_stale(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    owner.confirm_fill(
        leader_tx_hash="0x" + "aa" * 32,
        token="0x1234567890123456789012345678901234567890",
        curve="0xAAaAaAAAaAAaAaAaAaAAAAAAAAaaaAaaAAAaAAaA",
        hold_deadline_unix=1.0,
        entry_tx_hash="0x" + "ee" * 32,
        mode="manual",
    )

    body = client.get("/api/position").json()

    assert body["position"]["stale"] is True


def test_pending_clear_unblocks_entries(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    owner.claim_attempt("0x" + "aa" * 32, raw_tx=b"\x01", nonce=0)

    response = client.post("/api/pending/clear", headers=_auth())

    assert response.status_code == 200
    assert owner.snapshot().pending_entry is None
    assert owner.claim_attempt("0x" + "bb" * 32, raw_tx=b"\x01").send_permitted is True


def test_mutation_requires_token(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    response = client.post("/api/master", json={"requested": "armed"})
    assert response.status_code == 401
    assert client.get("/api/status").json()["effective_master"] == "paused"


def test_mutation_rejects_wrong_token(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    response = client.post(
        "/api/master",
        json={"requested": "armed"},
        headers={"X-Sleeper-Token": "nope"},
    )
    assert response.status_code == 401


def test_mutation_rejects_bad_origin(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    response = client.post(
        "/api/master",
        json={"requested": "armed"},
        headers=_auth(Origin="http://evil.example"),
    )
    assert response.status_code == 403
    assert owner.snapshot().effective_master == "paused"


def test_mutation_rejects_non_local_host(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    response = client.post(
        "/api/master",
        json={"requested": "armed"},
        headers=_auth(Host="evil.example"),
    )
    assert response.status_code in (400, 403)


def test_set_leader(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    response = client.post("/api/leader", json={"address": LEADER}, headers=_auth())
    assert response.status_code == 200
    assert owner.snapshot().leader == LEADER
    assert client.get("/api/status").json()["leader"] == LEADER


def test_set_leader_uses_detector_when_wired(tmp_path: Path):
    calls: list[str] = []

    class FakeDetector:
        def set_leader(self, address: str, *, scan: bool = True) -> None:
            calls.append((address, scan))

    client, _, _ = _app(tmp_path, detector=FakeDetector())
    response = client.post("/api/leader", json={"address": LEADER}, headers=_auth())
    assert response.status_code == 200
    assert calls == [(LEADER, False)]


def test_set_knobs(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    payload = {
        "buy_size_eth": 0.03,
        "slippage_pct": 15,
        "max_snipe_tax_bps": 500,
        "max_total_haircut_bps": 800,
        "boundary_guard_ms": 30,
        "entry_deadline_ms": 200,
        "backfill_hours": 2,
        "candidates_page_size": 10,
        "exit": {"mode": "manual", "hold_secs": 4},
    }
    response = client.post("/api/knobs", json=payload, headers=_auth())
    assert response.status_code == 200
    knobs = owner.snapshot().knobs
    assert knobs.buy_size_eth == 0.03
    assert knobs.slippage_pct == 15
    assert knobs.max_snipe_tax_bps == 500
    assert knobs.max_total_haircut_bps == 800
    assert knobs.boundary_guard_ms == 30
    assert knobs.entry_deadline_ms == 200
    assert knobs.backfill_hours == 2
    assert knobs.candidates_page_size == 10
    assert knobs.exit.mode == "manual"


def test_set_knobs_clamps_backfill_hours(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    client.post("/api/knobs", json={"backfill_hours": 99}, headers=_auth())
    assert owner.snapshot().knobs.backfill_hours == 24
    client.post("/api/knobs", json={"backfill_hours": 0}, headers=_auth())
    assert owner.snapshot().knobs.backfill_hours == 1


def test_arm_then_pause_master(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    armed = client.post("/api/master", json={"requested": "armed"}, headers=_auth())
    assert armed.status_code == 200
    snap = owner.snapshot()
    assert snap.requested_master == "armed"
    assert snap.effective_master == "armed"

    paused = client.post("/api/master", json={"requested": "paused"}, headers=_auth())
    assert paused.status_code == 200
    snap = owner.snapshot()
    assert snap.requested_master == "paused"
    assert snap.effective_master == "paused"


def test_disarm_candidate(tmp_path: Path):
    owner = StateOwner(path=tmp_path / "state.json")
    owner.submit(
        UpsertCandidate(addr=DEST, leader=LEADER, lifecycle="armed", armed=True)
    )
    owner.drain()
    client, owner, _ = _app(tmp_path, state=owner)
    response = client.post(f"/api/candidates/{DEST}/disarm", headers=_auth())
    assert response.status_code == 200
    row = owner.snapshot().candidates[DEST.lower()]
    assert row["lifecycle"] == "disarmed"
    assert row["armed"] is False


def test_dump_records_command(tmp_path: Path):
    sink: list = []
    client, _, sink = _app(tmp_path, dump_log=sink)
    response = client.post("/api/dump", json={}, headers=_auth())
    assert response.status_code == 200
    assert sink == [DumpCommand()]


def test_prod_disables_openapi(tmp_path: Path):
    client, _, _ = _app(tmp_path, settings=_settings(env="prod"))
    assert client.get("/docs").status_code == 404
    assert client.get("/redoc").status_code == 404
    assert client.get("/openapi.json").status_code == 404


def test_control_token_uses_hmac_compare_digest():
    web_src = Path(__file__).resolve().parents[1] / "web.py"
    text = web_src.read_text(encoding="utf-8")
    assert "hmac.compare_digest" in text


def test_index_poll_skips_focused_and_binds_master_to_requested(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    html = client.get("/").text
    assert "function refresh" in html
    assert "document.activeElement" in html
    assert "requested_master" in html
    assert 'id="master"' in html
    # Master <select> follows requested; pills may still show effective.
    assert html.count("requested_master") >= 1
    assert '$("master").value = status.effective_master' not in html
    assert "effective_master" in html
    for field_id in (
        "leader",
        "master",
        "buy_size",
        "slippage",
        "max_snipe",
        "max_haircut",
        "boundary",
        "deadline",
        "exit_mode",
        "hold_secs",
        "cand_page_size",
        "cand-prev",
        "cand-next",
        "send_select",
        "set-send",
    ):
        assert f'id="{field_id}"' in html


def test_index_has_operator_sections(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    response = client.get("/")
    assert response.status_code == 200
    html = response.text
    assert 'id="leader"' in html
    assert 'id="master"' in html
    assert 'id="candidates"' in html
    assert 'id="tape"' in html
    assert 'id="position"' in html
    assert 'id="pending_row"' in html
    assert 'id="pending_entry"' in html
    assert 'id="pending_clear"' in html
    assert "Abandons bot-side tracking. Sells nothing." in html
    assert "/api/pending/clear" in html
    assert 'id="dump"' in html
    assert "buy_size" in html or "Buy size" in html
    assert "/api/status" in html
    assert "feed-seq" in html
    assert "feed-age" in html
    assert "feed-fallback" in html
    assert "feed-lag" in html
    assert "renderCands" in html
    assert "cand_page_size" in html
    assert 'id="send_mode"' in html
    assert 'id="send_select"' in html
    assert 'id="set-send"' in html
    assert "/api/send_mode" in html
    assert "SLEEPER_LIVE" in html
    assert 'id="copy-eoa"' in html
    assert 'id="eoa"' in html
    assert "sleeper_admin_token" in html
    assert "localStorage.setItem" in html
    assert "loadToken" in html


def test_index_has_backfill_hours_input(tmp_path: Path):
    client, _, _ = _app(tmp_path)
    html = client.get("/").text
    assert 'id="backfill_hours"' in html
    assert "backfill_hours:" in html


def test_candidates_page_size_clamps_on_save(tmp_path: Path):
    client, owner, _ = _app(tmp_path)
    client.post("/api/knobs", json={"candidates_page_size": 0}, headers=_auth())
    assert owner.snapshot().knobs.candidates_page_size == 1
    client.post("/api/knobs", json={"candidates_page_size": 999}, headers=_auth())
    assert owner.snapshot().knobs.candidates_page_size == 200


def test_old_state_without_page_size_defaults_to_25(tmp_path: Path):
    path = tmp_path / "state.json"
    path.write_text('{"knobs": {"buy_size_eth": 0.02}}', encoding="utf-8")
    owner = StateOwner(path=path)
    assert owner.snapshot().knobs.candidates_page_size == 25
