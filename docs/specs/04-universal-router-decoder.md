# Mirror N+1 — Universal Router venue (`VenueId::Ur`)

**Date:** 2026-08-28
**Act:** III (26–30 August 2026). Zero-RPC Universal Router decoder, live in `mirror` that week.
**Status:** Shipped. `mirror/src/ur.rs` and `mirror/src/create2.rs` are the fire-path decoder. The candidate leader `0xe90c0a6c84125e82b1f8f5f3167953e73338f964` never touches E492 / GMGN / Pons. He calls Universal Router `execute`, so this venue is the whole copy.
**Amends:** `types.rs` (`VenueId::Ur`, `Hop` unchanged), `venue.rs` (`decode_all`), `detect.rs` (per-trade loop), `classify.rs` / `mirror-detect.rs` / `replay.rs` (four venues), `tape.rs` / `replay.rs` census (`ur`, `hooked`, `trade_index`), `proportion.rs::buy_size` (native → WETH key), `send.rs::snapshot_funding` (one WETH+ETH number), `MirrorSwapper.sol` (hop-0 bridge, **redeploy**), `MirrorSwapper.t.sol`.
**Does not amend:** `encode.rs` (`encode_uniswap_*` and `map_hop` are reused as-is), `min_out.rs`, `hot_path.rs`, decision order, DualPath, the book schema, `roster.json`.
**New:** `mirror/src/ur.rs`, `mirror/src/create2.rs`, `mirror/testdata/ur_e90c_7d.jsonl`, six `ur_*.bin` fixtures.

Fire path stays RPC-free. Every pool address the swapper needs is computed from calldata with CREATE2; nothing on the fire path calls `getPool`, `getPair`, or the router.

---

## Why this venue and not a roster row

The 7-day tape for the candidate (1,343 sent txs, blocks 48598113–54547460, 165 h) says:

| | |
|--|--|
| Universal Router `execute` (`0x3593564c` to `0x8876789976decbfcbbbe364623c63652db8c0904`) | **1,277 / 1,343** |
| E492 / GMGN / Pons | **0** |
| Other 66 | 24 claim/deposit, 19 EIP-7702 self-calls, 8 Metamask-style `swap`, approves, 2 native transfers |

Every one of the 1,277 decodes to at least one trade under the rules below. There is no second DEX we missed. Copying him is exactly this venue.

### What the tape looks like once decoded

2,420 trades in 1,277 txs (1 to 5 per tx: 532 / 424 / 248 / 69 / 4; 745 cases of the same token bought or sold twice in one tx).

| | |
|--|--|
| Buys / sells | 1,370 / 1,050 |
| Route shapes | V3 only ~800 · V3→V4 and V3→V4→V4 ~440 · V4 only ~710 · V4→V3 sells ~335 · V3→V3 94 · V2 25 |
| Trades with 3 hops | 523 |
| Buy funding | WETH ~1,130 (after `WRAP_ETH`) · native 241 (V4 pools keyed on ETH). USDG is only ever an intermediate |
| Buy size (ETH) | p50 0.50 · p90 1.80 · max 7.60 |
| `amountOutMin == 0` | buys 37% · sells 82% |
| Exact-out | 136 |
| Trades through a **hooked** V4 pool | 506 |

Two things were misread in the first pass and are corrected here: UR command `0x10` is `V4_SWAP` (its inputs are 1,024–1,472 bytes; a `BALANCE_CHECK_ERC20` is 96), and a leg whose `amountIn` is `CONTRACT_BALANCE` / `OPEN_DELTA` is the **tail of a route**, not noise. About half his flow is V4 and about a fifth of his buys are V3→V4 chains that only exist once legs are joined.

---

## Locked

