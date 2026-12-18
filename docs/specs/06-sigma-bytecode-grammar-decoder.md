# Mirror N+1 — Sigma grammar decoder, ground-truth gates, Pons-curve hop

**Date:** 2026-08-28
**Act:** III (26–30 August 2026). Sigma bytecode grammar, shipped with the other zero-RPC decoders that week.
**Status:** Shipped as one release: B1-core, B1-arms, and B2, with a single arm event at the end (§12). `mirror/src/sigma.rs` and `mirror/src/sigma_grammar.rs` are the decoder. Unknown opcodes fail closed.
**Desk:** Ohio Desk B only (`<ec2-instance-id>`, us-east-2). Desk A untouched.
**Keeps:** swap-class versus ignore-class, venue order, x39, Instant, and the UR allowlist. The census shape covers every rostered tape. The old Task 8 fixture `sigma_ca16_weth_spy_is_exact` pinned the wrong token (§2.3).
**Interim already applied (2026-08-28 ~17:40 local):** 2fd1 disarmed via dash `POST /api/leaders {disarm:true}`; `last_size_by_asset` saved for re-arm. Other rows untouched. Control not touched.

Never log RPC URLs, private keys, Blockscout Pro keys, Alchemy keys, or `BLOCKRAZOR_AUTH_TOKEN`. Do not print `/var/lib/mirror/mirror.env` values. Do not run `mirror-desk-b-place.py`.

---

## 1. Goal

Every swap-class tx on every rostered leader's tape (2fd1, 4d96, d20, 3a13, e90c, 547dd6) plus 80c9 decodes to `tier == exact` with a route the receipt proves, or to `Skip(KnownUnadapted)` with a pinned reason. No arm may emit `Exact` from a scan, a guessed fee, or a guessed pool. New routers get added by a repeatable procedure (§9), not by widening heuristics.

Fire path stays RPC-free. Fire stays `MirrorSwapper.execute` only. The one fire-path change is additive: a fourth hop kind in the swapper (B2).

---

## 2. Evidence (verified 2026-08-28, read-only RPC, traces via `debug_traceTransaction`)

### 2.1 Sigma `0x08c1284c` is a byte-aligned grammar, not "packed bytes"

A header parser written from first principles parses **2778/2778** Sigma txs on `leader_2fd1_30d.jsonl` and **10/10** on `leader_80c9_sent.jsonl`, across all five router `to`s (`0x55c20f86…`, `0xf7364c33…`, `0xcd17084c…`, `0xd7e85bca…`, `0x04124859…`). On all 1409 buys `addr[0]` is zero and `amount == msg.value`.

### 2.2 The live revert, decoded correctly

`0xe2a4bcd…`: native → WETH → USDG (V3 `0x52e65b17` = `v3_pool(WETH,USDG,100)`) → `0xd5f38791…` (V3 `0xd60a5d14`) → meme `0xadb00d73…687a` via **Pons curve** `0xc3feb226…` (`curve.buy` `0x59a87bc1`, ERC20 quote `d5f3`). No WETH/meme V3 pool exists at any fee. The stub picked `0x00adb00d…` from an unaligned window and invented V3-10000.

### 2.3 The plan's own fixture is wrong

`0xca16e1d9…`: leader received **`0xe8f034e2…`** (= `addr[1]`), via V3 `ddcb…` (WETH→SPY) then V3 `a850e016…` (SPY→meme). SPY is an intermediate. Plan Task 8 pins token = SPY, one hop. Implemented as written we would buy SPY. This is why §6 exists: the current tests assert the decoder's own output and cannot see this.

### 2.4 Scale

2fd1 (sized, live) is 92% Sigma (2778/3012 over 30d). Route mix of his 1409 Sigma buys:

| Class | Buys | Sells | Fireable by today's swapper once parsed |
|--|--|--|--|
| V2/V3 only, pool inline | 343 | 367 | yes |
| Uniswap incl. V4 meme-hook (`fee 0 / tick 200 / hooks 0xe5e7…`) | 267 | 359 | yes |
| native → Pons curve, single hop | 342 | 258 | no — curve not in blob |
| Uniswap → Pons curve, ERC20 quote (USDG, `0xd0601ce1…`, SPY, …) | 456 | 383 | no — no hop kind |

