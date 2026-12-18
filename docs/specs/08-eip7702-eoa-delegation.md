# Mirror N+1 — fire EOA delegates to the swapper

**Date:** 2026-08-29
**Act:** III (26–30 August 2026). The fire path that week. One type-4 authorization delegates the fire EOA; every live trade after that is a type-2 self-call.
**Status:** Shipped on Desk B. The delegation transaction in §2 was broadcast. Fires go to the fire EOA (`to == fire_eoa`, `value == 0`) against the `MirrorSwapper` implementation. This file does not solve an unknown wrapper.
**Desk:** Ohio Desk B only. Refuse Desk A `<ec2-instance-id>`. Chain Robinhood `4663`.

Never log RPC URLs, keys, `mirror.env` values, feed tokens, or `X-Amz-`. Do not source a local env file into the shell. Do not run a place script from this document.

`N+2` in this file is the fire EOA's account nonce after the delegation transaction. It is not the N+1 block.

---

## 1. Decision

The fire EOA is the account venues settle with. ETH, WETH, USDG, and memes sit on that EOA. The new implementation is the code the EOA runs, and that contract holds nothing.

One new `MirrorSwapper` is deployed by the fire EOA. `owner` is that EOA. `poolManager` is `0x8366a39CC670B4001A1121B8F6A443A643e40951`. A single type-4 transaction delegates the EOA at that implementation. The code written is `0xef0100 || implementation`.

Fires in that mode stay EIP-1559. `to` is the fire EOA. Calldata is `execute` or `executeResolve`. `value` is 0. `sign_call` stays a type-2 signer. One nonce per fire. §4 is the gate that turns the mode on. Gas is reserved from the same ETH the buy spends, so `amountIn` stays a sized value.

During the call, `address(this)`, `msg.sender`, and `tx.origin` are the fire EOA. `onlyOwner` passes on that self-call. Any other caller reverts `NotOwner`.

The live quote-bridge bytecode is the wrong delegation target. Its `_deliver` sends the meme to `owner`, and its `_pull` adds the owner's balance on top of `address(this)`. Those are the same account here, so a max sell double-counts, and a token that rejects a self-transfer reverts the buy.

Venues see `extcodesize` 23 on the EOA for as long as the delegation is set. A `tx.origin == msg.sender` check passes.

## 2. Delegation transaction

Sent once, by the operator, while detect is stopped. It carries no swap. Calldata is empty. `to` is the fire EOA. `value` is 0.

The chain accepts the transaction at nonce `N`, then bumps the account to `N+1`, then applies the authorization. The authorization is valid only with nonce `N+1`, and applying it bumps the account to `N+2`. The next fire uses `N+2`.

The authorization list is not attached to a fire. A reverted fire would still leave the delegation in place and would spend the extra nonce. Clearing the delegation later is the same kind of transaction: authorization address `0x0`, nonce moves by two again.

Alloy 0.3 already has `TxEip7702` and `SignedAuthorization`. The hot path does not use them.

## 3. Delegated code

Hop arms stay: kinds 0, 1, 2, and 3. The pool-manager unlock, the V3 callback, and `_coverQuote` stay. `_coverQuote` spends and receives on `address(this)`.

`_deliver` and `_pull` are removed from `execute`, from `executeResolve`, and from `forward`. A buy already increases `address(this)`. The curve hop already passes `address(this)` as recipient. The V4 `take` already pays `address(this)`. Quote output stays there too.

A sell spends `address(this)`. `amountIn == type(uint256).max` on a non-funding hop 0 reads that balance once. `executeResolve` picks the first candidate that account holds.

`forward` remains in the source. Detect does not call it. `patched_copy` stays off.

`validation/script/DeployMirror.s.sol` deploys this bytecode from the fire EOA. The implementation is left empty.

## 4. What detect signs

`MIRROR_SWAPPER` stays the live contract. It is the fallback call target and the fallback funding account.

`MIRROR_DELEGATE` is the implementation address. Unset means the process never self-calls.

At process start, before the fire loop, one `eth_getCode` of the fire EOA:

| Code | Mode |
|--|--|
| `MIRROR_DELEGATE` unset | Live swapper, as today |
| Read fails | Live swapper |
| Code is not `0xef0100 \|\| MIRROR_DELEGATE` | Live swapper |
| Code matches | Self-call |

The read is not repeated on the fire loop. A fire signed to the EOA while the code is empty is a plain transfer: `value` 0 succeeds, a nonce is spent, and nothing swaps.

In self-call mode, `EncodeCtx.swapper` passed to `encode_execute`, `encode_sell`, and the resolve encoders is the fire EOA. `Call.to` is that address. `value` stays 0. `recipient` is already the fire EOA. Gas limits stay.

