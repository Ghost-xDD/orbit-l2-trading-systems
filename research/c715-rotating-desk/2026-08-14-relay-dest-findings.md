# Relay hopper dest — how to catch it

Date: 2026-08-14  
Status: **specced** — rotating-desk spec §7.3–7.4 and plan Task 12. Not a sticky `b817` pointer.  
Parent: [`2026-08-13-findings.md`](./2026-08-13-findings.md), spec §7.4  
Why: `decode_relay_dest` always-`None` misses Relay-funded first hops, including NOOT `2b69` (772k). Dest is not in `depositNative` calldata. This note is the on-chain + docs reconstruction of a reliable catch.

Do not mix desks. Do not spray-arm `f70d` recips.

---

## Verdict

Watching the **Robinhood operator** call Relay Depository will never see these hopper funds. They do not originate on RH.

The desk bridges **Base → Robinhood** through Relay’s public UI (`referrer: relay.link`):

1. Base EOA `b817` `depositNative` to Relay Depository on **chain 8453** (~0.70–0.72 ETH).
2. ~1 second later, solver `f70d` pays the hopper on **chain 4663**.
3. Hopper Instant CREATE is **+4 min** (`a037`) to **+42 min** (`e220`) later — enough time to arm after the fill.
4. Hopper leftover later Relays **RH → Base** back into `b817` (then the next hopper is funded from that inbound).

Published ABI (`depositNative(address depositor, bytes32 id)`) has **no destination wallet**. The dest lives in Relay’s intent record. `GET https://api.relay.link/requests/v2?user=0xb817…` and `?hash=<fillTx>` both return `user` + `recipient`.

`GET /requests/v2` is deprecated (sunset **2026-11-24**). Production should use `GET /requests/v3` + `x-api-key`. v2 still returned these historical intents unauthenticated on 2026-08-14.

---

## Why RH operator→Relay is a dead sensor

| What we watched | What actually happened |
|-----------------|------------------------|
| current operator / treasury `to ==` RH Relay Depository | **zero** Relay requests with `user ∈ {c715, 696a, 62a8}` |
| decode dest from `depositNative` calldata | first ABI arg is **depositor** (credited sender), second is opaque `orderId` |
| stealth-pending | honest log, never an arm |

