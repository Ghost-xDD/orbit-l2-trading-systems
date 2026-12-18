# Flatten nonce deadlock (2026-08-14)

Live Instant leftovers can freeze the hot-wallet nonce so Flatten never resends. This is still in the code. The 2026-08-14 unstick was an operator sell with exact `balanceOf`, not a hopper fix.

## Symptom

- Two (or more) Instant positions stuck on **Flattening**
- `/health` `wallet_pool[0].nonce` ahead of the chain confirmed nonce
- Logs loop:

```
sell outcome ambiguous; persisted pending exit for reconciliation
  error=PostBroadcast { message: "broadcast failed; nonce_stuck at N until pending count proves acceptance: ... execution reverted, data: \"0xf4d678b8\"", tx_hash: None }

pending exit has no transaction hash; nonce_stuck blocks resubmission

sell blocked before this position attempted a broadcast
  BlockedByStuckNonce { message: "nonce_stuck at N; pending exit must reconcile before another strategy send", tx_hash: None }
```

`0xf4d678b8` is PoolManager `InsufficientBalance()`. Kill is **not** required for this freeze. Dashboard Flatten sets `bypass_kill`; the ghost nonce is what blocks `reserve()`.

Restart **without** clearing `pending_exit_*` reloads the stuck nonce via `restore_pending_exit_nonce` in `src/main.rs` and deadlocks again.

## What actually happened

Positions 4 and 5 (`0x4d67…d053`, `0xbc5d…4e08`) each sold a ~30% trail, then Flatten tried to dump the remainder.

`eth_to_wei(remaining_tokens)` in `src/position/manager.rs` does `(f64 * 1e18).round()`. After the trail, that rounded **above** the swapper's ERC-20 balance:

| | wei |
|---|---|
| requested (`f64` round-up) | `193671799638805798977536` |
| `balanceOf(swapper)` | `193671799638805782474092` |

`RadarSwapperV4.execute` never got a tx hash. The node rejected the raw tx in simulation. Chain pending nonce did **not** advance. The hopper still called `NonceManager::mark_stuck(N, None, true)` in `src/exec/v4.rs`.

`reconcile_pending_exit` treats a missing `pending_exit_tx_hash` as `Waiting` forever (`src/position/manager.rs`). It never `Retry { nonce_consumed: false }`.

## Why it will happen again

Any full flat (manual, `tp1_timeout`, fade, max-hold) that converts leftover `remaining_tokens: f64` to wei can overshoot `balanceOf` by a few wei. The same path then freezes the nonce. Partial trail + flatten is the easy repro.

A delay / hopper-hold dashboard knob does **not** fix this.

## Operator unstick (until the code lands)

1. Confirm chain next nonce vs `/health` nonce, and that the last flatten has **no** Blockscout tx.
2. `docker stop dafc-hopper`.
3. If sqlite `positions.pending_exit_nonce` is set and `pending_exit_tx_hash` is NULL, that row is the ghost. Clear all `pending_exit_*` on open rows (leave `manual_flat_requested` if you still want Flatten after restart).
4. Sell **exact** `token.balanceOf(SWAPPER_V4)` via `execute`, `minAmountOut = 1`. Do not send `eth_to_wei(remaining_tokens)`.
5. Persist **fill records** before restart. Closing the row without `fills` makes today-strip sells/PnL lie. For each operator sell:
   - `INSERT INTO fills (position_id, side, tokens, eth, reason, tx_hash, at, day_utc)` with `side='sell'`, `reason='manual'`, tokens = wei/1e18, eth = native credited to the swapper, `tx_hash` unique.
   - `realized_pnl_eth_delta = eth - tokens * entry_price`. Add that to `positions.realized_pnl_eth` and to `day_stats` (`realized_pnl_eth`, `sells`, `wins`/`losses`).
   - Skip the insert if `fills.tx_hash` already exists (`fills_tx_hash_unique`).
6. Mark those positions `status=closed`, `remaining_tokens=0`, clear pending, `docker start`.
7. Confirm `/health` nonce matches `cast nonce`, `open` is empty, and `/analytics/today` `sells` moved.

2026-08-14 remainder sells (exact balance, both success). Trail fills (reason `trail`) were already in sqlite; these two were missing until backfilled:

| pos | tx | tokens | eth | pnl delta |
|---|---|---|---|---|
| 4 | `0x23086d1aaeaf383931c21fbe2b6d12ced1bd91698d8f839a2a3e2b1aaaaf628d` | 193671.7996388058 | 0.000487018979720171 | −0.000212981 |
| 5 | `0x078823f41fbf11efcdfac1fae7b86b77148204f1adaa331cc023879cc1a110b7` | 193671.7996388058 | 0.000487004452682201 | −0.000212996 |

## Code fix (all three)

1. **Sell exact wei.** On a full flat, `amountIn = min(intended, token.balanceOf(swapper))` using the snapshot `send_execute` already reads. Never use `eth_to_wei(remaining_tokens)` as the chain amount. Decide/TP math can stay `f64`. Successful sells must still go through `commit_sell` → `fills` + `day_stats`. Closing a position with no fill row is a bug.
2. **No hash + chain nonce unchanged → rollback, retryable error.** `call.send()` `Err` with no hash is not in-flight. Do not `mark_stuck`. `nonce.rollback()` already happens on the `before_broadcast_then_send` outer `Err`; the inner send `Err` must not freeze.
3. **Hashless pending + `chain_pending <= nonce` → `Retry { nonce_consumed: false }`.** Clear pending, `replace_stuck`, resend. `Waiting` on a missing hash is the deadlock.

Do these in `dafc/` first. `sniper/src/exec/v4.rs` has the same send-failure `mark_stuck` — out of scope here.
