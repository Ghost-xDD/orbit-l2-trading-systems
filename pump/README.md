# dormant-pump

Low-latency copy of Instant/Pons **dormant-pump** fat buys on Robinhood Chain.

Independent of `radar-core` and Instant `sniper/`. Do **not** add these leaders to sniper senders.

```bash
cd pump
cp .env.example .env
# HOT_WALLET_KEY, ALCHEMY_RPC or PUBLIC_RPC, SEQUENCER_FEED_WS
# SEQUENCER_RPC defaults to https://sequencer.mainnet.chain.robinhood.com (send only)
cargo run --bin dormant-pump
```

Dashboard: `http://127.0.0.1:8081`

## Exit modes

Each leader has a **mode** (dashboard dropdown). Named modes overwrite that leader’s exit profile. Open positions keep the profile snapshotted at entry.

| Mode | Use | TP1 | Max hold | Extra |
|---|---|---|---|---|
| `scalp` | short fuse / callback | 70% @ +18% | 2m | 90s flatten if no TP1 |
| `hybrid` | default / C75F9 | 70% @ +18% | 4m | 90s flatten if no TP1 |
| `trim` | grind ladder | 40/20/15 @ +15/+25/+40 | 10m | — |
| `runner` | conviction | 30% @ +19% then 25% @ +73% | 30m | — |
| `pulse` | industrial V3 (`2b9d16` / `f4d15` / `f1d247` class) | 70% @ +18% | 8m | **12s dead-open** if peak still < +3% |
| `bank` | lock cost (2b / f4 class) | 70% @ +18% | 8m | **26s quiet** (no TP/trail); 90s flatten if no TP1 |
| `ride` | portion swarm (C75 / f1 class) | 25/25/25 @ +18/+40/+80 | 8m | **26s quiet**; **no 90s flatten** (8m / −35% / trail) |

New watches default to `hybrid`. Do **not** put `pulse` on C75F9. Do not bump size from this mode. Manual flat always works.

Suggested after ship (manual, do not auto-flip from this README): C75F9 + f1d247 → `ride`; 2b9d16 + f4d15 → `bank`. New watches stay `hybrid`. Do not put these on callback. Do not bump size from this mode. Manual flat always works. The 8m clock is a stump backstop — trail 25% off peak can sell the remainder earlier.

Boot is **disarmed**. Paste a leader and **Watch & arm** to go live. Default size 0.005 ETH.

Header **Leftover-follow** / **Instant callback** mute that whole rail (no copy, no auto-arm / fetch). Open bags still exit. **Auto-arm** only arms when that rail is on. Both rails default on.

## Operator

Pool: `HOT_WALLET_KEYS` comma-separated overrides `HOT_WALLET_KEY`. Never reuse a key that Instant sniper is signing.

Auto-rebalance tops a **seeded** wallet that falls below one copy (`buy + 0.001`) up to two copies. A new key stays at 0 until you Sweep it past the trigger once. Kill stops auto-sweeps.

After leftover-follow cutover, paste/arm if missing:
- `0xF4d15778275aDC34a16890c08e6ae5D21d8ecf8d` swarm V3, hybrid
- `0xC75F9De181e6cB4bd89aA657f28141364309d013` sleeper V3, scalp
  (not `0xc75fd95b…ddf0` — different, dead address)

Do not treasury `a230`. Do not copy `737bf3` / 0.50 pack. `ecb429` is spray skip.

Act II desk, August 2026. The binary and the exit modes live in this crate.