57% of his buys end in a Pons curve. Plan Task 8 as written leaves them `KnownUnadapted` forever.

### 2.5 Pons curve facts

- Meme token exposes `curve()` = selector `0x7165485d`. Sigma resolves the curve this way on-chain.
- Curve exposes `token()`, `pairToken()` (zero = native), `factory()` (= `PONS_FACTORY 0x7eD598Bc…`), `graduated()`. ABI `buy(uint256 quoteIn, uint256 minTokensOut, address recipient) payable`, `sell(uint256 tokensIn, uint256 minQuoteOut, address recipient)` — already in `pons.rs`.
- Curve address is CREATE2 from launch params (`predict_launch`) — not derivable from the token address off-chain. `predict_launch` also rejects `pairToken != 0`, so ERC20-quote curves are invisible to it.
- Curve runtime code differs per curve (immutables); codehash pinning is not available.

### 2.6 Other rostered gaps

| Leader | Selector → `to` | n (30d) | State |
|--|--|--|--|
| 547dd6 | `0xb6f9de95`, `0x791ac947` → V2 router `0x89e5db8b…` | 104 | **unclaimed** (standard V2 router ABI) |
| 547dd6 | `0x609ea081`, `0x110560ad` → `0x97ccdbea…`; `0x0c307f76` → `0x6e2a35a7…` | 17 | unclaimed, unpinned |
| 2fd1 | `0xaae298cf` (4), `0xf99df3d4`, `0x46ec278a`, `0xf10a8664` | 7 | `misc_swap.rs` scan-and-invent stubs |
| 2fd1 | `0xcd6e13f7` (6), `0xa0712d68` (3), `0x2213bc0b`, `0xde159148`, `0xd6febde8` | 13 | unclaimed, unpinned |
| 4d96 / d20 | `0x20651d5d` (3), `0x66f658e9` (5) → `0x3f43479c…` | 8 | `0x20651d5d` stub; `0x66f658e9` unclaimed |
| 3a13 | x39 hops with inner `0x7ed598bc…` (Pons factory) | all his buys | `None` (needs the same curve hop as Sigma) |

---

## 3. Decisions (locked)

| | |
|--|--|
| Approach | **B staged.** B1: grammar parser + ground-truth gates + census, no contract change. B2: Pons-curve hop kind in `MirrorSwapper`, redeploy, flip caps. |
| Redeploy | Approved for B2, after B1 is proven live. Old swapper kept as rollback. |
| Scope | All rostered tapes + 80c9. |
| Interim | 2fd1 disarmed (done). Re-arm is the operator's call after B1 file-copy. |
| Method rule | Parse, don't scan. Fail closed. Exact only with a receipt-provable route. |

---

## 4. Principles every arm must satisfy

1. **Pool identity is never guessed.** Exact requires each hop's pool to come from (a) an inline calldata address that CREATE2-matches a known factory (`v3_pool`, `v3_pool_on(E519|C062)`, `v2_pair`), (b) CREATE2 from calldata fields, (c) a full V4 `PoolKey` in calldata, or (d) a swapper-resolvable on-chain kind (§7). Anything else → `Decoded::None` + `unadapted()` → `Skip(KnownUnadapted)`.
2. **Whole-tx fail-closed.** One unresolvable hop → the whole tx is `None`. No partial fire.
3. **`plausible_meme` is a belt in `encode_uniswap_buy` only.** It is never a decision input in any decoder. `scan_addrs` is deleted from `sigma.rs` and `misc_swap.rs`.
4. **Ground truth or it did not happen.** No arm ships without receipt-oracle fixtures (§6.1). No file-copy without the simulation gate (§6.2) green.
5. **Fire path RPC-free.** Parsers are pure calldata. `phase2_guards::fire_path_production_has_no_rpc_or_provider` lists every new file.
6. **Speed.** Parser is linear in blob length (< 320 bytes observed). Detect over all tapes stays < 10 µs/tx release (existing budget).