| They | We |
|------|----|
| Send `execute(commands, inputs, deadline)` to UR | Claim on `to == UR && selector == 0x3593564c`. Never call UR; never Permit2; never `msg.value`. Decode hops, fire `MirrorSwapper.execute` |
| Chain a V3 leg into a V4 leg inside one `execute` (recipient = router, then `SETTLE(CONTRACT_BALANCE)` + `OPEN_DELTA`) | One `LeaderTrade` with the concatenated hops. Size from the head leg, floor from the tail |
| Put 2–5 sized swaps in one `execute` | 2–5 `LeaderTrade`s, same `tx_hash`, `trade_index` 0…n. Never joined into one swapper call. Each is its own claim |
| Buy through a V4 pool keyed on native ETH | Hop 0 `token_in = 0`. The swapper bridges WETH↔ETH **before hop 0** from its own balance (new). One float, two forms; no native top-ups |
| Buy through a hooked V4 pool | In scope. `hooks` travels in the PoolKey; the swapper's `minAmountOut` is checked on its own balance delta, so a hook that skims or blocks reverts the whole `execute`. Row taped `hooked: true` |
| Send `amountOutMin == 0` | `MinOutBasis::AbsoluteFloor` through existing `min_out`. Unchanged |
| Send exact-out | Exact-in at our size; `amount_in = amountInMax`, `amount_out_min = amountOut`. We do not chase his exact out |
| Use a UR command we have not seen | That command is skipped, the rest of the tx still decodes, row taped `ur_unknown_cmd`. Zero on the 7-day tape |
| Sell through a different path than they bought | We reverse **our** stored buy route (`encode_uniswap_sell`), as today. His sell is a signal, not a route |

---

## 1. Decode — `mirror/src/ur.rs`

### 1.1 Claim

```rust
pub const UR_ROUTER: Address = address!("8876789976decbfcbbbe364623c63652db8c0904");
pub const UR_EXECUTE: [u8; 4] = [0x35, 0x93, 0x56, 0x4c]; // execute(bytes,bytes[],uint256)
```

`claims(to, sel)` is `to == UR_ROUTER && sel == UR_EXECUTE`. `is_static_known` is not touched; UR was `Unknown` before and every non-`execute` call to it stays `Unknown`.

### 1.2 Commands → legs

Walk `commands[i]` / `inputs[i]` in order (`command & 0x1f`). Each swap command becomes a `Leg`:

```rust
struct Leg {
    hops: Vec<Hop>,          // engine hops, pools already resolved
    amount_in: Option<U256>, // None = consumes router balance
    amount_out_min: U256,
    to_router: bool,         // output left in the router
    exact_out: bool,
    hooked: bool,
}
```

| Byte | Command | Leg |
|--|--|--|
| `0x00` | `V3_SWAP_EXACT_IN` `(recipient, amountIn, amountOutMin, bytes path, payerIsUser)` | Hops from the packed path `token(20) fee(3) token(20) …`; `command_type 1`, `payer = v3_pool(a, b, fee)`. `amount_in = None` iff `amountIn == CONTRACT_BALANCE (1<<255)`. `to_router = recipient == 2` |
| `0x01` | `V3_SWAP_EXACT_OUT` `(recipient, amountOut, amountInMax, path, payerIsUser)` | Path is encoded output-first: reverse it. `amount_in = amountInMax`, `amount_out_min = amountOut`, `exact_out` |
| `0x08` | `V2_SWAP_EXACT_IN` `(recipient, amountIn, amountOutMin, address[] path, payerIsUser)` | `command_type 0`, `payer = v2_pair(a, b)`, `fee 0`. Same `CONTRACT_BALANCE` / recipient rules |
| `0x09` | `V2_SWAP_EXACT_OUT` | As `0x01` with `address[]` path (already input-first) |
| `0x10` | `V4_SWAP` `(bytes actions, bytes[] params)` | §1.3 |
| `0x0b` `0x0c` `0x04` `0x0a` | `WRAP_ETH` `UNWRAP_WETH` `SWEEP` `PERMIT2_PERMIT` | No leg |
| other | | No leg; `unknown_cmd += 1` |

`recipient` constants are UR's: `1 = MSG_SENDER`, `2 = ADDRESS_THIS`.

### 1.3 `V4_SWAP`

`inputs[i]` is `abi.encode(bytes actions, bytes[] params)`; `actions[j]` pairs with `params[j]`. Only two actions produce legs; two more set flags; the rest are ignored.