`prepare_sell` does not return `InFlight` for an unapproved token when `Call.to` is the fire EOA. `queue_eoa_inventory` does not run for that fill. There is no `token.approve(swapper)` and no leftover sweep. Our hops transfer from `address(this)`. This design does not approve a curve, Permit2, or GMGN.

`snapshot_funding` in self-call mode reads ETH, WETH, and USDG on the fire EOA. `eoa_wei` and `swapper_wei` are both that ETH balance. `weth` and `usdg` are the EOA's balances, so `weth_total` is the EOA's WETH plus the EOA's ETH. A balance on the live swapper is not part of the bag and not part of the float.

Boot already sets the wallet nonce from `pending_nonce` when that read succeeds. Detect is started only after the delegation is mined, so the read is `N+2`. In self-call mode, a boot that cannot read the pending nonce does not arm. A successful chain read wins over `MIRROR_NONCE`. The book is not hand-edited while detect is running.

Hop building, size, min-out, and the N+1 block stay as they are.

## 5. Cutover

The desk stays paused. `patched_copy` stays off.

1. Deploy the implementation from the fire EOA. It holds nothing.
2. On the live swapper, sweep ETH, WETH, USDG, and any meme still sitting there to the fire EOA. Open bags should already be on the EOA. This uses the live contract, before the delegation exists.
3. Send the delegation transaction in §2. Wait until it is mined.
4. Start detect with `MIRROR_DELEGATE` set to that implementation. The startup code read and the pending-nonce read are the gate. Fires stay on the live swapper until the code matches.

The fork gate runs before step 3. A delegated EOA buys through a curve and through a V4 hop. `extcodesize` of the EOA is 23. A revert there stops the cutover. If the sequencer rejects the type-4 transaction, the code stays empty and the fire path stays on the live swapper.

## 6. Rollback

A type-4 transaction with authorization address `0x0` clears the code and moves the nonce by two. Balances stay on the EOA. Restoring the old path means sweeping those balances back onto the live swapper, unsetting `MIRROR_DELEGATE`, and starting detect. Fires are signed at the live contract again.

A `Slippage` revert rolls the swap back and leaves an existing delegation in place. A hop that reverts because a venue rejects code is a failed fire. That transaction does not fall back to the live swapper.

## 7. Tests

Foundry, on the contract as a contract. `address(this)` and `owner` are the same account only in the fork test.

- `MirrorSwapper.t.sol`, `MirrorSwapperCurve.t.sol`, `MirrorSwapperResolve.t.sol`: a buy leaves the meme on the contract, a sell spends that balance, quote stays on the contract. `uint256.max` reads the balance once. No `transfer` to `owner`, no `transferFrom`. `onlyOwner` rejects a stranger.
- `MirrorSwapperDelivery.t.sol` is deleted with `_deliver` and `_pull`.
- `MirrorSwapperForward.t.sol`: `forward` does not transfer to `owner`.

Fork, before any cutover:

- Delegate an EOA at the new implementation and self-call `execute`. The pool's `msg.sender` is the EOA. The meme and the quote are balances of the EOA. `extcodesize` is 23. One curve buy and one V4 hop.
- A second type-4 transaction with authorization address `0x0` clears the code. The account nonce is two higher than it was before that transaction.
- After the delegation transaction is included, `pending_nonce` is two past that transaction's nonce.

`cargo test --lib` in `mirror/`:

- The delegation builder signs an authorization nonce equal to the transaction nonce plus one.
- `execute` and `executeResolve` set `Call.to` to the fire EOA and `value` to 0 when delegated. `sign_call` still produces EIP-1559.
- A sell with `to` equal to the fire EOA is signed while `token_approved` is false.
- `queue_eoa_inventory` does not run for that fill.
- `snapshot_funding` reads ETH, WETH, and USDG on the EOA in self-call mode.
- Startup with `MIRROR_DELEGATE` unset, a failed code read, or a code mismatch keeps `Call.to` on `MIRROR_SWAPPER`.

## 8. Out of scope

Unknown wrappers and a token-to-pool index. Patched `forward`. Approving a third-party router. A new hop kind. Desk A. The one-time delegation in §2 was broadcast during this week; it is not an open work item.

## 9. Do not

- Do not delegate the live quote-bridge contract.
- Do not put an authorization list on a fire.
- Do not read code on the fire loop.
- Do not hand-edit `next_nonce` while detect is running.
- Do not start detect in self-call mode before the delegation is mined.
- Do not treat `N+2` as a block number.