### 4.1 Plumbing amendments (shared)

| Item | Change |
|--|--|
| `Venue::unadapted` | `fn unadapted(&self, tx: &FeedTx) -> Option<UnadaptedReason>` (default `None`), replacing the bool. `detect_txs` treats `Some(_)` + all-`None` decode as `Skip(KnownUnadapted)` and stamps `row.unadapted_reason`. |
| `UnadaptedReason` (`types.rs`) | `enum { CurveHopB1, NoFactoryMatch, UnknownOp, TokenMismatch, LaunchWithoutPool, NoPoolInCalldata }`, serde snake_case; printed in `format_census` as `known_unadapted{curve_hop_b1=…, …}`. |
| `TapeRow` | `unadapted_reason: Option<UnadaptedReason>`; `to`/`selector` always stamped (plan Task 10 note). |
| `VenueId` | `+ V2Router` (serde `v2_router`); exhaustive matches in `mirror-detect.rs` (sidecar exit maps it to the UR encode slot like the others), `replay.rs` census counters, `tape_json`. |
| `default_venues()` | order `Gmgn, E492, Pons, Ur, X39, Instant, Sigma, V2Router, Misc` (9). |
| `Hop.command_type 3` (B2) | Pons curve. `encode::map_hop` `3 => SwapperHop{kind 3, pool 0}`. `phase2_execute(3) == true`. `EncodeSkip::CurveUnsupported` when caps are off. |
| `SwapperCaps` (B2) | `{ pons_curve: bool }` in `encode.rs` behind a `OnceLock`, set once in `mirror-detect` main from desk config key `swapper_caps.pons_curve` (default `false`); `swapper_caps()` is readable by decoders (Sigma, x39) with no RPC; `#[cfg(test)] set_caps_for_test`. `encode::map_hop` re-checks it (`CurveUnsupported`) as a belt. |
| `phase2_guards` | file list `+ sigma_grammar.rs, v2_router.rs`; `packed_router_0x55c20f86_has_no_decoder` → `packed_router_0x55c20f86_is_sigma`. |

---

## 5. Sigma grammar (`mirror/src/sigma_grammar.rs`)

### 5.1 Envelope

`SigmaSwap(bytes)`: word0 offset `0x20`, word1 length, then `blob`.

### 5.2 Header (proven on 2788/2788)

```
n_addr        u8            1..=8
addr[n_addr]  20 B each     addr[0] = token_in, addr[1] = token_out, rest = intermediates
                            (zero address = native)
k             u8
klist[k]      u8 each       indices into addr (approval/balance targets; not needed for the route)
0x00 0x01
amt_len       u8
amount        amt_len B     big-endian; == msg.value on buys; token wei on sells
0x00 0x00
fee_recipient 20 B          0xb25750fa… on every observed tx (Sigma fee sink; informational)
0x00 0x00 0x64              fee 100 bps
referral      u8            0x00 = none; 0x01 → addr 20 B + u24 share (80c9 has one)
0x00 n_steps u8 0x00
ops...
```

Any deviation in a fixed byte → `None` (a foreign `0x08c1284c` is rejected here; claim is by selector on any `to`).

### 5.3 Ops (observed; the interpreter is a strict opcode switch)