| Action | Effect |
|--|--|
| `0x07 SWAP_EXACT_IN` | Leg. Struct head on this chain is **five words**: `currencyIn`, offset to `PathKey[]`, offset to an empty trailing `bytes`, `amountIn`, `amountOutMinimum`. Verified identical on all 1,503 `V4_SWAP`s of the tape; the test in §4 pins it. `PathKey = (intermediateCurrency, fee, tickSpacing, hooks, bytes hookData)`. Hop `j` is `token[j] → token[j+1]` with `PathKey[j]`'s `fee`, `tick_spacing`, `hooks`; `command_type 2`, `pool_manager = POOL_MANAGER`, `payer = 0` |
| `0x09 SWAP_EXACT_OUT` | Same five-word head with `currencyOut`, `amountOut`, `amountInMax`. Path keys are input-first: tokens are `[key[0].currency … key[n-1].currency, currencyOut]`; `PathKey[j]` describes the pool `token[j] → token[j+1]`. `exact_out` |
| `0x0b SETTLE (currency, amount, payerIsUser)` | Remembered as `last_settle = (amount, payerIsUser)` for the actions that follow it in this `V4_SWAP` |
| `0x0e TAKE (currency, recipient, amount)` | `recipient == 2` sets `to_router` for this `V4_SWAP` |
| `0x0c 0x0f 0x0d 0x11 …` | Ignored |

For `0x07` with `amountIn == 0` (`OPEN_DELTA`) the size is whatever the most recent preceding `SETTLE` in the same `V4_SWAP` paid in:

| `last_settle` | `amount_in` | Tape count |
|--|--|--|
| none | malformed: `unknown_cmd += 1`, no leg | 0 |
| `amount == CONTRACT_BALANCE` | `None` — consumes the router balance, chains in §1.4 | 451 |
| sized, `payerIsUser == 1` | `Some(amount)` — he paid that much in through Permit2 | 335 |
| sized, `payerIsUser == 0` | `None` — the router paid from its own balance, chains in §1.4. Five on the tape; the merged route is sized at the head leg, which may overstate these five | 5 |

`amountIn != 0` is `Some(amountIn)` (613). `hooked = any key.hooks != 0`.

### 1.4 Legs → routes

Walk legs in order with a `pending: Vec<Leg>` of legs whose output sits in the router.

- `amount_in.is_some()` → if `to_router`, push to `pending`; else it is a finished route.
- `amount_in.is_none()` → find the **most recent** `pending` leg whose last `token_out == this.hops[0].token_in`. If found, remove it and merge: `hops = src.hops ++ this.hops`, `amount_in = src.amount_in`, `amount_out_min = this.amount_out_min`, `to_router = this.to_router`, `exact_out = src || this`, `hooked = src || this`. The merged leg is then pushed to `pending` or finished by the same rule. If **not** found, the leg is spending router dust (a leftover sweep such as the trailing `WETH→USDG` after a sell): dropped, taped nothing.
- At the end, anything still in `pending` is a finished route (output stays in the router and is then `SWEEP`/`UNWRAP`ed to him).

This is what turns `WRAP → V3 WETH→USDG (recipient 2) → V4 [SETTLE(USDG, CB), SWAP_EXACT_IN(USDG→meme, OPEN_DELTA), TAKE(meme, 1)]` into one two-hop buy sized at the V3 leg's `amountIn`.

### 1.5 Routes → trades

`WRAP_ETH` is already collapsed: the V3 leg's path says WETH. For each route, with `first = hops[0].token_in`, `last = hops.last().token_out`, using `is_funding_asset` (native, WETH, USDG):

| `first` funding | `last` funding | Result |
|--|--|--|
| yes | no | **buy**, `token = last`, `is_sell = false` |
| no | yes | **sell**, `token = first`, `is_sell = true` |
| yes | yes | nothing (WETH→USDG that no leg consumed) |
| no | no | nothing; `meme_to_meme += 1` |

`LeaderTrade { tx_hash, leader: tx.from, venue: Ur, token, amount_in, amount_out_min, route: Uniswap(hops), min_out_basis: AbsoluteFloor if amount_out_min == 0 else Implied, is_sell }`. `pinned_meme(&hops, is_sell)` gives the same `token`; `phase2_execute` is true for every hop kind we emit; `check_contiguous` passes because each merge required `token_out == token_in`.

`decode_all` returns `Vec<Decoded>`: one `Exact` per trade, in tx order. A UR tx that claims but yields no trade returns `vec![Decoded::None]` so the tape still has a row for it. There is no `Partial` tier for UR: the calldata always carries the full route.

