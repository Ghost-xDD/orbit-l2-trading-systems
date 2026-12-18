# pons-grad

Pons v2 graduation sniper: buys native-ETH `createGraduatedPool` seeds after exec `slot0` shows the hook-keyed Uni v4 pool is live, then exits with `metronome`.

Independent sibling package. Does not depend on `radar-core`, `instant-sniper`, `dormant-pump`, `dafc-hopper`, or `desk-hopper`.

## Before starting this image

1. **Disable `dormant-pump` on AWS** — both share leftover `ALCHEMY_EXEC` / `SECOND_ALCHEMY_KEY`. Do not run both images.
2. Reuse leftover `ALCHEMY_EXEC` (alias `SECOND_ALCHEMY_KEY`). Do not use `ALCHEMY_RPC` for detect, `slot0`, simulate, or send.
3. Use this box's **own `HOT_WALLET_KEYS`**. Never share a nonce with sniper / dafc / desk.
4. Do **not** start `dafc-hopper` or `instant-sniper`.
5. Do **not** start `dormant-pump` again while this box is live.

Boot stays **disarmed**. Arm from the dashboard when ready. Kill blocks new buys; open positions still tick.

## Run

```bash
cd pons-grad
cp .env.example .env
# Set SEQUENCER_FEED_WS, ALCHEMY_EXEC (or SECOND_ALCHEMY_KEY), PUBLIC_RPC,
# SEQUENCER_RPC, HOT_WALLET_KEYS, SWAPPER_V4 or SWAPPER_V4S (same length, same
# order), DATABASE_URL
cargo run --bin pons-grad
```

Dashboard: `http://127.0.0.1:8084` (`SERVER_BIND`, default `127.0.0.1:8084`).

Missing `HOT_WALLET_KEYS` still serves the dashboard; buys stay disabled (no panic, keys never logged).

Each grad swapper address is exclusive to this process. Live deploys use `N=1` until more exclusive swappers exist. Never reuse Instant's swapper.

Hooked Pons v2 sells book the token amount that left the swapper. Native ETH on the swapper is proceeds when it increases; a status-1 sell with no native increase still fills (`eth = 0`) and recovers the nonce. Instant-style “native delta must be > 0” is wrong on `V2MemeHook` pools.

Never log RPC URLs, keys, or `HOT_WALLET_KEYS`.

Act II graduation desk, August 2026. The binary lives in this crate.