| op | operands | hop emitted | confidence |
|--|--|--|--|
| `0x00 i` | idx | wrap native → `addr[i]` (WETH). No hop; swapper bridges. | trace-proven (`d62d…`, `c8c5…`, `e2a4…`) |
| `0x04 i o pool20` | in idx, out idx, inline V3 pool | `Hop{ct 1, payer: pool, fee}` — Exact only if `pool == v3_pool(in,out,fee)` or `v3_pool_on(E519\|C062, …)` for some fee in `{100,200,500,3000,10000}`; the match yields `fee` | trace-proven (`ddcb`, `52e6`, `d60a`, `a850` all appear as V3 `Swap` emitters) |
| `0x05 i o fee24 tick24 hooks20` | in idx, out idx, PoolKey | `Hop{ct 2, fee, tick_spacing, hooks, pool_manager: POOL_MANAGER}` | trace-proven (`c8c5…`: PoolManager `Swap` + hooks `e5e7…` emitter) |
| `0x19 0x01 0x06 0x00 xx i o` | const, curve param byte (`0x1e`, `0x1c` seen), in idx, out idx | `Hop{ct 3 PonsCurve, token_in: quote, token_out: meme}` (buy) or reversed (sell). B1: route containing this hop → `None` + `unadapted`. B2: Exact. | trace-proven (`curve.buy 0x59a87bc1` / `curve.sell 0xd04c6983` via module `0x586e69a6…`) |
| `0x02 i o pair20` | in idx, out idx, inline V2 pair | `Hop{ct 0, payer: pair}` — Exact only if `pair == v2_pair(in,out)` | **hypothesis** from one sample (`db15…`, token `8620b1ed…` whose x39 buy is V2). `0x02 xx` also occurs as a 2-byte op after V3 hops; §5.5 must disambiguate (context-dependent operand count, or two different ops) |
| `0x01`, `0x03`, `0x0b`, `0x10`, `0x11`, trailing pairs | control / balance / transfer ops | no hop | **arity to pin** by §5.5 |

Unknown opcode, operand out of range, or bytes left over at end of blob → `None`. Native addresses inside a Uniswap hop are mapped to WETH for CREATE2 (`as_weth`), as x39 does.

### 5.4 Trade derivation