### 1.6 The `Venue` trait

```rust
fn decode_all(&self, tx: &FeedTx, idx: &WarmIndex) -> Vec<Decoded> {
    vec![self.decode(tx, idx)]
}
```

Default keeps GMGN / E492 / Pons untouched. `UrVenue::decode` returns the first trade (used by fixtures and `phase2_guards`); `decode_all` is what `detect_txs` calls. `encode_buy` / `encode_sell` are `encode_uniswap_buy` / `encode_uniswap_sell`, verbatim, like E492.

---

## 2. Pools — `mirror/src/create2.rs`

`MirrorSwapper` kind 1 calls `IUniV3Pool(hop.pool).swap`; kind 0 transfers to `hop.pool` and calls `pair.swap`. UR calldata carries only tokens and fee, so the pool is computed:

```rust
pub const V3_FACTORY: Address = address!("1f7d7550B1b028f7571E69A784071F0205FD2EfA");
pub const V3_INIT_CODE_HASH: B256 = b256!("e34f199b19b2b4f47f68442619d555527d244f78a3297ea89325f843f87b8b54");
pub const V2_FACTORY: Address = address!("8bcEaA40B9AcdfAedF85AdF4FF01F5Ad6517937f");
pub const V2_INIT_CODE_HASH: B256 = b256!("96e8ac4277198ff8b6f785478aa9a39f403cb768dd02cbee326c3e7da348845f");

pub fn v3_pool(a: Address, b: Address, fee: u32) -> Address; // sort, salt = keccak(abi.encode(t0, t1, fee))
pub fn v2_pair(a: Address, b: Address) -> Address;           // sort, salt = keccak(t0 ++ t1)
```

Both hashes are the canonical Uniswap ones and were **proven on this chain on 2026-08-28** (public RPC, research only):

| Call | On-chain | CREATE2 |
|--|--|--|
| `V3.getPool(WETH, USDG, 100)` | `0x52e65B17fB6E5BA00Ed806f37Afcd2DaA50271Ca` | same |
| `V3.getPool(WETH, SPY, 500)` | `0xDDCBBa3666f578E3F09516f21Ff85BFee859AB5e` | same |
| pair `0x451c…fDD8` (his V2 tx `0x0cece466…`), `pair.factory()` = `0x8bcE…937f` | `0x451c0DA3b774045a822A129eeDcc5C667DcbfDD8` | same |

`V2_FACTORY` is new to the codebase. `pons_v2_factory` (`0x7ed5…ec7e`) is a different contract and is not this.

A wrong pool address does not route to a wrong venue: kind 1 reverts in `uniswapV3SwapCallback` (`BadCallback`, `msg.sender != activeV3Pool`), kind 0 reverts on `getReserves` / transfer. The cost of a bad constant is gas, once, and a red tape row.

---

## 3. Fire

### 3.1 Encode

No change to `encode.rs`. `map_hop` already does `1 → kind 1, pool = payer`, `0 → kind 0, pool = payer`, `2 → kind 2` with `fee / tick_spacing / hooks` and the `POOL_MANAGER` check. A V3→V4→V4 buy is one `execute` with three hops; the swapper already bridges V3↔V4 (`take` / `_payV4`) and WETH↔native between hops.

`funding_asset(trade)` is hop 0 `token_in`: WETH for 1,134 of his buys, native for 241. `Position.funding_asset` records it; `encode_uniswap_sell` already accepts `dest == funding || weth_native_wrap(dest, funding)`.

### 3.2 Native hop 0 — `MirrorSwapper` change, redeploy

Today `unlockCallback` sets `currentToken = hops[0].tokenIn` and only bridges when a **later** hop disagrees. A WETH float with a native hop 0 (or the reverse) reverts. New, at the top of `unlockCallback`, before the loop:

```solidity
address first = hops[0].tokenIn;
if (first == address(0)) {
    uint256 have = address(this).balance;
    if (have < amountIn) IWETH(WETH).withdraw(amountIn - have);
} else if (first == WETH) {
    uint256 have = IERC20(WETH).balanceOf(address(this));
    if (have < amountIn) IWETH(WETH).deposit{value: amountIn - have}();
}
```