Official docs: [EVM Depository](https://docs.relay.link/references/protocol/contracts/evm-depository) — `depositor` credits the deposit; dest is the solver fill, not calldata. [How it works](https://docs.relay.link/references/protocol/how-it-works): user deposits on origin, solver fills on dest from own capital (`f70d`).

RH `depositNative` from hoppers **does** exist — that is leftover **leaving** RH (to Base `b817` or Solana), not a new hopper inbound.

---

## Proven intents (Relay API, 2026-08-14)

Relay user `0xb8174010b74f2f4718fA1F9a3142Ecb56909678F` (Base EOA, not a contract). 7 Base txs in Blockscout — this is the whole tape, not a truncated page.

| When (UTC) | Origin | Dest | Amount in / out | Role |
|------------|--------|------|-----------------|------|
| Aug 12 11:06:51 | RH `6ab5` `depositNative` 1.057 ETH | Base `b817` (fill from `f70d`) | leftover **seeds** the Base pointer | after LiFi hopper `6ab5` |
| Aug 12 11:08:04 | Base `b817` `depositNative` **0.70** ETH tx `0x17589c2c…` | RH `a037` fill `0x087e45a0…` from `f70d` 0.69985 ETH | **hopper fund** — Instant +4 min, NOOT `2b69` **772k** | |
| Aug 12 11:09:51 | Base `b817` LiFi Mayan | Solana sink | 0.33 ETH | not a hopper |
| Aug 13 17:34:13 | RH `a037` `depositNative` **1.00** ETH | Base `b817` fill 0.999 ETH | leftover recycle | findings’ “0.221 → `696a`” is a **second**, smaller native leftover — bulk went to `b817` |
| Aug 13 17:41:58 | Base `b817` `depositNative` 0.30 ETH | Solana `HEd6xNAt6ja9MdYYZpnfzcfStfx5xMR7yCV4d8H8fyG6` | sink | same Solana as `4021` / `169c` / `788423` leftover |
| Aug 13 17:42:51 | Base `b817` `depositNative` **0.7236** ETH tx `0xb8f09321…` | RH `e220` fill `0x0d8f0d69…` from `f70d` 0.7235 ETH | **hopper fund** — Instant +42 min, FLOKI | fill − deposit = **1 s** |

`e220` → `c92f` 1.194 ETH at 20:00:44Z is a **same-chain native** send on RH (already leftover-arm). Relay API also indexed it (`referrer: relay.link`, `protocol: null`, `inTxs.to = c92f`). Native leftover arm is the right sensor **once `e220` is hot**. `c92f` → `c512` 0.608 ETH at 22:06Z continues that daisy-chain.

HOLLUP-era hoppers (`4021`, `169c`, `788423`) used Relay only as **exit to Solana**, not as inbound fund. Inbound Relay is the **NOOT/FLOKI** mode.

---

## API that actually returns dest

Live checks (unauthenticated v2, 2026-08-14):

| Query | Result |
|-------|--------|
| `user=0xb817…` | 5 requests: both hopper funds + Solana + leftover-ins |
| `user=0xa037…` | inbound (user=`b817`, recipient=`a037`) **and** leftover-out |
| `hash=<RH fill tx>` | **exact** request (`e220` fill `0x0d8f0d69…` → user=`b817`, recipient=`e220`) |
| `hash=<Base deposit tx>` | same request |
| `fillTxHash=` / `depositTxHash=` / `recipient=` | **broken on v2** — returns unrelated recent global traffic. Do not use. |
| `user=c715` / `696a` / `62a8` | empty |
| `GET /requests/v3` without `x-api-key` | 400 required header |
| Webhooks / WS `request.status.updated` | keyed to **your** API-key quotes or a known `requestId`. Their UI quotes (`referrer: relay.link`) will **not** hit our webhook. Cannot subscribe-by-user. |

v3 `user` filter is documented as sender **or deposit-address depositor** (not recipient). v2 `user` matched **sender or recipient** (that is how `user=a037` found the inbound). For production v3, poll `user=<relay_pointer>` (the Base funder) and/or `hash=<fill>`. Confirm `recipient` filter on v3 before relying on it.

Robinhood **is** a public Relay chain (`GET /chains` id `4663`, `depositEnabled: true`). No `privateChainsToInclude` needed.

Rate limits (docs): v2 shares a low bucket and is being throttled from 2026-09-01. Polling `user=b817` once every few seconds is cheap. Hash-looking-up **every** `f70d` out is not — `f70d` sprays. If using fill-hash, gate on **0.5–1.2 ETH** first.

---

## What is `b817`?

Not treasury, not RH operator, not `f70d`.

- Base EOA. First inbound = `6ab5` leftover via Relay (Aug 12 11:06Z). Then immediately funds `a037`.
- Recapitalized by hopper leftover returning RH→Base (`a037` 1 ETH Aug 13 17:34Z), then funds `e220` eight minutes later.
- Also bridges dust to a **Solana sink** `HEd6xNAt6ja9…fyG6` (same dest as HOLLUP hopper leftover).
- Uses public Relay UI, not a private integrator key.

It is a **cross-chain leftover recycler**. It will rotate the same way RH pointers rotate. Seeding `b817` catches the current mode; promoting the dest of hopper `depositNative` when `currencyOut.chainId == 8453` (or a new EOA) is how the next Base pointer is learned — **after** a hopper is already armed.

Bootstrap problem: the **first** Base pointer was seeded by LiFi hopper `6ab5`. Miss LiFi and miss that seed. Miss the seed and miss `a037` (the 772k). LiFi `BridgeData.receiver` / Permit2Proxy unwrap is still required for that first hop; Relay API does not replace it.

---

## Timing vs Instant (why this is catchable)

```
Base depositNative  ──────── 1s ──────── RH f70d fill  ── +4 to +42 min ── Instant CREATE
     dest in Relay API now                    hopper has ETH                 we must already be armed
```

`a037` Instant was +4 min after fill. One HTTP lookup on the fill (or a 2s poll of `user=b817`) is in time. Leftover-back to `b817` is **hours to a day later** and does **not** save the first Instant.

Leftover daisy-chain on RH (`e220` → `c92f` → `c512` → `a999`) only runs if the Relay-funded first hopper was armed.

---

## Rejected catches

| Idea | Why not |
|------|---------|
| Spray-arm every `f70d` 0.5–1.2 ETH recip | Spec forbids. `f70d` pays hundreds of unrelated wallets in the same size band. |
| Decode `orderId` as dest | Opaque bytes32; Hub order address is **not** derived from `orderId` alone ([for-apps](https://docs.relay.link/references/protocol/guides/for-apps)). |
| Arm `depositor` from calldata | That is the sender (`b817` or the hopper leaving), not the RH hopper. |
| Factory-wide Instant 0.1323 | Spec forbids. 854 other deployers. |
| Relay webhooks | Only our quotes. Their `relay.link` UI traffic never hits us. |
| Dest-chain `CallRequest.execute` | Fill is a native transfer from `f70d` to the hopper, not a Depository `execute` on RH. |

---

## Approaches (for spec, not built)

**A — Relay pointer + API poll (recommended).** New pointer `relay_funder` seeded to `b817`. Off the detect hot path, poll `GET /requests/v3?user=<pointer>` (v2 until key exists). Arm `recipient` when `currencyOut.chainId == 4663`, amount in hopper band 0.5–1.2 ETH, dest not never-arm. Promote pointer when an armed hopper’s Relay leftover dest is a fresh Base EOA. Hash-lookup `?hash=<tx>` on RH `f70d` fills in-band as a lag backup. Needs a Relay API key before Nov 2026.

**B — RH-only fill-hash.** No Base pointer. On every `f70d` → EOA 0.5–1.2 ETH, `GET ?hash=`. Arm iff `user ==` known funder set (start with `b817`; grow from leftover dests). More 429 risk; same dest data. Still need a seed set or you cannot distinguish desk fills from strangers.

**C — Base WS on `b817` `depositNative`.** Dest still missing from calldata → still hit the API. Extra chain feed for no extra dest info. Only useful as a wake-up to poll sooner.

Recommendation: **A**, with LiFi dest decode still in scope so `6ab5`-class hops can seed the next `relay_funder`. Paste-and-arm remains the manual escape if the Base pointer rotates before leftover promote.

---

## Addresses (this note)

```text
RELAY_FUNDER_B817 = 0xb8174010b74f2f4718fA1F9a3142Ecb56909678F   # Base, current
SOLANA_SINK       = HEd6xNAt6ja9MdYYZpnfzcfStfx5xMR7yCV4d8H8fyG6
A037_FILL         = 0x087e45a0f54bb845d2e61cd6d60ae3c14a5e2e015e9bd3f309c2202ae70929c6
E220_FILL         = 0x0d8f0d69841e7e3c54705540a4276d1be5963ab45c4975cd3d82e42ef30a57a7
E220_DEPOSIT_BASE = 0xb8f09321403a72c2d93b9020ddeef321fa06e244148005e1e51032b9ce65fa98
C512              = 0xc512930E2Ec208D7325dFE3d5b52E89e9f2AeD02   # leftover from c92f
```

Snapshot of `user=b817` compact records: [`relay_b817_requests.json`](./relay_b817_requests.json).

---

## Docs read

- https://docs.relay.link/references/protocol/contracts/evm-depository
- https://docs.relay.link/references/protocol/how-it-works
- https://docs.relay.link/references/protocol/guides/for-apps
- https://docs.relay.link/references/api/get-requests (v3)
- https://docs.relay.link/references/api/get-requests-v2 (deprecated)
- https://docs.relay.link/references/api/api-keys
- https://docs.relay.link/references/api/api_guides/webhooks
- https://docs.relay.link/references/api/api_guides/websockets
- https://docs.relay.link/references/api/api_guides/transaction-indexing
- https://docs.relay.link/how-relay-works
- LiFi `BridgeData.receiver` / Permit2Proxy — still the inbound path for `6ab5`, not Relay