- Route = emitted hops in order, wrap dropped. Contiguity is checked by `encode::check_contiguous` (WETH↔native bridge allowed).
- `is_sell = !is_funding_asset(hops[0].token_in)`. Buy token = last hop `token_out`; sell token = first hop `token_in`. Cross-check against `addr[1]` (buy) / `addr[0]` (sell); mismatch → `None`.
- `amount_in = msg.value` on buys (assert `== amount`); `amount` on sells.
- `amount_out_min`: not in the header. If §5.5 pins a min-out operand in a control op, use it with `MinOutBasis::Implied`; otherwise `MinOutBasis::AbsoluteFloor`, `amount_out_min = 1` (today's Sigma/x39 handling).
- Funding→funding or meme→meme → `None`.
- Venue stays `VenueId::Sigma`. Claim: `selector == SIGMA_SEL`, any `to`.

### 5.5 Pinning the control-op arities (implementation task, verifiable exit criterion)

Corpus: every `0x08c1284c` on every tape after refresh (≥ 2788). Exit criterion: the interpreter consumes **100% of the corpus exactly to end-of-blob** with no unknown opcode, and every extracted route matches the receipt oracle (§6.1) on a stratified sample ≥ 200 covering all four classes in §2.4 and all five routers. If the corpus is ambiguous for an arity, confirm against the router's dispatcher (`eth_getCode` of `0x55c20f86…` / module `0x586e69a6…`, decompile off-path). This is research, off-path, once.

---

## 6. Ground-truth gates

### 6.1 Receipt oracle (test-time, offline)

`mirror/scripts/pull_receipts.py` (off-path, RPC from a local env file, never prints the URL) fetches `eth_getTransactionReceipt` for every tape row and writes `mirror/testdata/receipts/<leader>.jsonl` with `{tx_hash, status, logs:[{address, topics}]}`. Committed to the worktree like the tapes. `cargo test` never touches RPC.

`mirror/src/oracle.rs` (`#[cfg(test)]`) derives from a receipt:

- `token_received` (buy): the ERC20 whose `Transfer(…, to=leader)` is the last non-funding transfer; `token_spent` (sell): first `Transfer(from=leader, …)` of a non-funding asset.
- `v2_pools` / `v3_pools`: emitters of V2 `Swap` (`0xd78ad95f…`) / V3 `Swap` (`0xc42079f9…`).
- `v4`: PoolManager `Swap` (`0x40e9cecb…`) present; set of non-zero hooks emitters (e.g. `0xe5e7…` emits `0xc532c43b…`).
- `curve`: emitters of `0xec36bf57…` (buy) / `0x8113d738…` (sell).

For Sigma rows the oracle test calls `sigma_grammar::parse` directly (so B1 curve routes, which the venue returns as `unadapted`, are still checked); for every other venue it uses the venue's `decode_all`. Assertions per parsed/Exact row, all must hold or the test fails with the hash:

1. `trade.token == token_received` (buy) / `token_spent` (sell).
2. Set of our `ct 0` payers `== v2_pools`; set of our `ct 1` payers `== v3_pools`.
3. For each `ct 2` hop: PoolManager `Swap` present; if `hop.hooks != 0` it is in the hooks-emitter set. Count of `ct 2` hops `==` count of PoolManager `Swap` logs.
4. For each `ct 3` hop (B2, or B1 routes returned as `unadapted(curve_hop_b1)` — the oracle still runs on the parsed route): exactly one curve emitter; the meme `Transfer` to the leader is *from* that emitter (buy) or the meme `Transfer` into it is present (sell); if `hop.token_in != 0` (ERC20 quote) a `Transfer` of `hop.token_in` *into* the emitter is present.
5. No emitter in the receipt's swap/curve sets is unaccounted for by our hops (catches a dropped hop).

Rows whose leader tx has `status == 0x0` skip 2–5 but must still not decode Exact to a token different from what the calldata names in `addr[1]`/`addr[0]`.

This gate catches §2.2 and §2.3 by construction.

### 6.2 Simulation gate (pre-file-copy, off-path)

New bin `mirror/src/bin/mirror-encode.rs`: reads a tape JSONL, runs `default_venues()` decode + `encode_uniswap_buy` (size from argv, `minOut = 1`, swapper from argv), prints one JSON line per Exact row `{tx_hash, to, value, calldata}`. No RPC. This is the only encoder; the gate never re-implements encode in Python.

`mirror/scripts/simulate_fire.py`: for the N most recent Exact buys per leader (N = 20, stratified across the §2.4 classes where present), `eth_call` each `mirror-encode` line at `latest` with state override (swapper native + WETH balance ≥ size, owner = our EOA) and `debug_traceCall` on failure. Any revert other than `Slippage` fails the gate. Runs before every file-copy; output pasted into the rollout note. This is the offline equivalent of a shadow `WouldFire` over hundreds of rows.

### 6.3 Census per rostered leader (`mirror/src/coverage.rs`, `#[cfg(test)]`)

One test per tape, same shape as plan Task 10, generalized:

- Every swap-class row: `tier == exact` **or** `decision == Skip(KnownUnadapted)` with the reason taped (`unadapted_reason` in `TapeRow`, new field: `curve_hop_b1`, `no_pool_in_calldata`, `unknown_op`, `launch_without_pool`, …).
- Every ignore-class row: not `exact`.
- Any selector not in the leader's swap or ignore list → panic `"new <leader> selector … — add an arm, do not widen ignore"`.
- Pinned counts per leader (e.g. 2fd1 `sigma >= 2778`, 547dd6 `v2_router >= 104`, e90c `ur == 2420` golden stays).

Swap/ignore lists live next to each test, one table per leader. Ignore-class (all leaders): empty calldata, `0x49290c1c` Relay, `0x2e1a7d4d` WETH withdraw, `0xa9059cbb`, `0x87201b41` Seaport, LiFi `0x1794958f`/`0xa3443faa`/`0x092e8fa4`/`0x0193b9fc`, `0x3fb17519`.

Tapes are refreshed (`pull_tapes.py`, generalizing plan Task 1's script to every rostered address, buys + sells, 30d) at the start of B1 and before every file-copy. The live revert hash and `ca16` are pinned as named fixtures regardless of tape window.

---

## 7. B2 — Pons-curve hop kind in `MirrorSwapper`

`validation/src/MirrorSwapper.sol`, additive:

```solidity
// kind 3 = Pons bonding curve. pool unused. fee/tick/hooks unused.
interface IPonsToken { function curve() external view returns (address); }
interface IPonsCurve {
    function token() external view returns (address);
    function pairToken() external view returns (address);
    function factory() external view returns (address);
    function buy(uint256 quoteIn, uint256 minTokensOut, address recipient) external payable returns (uint256);
    function sell(uint256 tokensIn, uint256 minQuoteOut, address recipient) external returns (uint256);
}
address constant PONS_FACTORY = 0x7eD598BcEf8bd9Edd8C97A195C6d13f40801EC7e;
```

`_swapCurve(hop, amount)`:

- Buy (`tokenOut` is the meme): `curve = IPonsToken(hop.tokenOut).curve()`. Require `curve.factory() == PONS_FACTORY && curve.token() == hop.tokenOut && curve.pairToken() == hop.tokenIn` (native quote ⇒ `tokenIn == address(0)`). Native: `curve.buy{value: amount}(amount, 0, address(this))`. ERC20: approve exact `amount` to `curve`, `curve.buy(amount, 0, address(this))`, reset approval to 0.
- Sell (`tokenIn` is the meme): same resolution on `hop.tokenIn`; approve meme, `curve.sell(amount, 0, address(this))`.
- `amountOut` = balance delta of `tokenOut` (fee-on-transfer safe, same as `_swapCp`).
- If `isV4Credit` before a kind-3 hop, the existing `take()` materializes the balance (kind != 2 branch already does this).
- Trust: this is exactly Sigma's own resolution. A malicious `curve()` yields zero output → the final `received < minAmountOut` check reverts atomically; downside is gas, identical to any leader buy of a scam token. The three `require`s add defense in depth at three STATICCALLs.
- `execute` and `unlockCallback` unchanged otherwise. `Hop.kind` doc comment gains `3 = Pons curve`.
- **Also in the same redeploy (added 2026-08-28):** `_swapCp` quotes with the amount the pair actually received (`balanceOf(pair) - reserveIn` after the transfer) instead of `amountIn`. 547dd6's V2 sells are of fee-on-transfer tokens (receipt shows the tax `Transfer` to the token itself); the current quote over-asks and the pair reverts on K. Untaxed tokens are unaffected (`received == amountIn`).
- Caps are read from the environment (`MIRROR_SWAPPER_PONS_CURVE=1` in `mirror.env`) rather than a desk-config key — the desk has no config file; `MIRROR_SWAPPER` itself is env.

Forge: fork tests in `validation/test/` against the live revert route (native→WETH→USDG→d5f3→adb0) and a native single-hop curve buy, plus a sell. Deploy with the existing `DeployMirror.s.sol`; new address into Desk B config; fund the float; old swapper stays deployed as rollback.

Rust side (B2): `types::Hop.command_type = 3`, `encode::map_hop` `3 => SwapperHop{kind: 3, pool: 0}`, `phase2_execute(3) == true`, `encode_uniswap_sell` reverses a curve hop to a curve sell. Sigma/x39 consult `encode::swapper_caps().pons_curve` (§4.1): true → Exact with the `ct 3` hop; false → `None` + `unadapted(CurveHopB1)`. Flipping the flag is a config change gated by the simulation gate against the **new** swapper address.

x39 (B2 bonus, same hop): `resolve()` maps inner `== PONS_FACTORY (0x7ed598bc…)` to a kind-3 hop `(token_in → token_out)`. Unlocks 3a13's buys. Same oracle fixtures rule.

Graduated tokens: a curve whose `graduated()` is true trades on V4 (`fee 0 / tick 200 / hooks MEME_HOOK`). Leader txs already encode the correct venue in the blob, so entries are unaffected. Exits by timer for a curve-entered position may hit a graduated curve; that path is `exit_reverts`-bounded today and is a follow-up (`_swapCurve` may fall back to the V4 key when `graduated()`; not in this spec's gate).

---

## 8. Other arms (B1)

### 8.1 V2 router (547dd6) — `mirror/src/v2_router.rs`, `VenueId::V2Router`

Claim `to == 0x89e5db8b5aa49aa85ac63f691524311aeb649eba` and selector in `{0xb6f9de95 swapExactETHForTokensSupportingFeeOnTransferTokens, 0x791ac947 swapExactTokensForETHSupportingFeeOnTransferTokens}` (+ `0x7ff36ab5`, `0x18cbafe5`, `0x38ed1739`, `0x8803dbee` if they appear on the refreshed tape). ABI-decode `path`; one `Hop{ct 0, payer: v2_pair(a,b)}` per adjacent pair; size = `value` / `amountIn`; token = last/first non-funding path element; `amountOutMin` → `MinOutBasis::Implied`. Receipt-oracle fixtures: 3 buys, 3 sells.

### 8.2 `misc_swap.rs` — rewrite, keep `VenueId::Misc`

Every existing arm is replaced. Per selector: pull samples, `debug_traceTransaction`, pin the ABI (word layout + which inner venue is called), receipt oracle. Exact only under §4.1; else `unadapted` with reason. Anything that turns out to be a create/launch without a pool → `KnownUnadapted(launch_without_pool)`. Anything that turns out not to be a swap → moved to that leader's ignore list **with the trace evidence in the test comment**.

**Traced 2026-08-28 (plan "Phase 2 — Evidence" has the full table).** Outcomes: `0x66f658e9` / `0x20651d5d` on `0x3f43479c…` are `batchTransferNative` / `batchTransferToken` — **ignore**; the earlier "keeps its pinned token `0x3c538834…`" is withdrawn (the old arm mistook a batch transfer for a swap). `0xcd6e13f7`, `0x2213bc0b`, `0xaae298cf`, `0x46ec278a`, `0xf10a8664`, `0xa0712d68` — ignore (bridge-out, funding rotation, order placement, signature-gated stable rotation, vault deposit, NFT mint). `0xde159148` / `0xf99df3d4` (`0xfcd61b25…`), `0xd6febde8`, `0xcce7ec13` — `ForeignVenue`. `0x0c307f76` (DAG aggregator) — `NoPoolInCalldata`. `0xf85f8e41`, `0x686399cb`, `0x75154d70` — `LaunchWithoutPool`. `0x1dcd4dad` — `Unpinned` (per-tx delegatecall implementation). `0x414bf389` on `0x56b2e2ee…` — `NoFactoryMatch` (Pancake-style pool, factory `0xEce6…`, init hash unknown). `0x549299b8` (two bot routers) — **Exact**: steps ABI recovered, V3 pools CREATE2 on the main factory. `0x3593564c` on UR2 `0x53bf6b06…` — **Exact** via `UrVenue`.

### 8.3 547dd6 `0x97ccdbea…` / `0x6e2a35a7…` (17)

Same procedure as 8.2. Own arm if they are routers; ignore with evidence if not.

### 8.4 80c9 tail arms (`0x549299b8`, `0x786b220c`, `0xcce7ec13`, `0x1dcd4dad`, launch)

Plan Task 7/9 stand, amended by §4: `0xcce7ec13` "still Exact with fee 10000 if CREATE2 missing" is **withdrawn** — no pool match → `KnownUnadapted`. Each gets oracle fixtures.

---

## 9. Procedure for the next router (repeatable)

1. Refresh tapes → census fails on a new selector (or a rostered leader's `KnownUnadapted` count rises).
2. `debug_traceTransaction` 3–5 samples; pin ABI or grammar; identify inner venues and pool sources.
3. Write the arm: strict parse, fail closed, §4 rules. Unit fixtures from the tape.
4. Receipt-oracle fixtures for every fixture tx. Simulation gate on the arm's Exact rows.
5. Census green on every tape. `cargo test -p mirror` green incl. e90c golden.
6. Docker aarch64 from the dirty tree (Direct hunks stay). File-copy detect only, backup named. Verify sha, services, book.
7. Shadow one live `WouldFire` on the new arm before arming size.

If step 2 shows a venue the swapper cannot execute, the arm ships as `KnownUnadapted(<reason>)` with the count visible in the census, and a swapper change is specced separately (as §7 is).

---

## 10. Error handling

| Case | Behaviour |
|--|--|
| `0x08c1284c` header byte mismatch / unknown opcode / leftover bytes | `None` + `unadapted(unknown_op)` → `Skip(KnownUnadapted)`; taped with the offending opcode |
| Inline V3/V2 pool does not CREATE2-match any known factory | `None` + `unadapted(no_factory_match)`; taped with the pool address so a new factory can be added deliberately |
| Route contains a curve hop and `swapper_caps.pons_curve == false` | `None` + `unadapted(curve_hop_b1)` |
| Token cross-check (`addr[1]` vs last hop out) fails | `None` + `unadapted(token_mismatch)` |
| Receipt oracle mismatch on any Exact | test failure, named hash; fix the arm, never the oracle |
| Simulation gate revert other than `Slippage` | no file-copy |
| New selector on a rostered tape | census panic; add an arm; never widen ignore |
| Kind-3 hop on a curve failing the three `require`s | swapper revert (`BrokenPath` or new `NotPonsCurve`) — atomic |

---

## 11. Testing summary

| Layer | Test |
|--|--|
| Grammar | header parse 100% corpus; ops parse 100% corpus to EOF; named fixtures: live revert `e2a4…` (3 hops, last curve, token `adb00d…687a`), `ca16…` (2 V3 hops, token `e8f034e2…`), one V4 meme-hook buy, one native curve buy, one curve sell, `0x0500…`/`0x0200…` windows never a token |
| Oracle | every Exact on every tape vs `testdata/receipts/*.jsonl`; stratified ≥ 200 Sigma rows |
| Census | one per tape; pinned counts; new-selector panic; e90c `ur == 2420` unchanged |
| Encode | every Exact `encode_buy` ok; sells `encode_sell` via `Position` literal from `fire.rs` |
| Speed | detect over all tapes < 10 µs/tx release |
| Guards | `fire_path_production_has_no_rpc_or_provider` includes `sigma_grammar.rs`, `v2_router.rs`, rewritten `misc_swap.rs`; `packed_router_0x55c20f86_has_no_decoder` inverted to `is_sigma` |
| B2 contract | forge fork tests: live-revert route, native curve buy, curve sell, malicious `curve()` reverts, V4→curve boundary `take()` |
| B2 rollout | simulation gate against the new swapper address before flipping `swapper_caps.pons_curve` |

---

## 12. Plan decomposition and rollout

**One plan, three phases, one release** (amended 2026-08-28 — shipping B1 alone would re-arm 2fd1 at under half his flow):

1. **Phase 1 — B1-core** — §4.1 plumbing, §5 grammar + §5.5 pinning, §6 oracle + `mirror-encode` + simulation + census for every tape. Checkpoint: suite green; an optional detect-only shadow copy is allowed, **2fd1 stays disarmed**.
2. **Phase 2 — arms** — §8.1 V2 router, §8.2/8.3 misc rewrite with the traced outcomes, §8.4 80c9 tail, UR2. Census `pending` lists empty. Simulation gate on the new Exact classes.
3. **Phase 3 — B2** — §7 contract (+ `_swapCp` fix) + forge fork tests → Rust caps + kind-3 hops in Sigma/x39 → tape refresh + final pins under both caps settings → deploy new swapper from the fire EOA → simulation gate against the **new** address (state-override balance) → **cutover**: stop detect, sweep every open position's token + WETH + native from the old swapper to the new (`sweepToken`/`sweepEth`, same owner), set `MIRROR_SWAPPER` + `MIRROR_SWAPPER_PONS_CURVE=1`, install the binary, start, sidecar reconciles balances at the new address, shadow one curve `WouldFire` → **operator re-arms 2fd1**.

Rollback: detect binary `pre-b2` back with caps off (phase-2 behaviour); swapper address back **only after** sweeping the assets back. The old contract stays deployed; nothing on-chain needs undoing.

---

## 13. Out of scope

Desk A. BlockRazor Transaction Sending. `0x694F…`. Sizes for e90c/547dd6. x39 inners Virtuals `0xd4ccbfa3…`, Flap `0x26605f32…`, curve `0x46ad6f53…` (each gets §9 later; `7ed` is in B2). Graduated-curve exit fallback (follow-up). Committing/pushing (operator asks). Merging venue IDs.