Shortfall only, never the whole balance. A native sell leaves ETH in the swapper; the next native buy spends it; the next WETH buy wraps what it is short. USDG is untouched. No new external calls beyond WETH, which the between-hop bridge already trusts.

This is a **redeploy**: `DeployMirror.s.sol` → new address → `MIRROR_SWAPPER` in env → `sweepToken` / `sweepEth` the old float across. The two earlier N+1 specs said "does not amend `MirrorSwapper`"; this one does, and only here.

Engine side, two lines:

- `proportion.rs::buy_size` looks up `size_by_asset` / `match_cap_by_asset` with `if funding.is_zero() { WETH } else { funding }`. One WETH row sizes both.
- `send.rs::snapshot_funding` keeps the four reads; `FundingSnapshot` gains `weth_total = weth + swapper_wei` and the float cache / dash use that for the WETH row. `usdg` unchanged.

### 3.3 Several trades in one tx

`detect_txs` iterates `venue.decode_all(&feed, idx)`. The body from `held_before` through `rows.push(row)` runs once per `Decoded`. `state.mark_seen(tx_hash)` stays per tx. Two buys in the same token in one tx, arm mode: the first claim opens an in-flight position, so the second sees `held` and goes down the existing add path (`mirrors_every_move` / `match_leader`) or `Skip(AlreadyHeld)`. Shadow mode rolls the claim back, so both rows tape `WouldFire`. Two different tokens: two claims. Until the send lane from the second-leader spec lands, the second claim inside the DualPath join window is `Skip(InFlight)`; the decoder still emits it and the tape shows the miss. This spec does not change that.

### 3.4 Not done

Calling UR. Permit2. `getPool` / `getPair` anywhere in `detect` / `fire` / `hot_path`. Exact-out on the swapper. Joining trades. Decision order. DualPath. The roster row. Sizing him.

---

## 4. Tests and goldens

### 4.1 Fixtures

- `mirror/testdata/ur_e90c_7d.jsonl` — all **1,343** sent txs (`{tx_hash, from, to, value, input}`, `parse_feed_shaped` reads it). UR and non-UR, so the 66 non-UR prove they stay `Unknown`. Source: `/tmp/e90c-decode/txs7d.json`, written by the fetch scripts there.
- Six `mirror/testdata/ur_*.bin` (raw `input` of one tx each):
  - `ur_wrap_v3_buy.bin` — `WRAP → V3_IN` one hop, WETH→meme
  - `ur_v3_v4_chain_buy.bin` — `0x879fb8dcb63dbd3b…`: `WRAP → V3_IN ×3 → V4_SWAP → …`; the third V3 leg (0.6 ETH WETH→USDG, recipient 2) chains into the V4 `OPEN_DELTA` leg → one two-hop buy into `0x020bfc65…`, plus two one-hop V3 buys
  - `ur_native_v4_buy.bin` — `V4_SWAP` with `currencyIn = 0`, `msg.value > 0`
  - `ur_v4_v3_sell.bin` — `0x64131243d34ef31d…`: V4 `IN, SETTLE, TAKE(2)` meme→USDG→WETH then `V3_IN CONTRACT_BALANCE`, `UNWRAP`
  - `ur_v3_exact_out.bin` — `V3_SWAP_EXACT_OUT`
  - `ur_v4_exact_out.bin` — `V4_SWAP` with `SWAP_EXACT_OUT`. Pins the input-first `PathKey` order of §1.3: the test asserts `hops[0].token_in` is a funding asset and `token` is the meme, which fails if the keys are read in the other direction

Each unit test hardcodes the expected `token`, `amount_in`, `amount_out_min`, `is_sell`, `hops.len()`, `command_type`s, `hooks`, and for V3 hops the CREATE2 `payer`. Expected values are taken from the Python pass in `/tmp/e90c-decode/` and are written into the test, not recomputed.

### 4.2 Golden census (one test, full tape, him-only roster)

| Assertion | Value |
|--|--|
| Rows with `venue == Some(Ur)` grouped by `tx_hash` | 1,277 |
| UR txs with ≥ 1 `tier exact` row | 1,277 |
| `tier exact` rows | 2,420 (1,370 `!is_sell`, 1,050 `is_sell`) |
| rows per `tx_hash` | 1: 532 · 2: 424 · 3: 248 · 4: 69 · 5: 4 |
| rows with `amount_in == 0` | 0 |
| rows `hooked` | 506 |
| rows with 3 hops | 523 |
| non-UR txs | 66, all `tier none`, `venue None` |
| `ur_unknown_cmd` | 0 |
| every exact row: `encode_uniswap_buy` / `encode_uniswap_sell` with dummy ctx is `Ok` | all |

A change to any number is a decoder change and is made on purpose.

### 4.3 CREATE2

`v3_pool(WETH, USDG, 100) == 0x52e6…71Ca`, `v3_pool(WETH, SPY, 500) == 0xDDCB…AB5e`, argument order irrelevant; `v2_pair(WETH, 0x8e62…3f1c) == 0x451c…fDD8`.

### 4.4 V4 layout pin

`ur_v3_v4_chain_buy.bin`: the `SWAP_EXACT_IN` struct has word 1 == `0xa0` and word 2 pointing at a zero-length `bytes`; `amountIn` is word 3, `amountOutMin` word 4. If a future UR deploy changes the struct, this test fails before the census does.

### 4.5 Swapper (fork tests, `forge test --match-contract MirrorSwapperTest --fork-url "$ALCHEMY_RPC"`)

- `test_native_float_reverts_on_weth_hop0` **inverted** to `test_native_float_bridges_weth_hop0`: same hops, `vm.deal` ETH only, `execute` succeeds, WETH balance after is 0, output held.
- New `test_weth_float_bridges_native_hop0`: `deal(WETH)`, hop 0 `kind 2, tokenIn 0` on a real ETH-keyed V4 pool from his tape (`ur_native_v4_buy.bin`'s pool), succeeds.
- New `test_v3_v4_chain_from_ur_tape`: the hops of `ur_v3_v4_chain_buy.bin`'s chained trade at its fork block, `execute` returns > 0 and the intermediate USDG balance is 0 after.
- New `test_hooked_v4_pool_min_out_reverts`: a hooked pool from the tape with `minAmountOut = type(uint256).max` reverts `Slippage`; with `1` succeeds. Proves the hook path is exercised and the floor is honoured on the balance delta.

### 4.6 Existing suites

`detect.rs`, `fire.rs`, `phase2_guards.rs`, `replay.rs`, `classify.rs` venue arrays go from `[&dyn Venue; 3]` to 4 with `UrVenue` **last** (router `to`+selector is unambiguous; order only matters against the Pons curve index). `phase2_guards` gains a UR fixture through `decode`. No existing assertion changes except the inverted swapper test.

---

## 5. Tape and census

- `VenueId::Ur` (serde `"ur"`).
- `TapeRow` gains `hooked: bool` and `trade_index: Option<u8>`. UR `command_types` are engine hop kinds (`1 / 0 / 2`), same as E492 rows.
- `Census` gains `ur`, `hooked`, `ur_unknown_cmd`, `multi_trade_txs`; `format_census` prints `ur=` on the venue line and a new `ur trades_per_tx_max={} hooked={} unknown_cmd={}` line.
- Dash: venue column shows `ur`; nothing else. Positions are still keyed `leader:token`.

---

## 6. §0 gate for the second-leader spec, restated

The gate "tier exact ≥ 80% of his buys" was written for one trade per tx. For UR it reads: **≥ 80% of his sized buy legs decode to an `Exact` trade whose route encodes** (`encode_uniswap_buy` is `Ok`). On the 7-day tape that is 1,370 / 1,370. The second-leader spec's §0 result gets a one-line addendum pointing here. The roster row still waits for this venue to land and for the operator to size him (`size_by_asset[WETH]` against a p50 clip of 0.5 ETH).

---

## Out of scope

- Sizing, `match_cap`, `min_leader_by_asset` for him — second-leader spec.
- The send lane (`MAX_IN_FLIGHT`, filler, `LaneFull`) — second-leader spec §1.
- The 8 Metamask-style `swap` (`0xf5307745…`) txs and EIP-7702 self-calls: `Unknown`.
- Any leader other than this one as a UR golden. The decoder is general; the goldens are his tape.
- Exact-out on the swapper.
- A `Partial` tier for UR.
