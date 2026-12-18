# Sleeper → new-address funding network

Date: 2026-08-14 (live peek 10:52Z)  
Chain: Robinhood (4663)  
Source: Blockscout native ETH from sleeper creators + industrial hubs. Instant/Pons classified from tx methods and CREATE-with-value (~3.66 ETH), not trending.

You do not need trending tokens to find the next sender. Capital leaves through three rails:

| Rail | Address | Watch outs |
|---|---|---|
| Sleeper spinner | `0x8afa869e6fc12a9b93d672cf0b06c87415cac421` | ≥ 3 ETH |
| Industrial treasury | `0x7e353977b5b0b6627c59d51d2337cfa9afa76bd6` | ≥ 8 ETH |
| Working cap | `0x5432c5b33248a2e35b805c2d920d93ed63e68124` | ≥ 2 ETH (often 8+2 split) |

`cluster-watch/roster.json` now includes `8afa`. Next `watch_next.py` run will see sleeper-book identity spins.

---

## Watch now (as of 10:52Z)

### ADD — already firing, or just re-armed with launches today

| Address | Book | Bal | Why |
|---|---|---|---|
| `0x7537f316cbe6157e4cdaf869b7a2992291253999` | sleeper Instant | **8.37 ETH** | Current Instant identity. 4× CREATE @ 3.66 ETH 08:21–08:59Z. Old `8afa` Jul-24 identity, re-armed by pumper `8569` sweeping profits in. |
| `0x20e8b9f2b1567e15efef20a810b4e9ee921fce79` | pump shuttle | **15.65 ETH** | Newest bag. `f017` sent 19.65 at 10:51Z; this wallet sent 4 to `f49356` at 10:52Z. Recycled Jul-21 Pons identity. |

### WATCH — funded, holding, 0 launches this window

| Address | ETH | From | When | Note |
|---|---|---|---|---|
| `0x6f1cc57493141de0cca795a998b08622b9db2e27` | **3.61** | `8afa` | Aug 13 14:14Z | Spare sleeper bag. Same wallet was funded 2.3 Jul 30, swept back Jul 31, re-armed yesterday. 3 txs total. |
| `0xaa89854a44706b4d55430e2246a5ce843a280624` | **36.0** | `5432` | 8 ETH Aug 14 00:56Z | Slow accumulator, not a 1-day sender. Drips Aug 2/7/9/12/14. Almost no outs. Sidecar bag. |
| `0x89fa3b313b75eb49ccf11b199c7f20600cf873a0` | **14.2** | `5432` | 2 ETH Aug 14 00:56Z | Pair of `aa8985`. Zero outs ≥1 ETH. Same drip schedule. |

### Live roles today (do not copytrade the pumper)

| Address | Role | Status |
|---|---|---|
| `0x619b26184ea96b3df7b2da39e36f345876bf03f4` | Industrial V3 pumper (`caf681` exactInputSingle) | Live 10:42Z, 0.7 ETH. Fed 4 ETH bursts by `a88550` and shuttles. |
| `0x8569b6806ac5e569a2cbeba2ef20c99915747279` | Sleeper V3 pumper | Drained. Swept to `7537`. |
| `0xa8855064d7701171dfd50e84752fc0fa226bf5d1` | Industrial Instant/Pons sender | Reloaded 36 ETH 09:01Z, already sprayed + hopped. |
| `0x7e0666203f28ce60af317480e9dd1f13cf5ae2b6` | 13× `launchToken` after 11 ETH from `a88550` | 11-min identity, swept to `ea2e7125`. |
| `0xf49356718ece3cc8cd6fee3d0ba93385d96dc707` | Custom selector `0x784aae23` (289×), still firing 10:43Z | Same desk (see joint below). Empty. |

### Drained this window — do not WATCH

`3a92eb` (sleeper Instant this morning, leftover 4.55 → `e873`), `8fbe8f`, `a38cf0`, `e873`, `ea2e7125`, `f208`, `a37e`, `4df5`, `610e`, `4e75`, `555e45`.

---

## Joint that was missing: 4e75 is this desk

Earlier 30d native ETH from sleeper creators did not show an `8afa`/`7e35` edge to `ecb429`/`4e75`. Live hop-trace found it:

```
3f23d0ae  --12.38 ETH Jul 22-->  7e35 treasury
3f23d0ae  <-->  619b (today's industrial V3 pumper)
619b      --6.13 ETH 10:42Z-->   f017
f017      --4.1 ETH 10:43Z-->    f49356   (4e75's next pumper)
f017      --19.65 ETH 10:51Z-->  20e8b9f2 (newest bag)
```

`2fcbea95` also routed 10 ETH back to roster sibling `4ff6ba2f` (treasury-funded) this morning. Treat `4e75` / `ecb429` / `f49356` / `5af2f44e` as **same operator**, a third venue/selector book, not a copycat.

`f49356` is a **contract**, not an EOA. Deeper pages also show roster seed `777a` sent 15.70 ETH into it, and `a219966b` 6.42 — same desk even without the `3f23` hop. Pumper `8569` swept **26.48 ETH across 4 txs** into `7537`.

`0x784aae23` is their custom call (not Pons `launchToken`, not Instant CREATE). Do not classify it as Instant.

---

## Sleeper path today (parked inventory → Instant → V3 pump → next Instant)

```
8afa     --29.2 ETH 00:55/02:02Z-->  3a92eb
3a92eb   Instant CREATE ×5 @ 3.66 ETH  (to=null)
3a92eb   --4.55 03:44Z-->  e873  (Jul-22 first 8afa identity, recycled)
e873     --4.0  03:44Z-->  8569  (V3 pumper, caf681)
8569     exactInputSingle into caf681 through ~08:50Z
8569     --9.25 + 7.30-->  7537  (Jul-24 8afa identity)
7537     Instant CREATE ×4 @ 3.66 ETH  08:21–08:59Z, still holds 8.37
```

That is the sleeper book: **8afa spins a launcher → leftover funds a V3 pumper → pumper profits re-arm an old 8afa identity as the next Instant sender.** You see the next address on the pumper sweep, not on trending.

`6f1cc5` is the unused spare sitting on 8afa's 3.61 drip. Next sleeper identity if they do not recycle `7537` again.

---

## Industrial path today

```
7e35     --10 ETH 00:47Z-->  8fbe8f  --spray/Pons-->  a38cf0 (22× launchToken) --> drained
7e35     --36 ETH 09:01Z-->  a88550  (re-arm after 35.92 sweep 07:19Z)
a88550   --4 ETH bursts-->   619b    (V3 pumper, live)
a88550   --11 ETH 09:08Z-->  7e0666  (13× launchToken in 11 min)
7e0666   --11.05 09:19Z-->   ea2e    --11.12 09:44Z-->  e246  (shuttle)
5432     --8+2 00:56Z-->     aa8985 / 89fa3b   (holding 36 + 14.2, no launches)
```

`aa8985`/`89fa3b` are **not** the next Instant sender. They have been accumulating since Aug 2 with almost no outs. Treat as parked working-cap, not a firing EOA.

---

## `8afa` identity tape

`0x8afa869e6fc12a9b93d672cf0b06c87415cac421` — born Jul 22 from `24f81` 2 ETH. Balance ~0.09 (pass-through). ~11–25 ETH drip, identity works 1–4 days, sweep back.

| When | Drip ETH | Destination | What happened |
|---|---:|---|---|
| Jul 22 | 9.9 | `e8733123…50e3` | first identity; recycled today as hop |
| Jul 23 | 11.7 / 12.5 | `ddd2b48d` / `555e4547` | |
| Jul 24–25 | 11–12.5 | `da2a330a`, **`7537f316`**, `d089f344`, `099866d0`, `d3af82af` | `7537` is **today's Instant sender** |
| Jul 26 | 13.3 | `b8a02aac` | funded a37e (July 27 inventory) |
| Jul 28–31 | 14–16.6 | `e8b5d97f`, `1225a662`, `1787d68e` | |
| Aug 4 | 18.0 | `376d6330` | 1.2 ETH spam-farm funder — ignore |
| Aug 10 | **25.0** | `e1ac` | roster seed |
| Aug 13 | 14.0 | `5432` | roster working cap |
| Aug 13 | 8.25 | `555e4547` | recycle, empty |
| Aug 13 | 3.61 held | `6f1cc5` | spare |
| Aug 14 00:55–02:02 | **29.2** | `3a92eb` | Instant ×5 this morning, now empty |

Also inbound: `a219966b` (Pons 24d n=481) sent 27 ETH into `8afa` Aug 6–10. `610e` sent 26.3 Aug 13 (sleeper profits home).

---

## July-27 sleeper creators (empty)

They recycled among themselves, then dumped home to `8afa`:

```
a37e  ←→  f208   (15 ETH drips / 110 ETH sweeps)
a37e   →  4df5   7.2
f208   →  4df5   9.5
4df5   →  83b57  8.3
83b57  →  f208   5.0
f208   →  30adf7 3.4  →  610e  2.0
f208   →  610e   8.8
e1ac   →  f208   3.77
610e   →  8afa   26.3  (Aug 13)
```

All of `a37e` / `f208` / `4df5` / `30adf7` / `83b57` / `610e` are dust. Live bag moved to `3a92eb` then `7537`.

`a37e` 1.2 / 0.45 ETH spray is a **spam farm**, not the next identity.

---

## How to find the next one without trending

1. **Sleeper Instant:** `8afa` out ≥ 3 ETH to a non-hub EOA. If it still holds ≥ 1.5 ETH and 0 factory launches → WATCH. If Instant CREATE (~3.66 ETH, `to` empty) or `launchToken` → ADD.
2. **Sleeper pump follow:** the Instant identity's leftover ≥4 ETH out is often the V3 pumper (`exactInputSingle` → `caf681`). The pumper's ≥7 ETH sweep is often the **next Instant identity** (frequently a recycled `8afa` address).
3. **Industrial Instant/Pons:** `7e35` or `5432` out ≥ 8 ETH to a non-hub. Same hold-vs-launch split. Ignore hub-to-hub (`fc00`, `b920`).
4. Ignore 0.45 / 1.2 ETH farms. Ignore spray from a live sender. A known sibling with a top-up and 0 launches is quiet, not next (`555e45` yesterday).

`watch_next.py` now sees (1) because `8afa` is a roster hub. It will **not** automatically follow pumper sweeps (step 2). After an `8afa` identity starts Instant CREATE, peek its ≥4 ETH outs.

---

## Do not

- Add sleeper creators or `f208` / `619b` / `8569` to Instant sniper senders. Pumpers trade V3 `caf681`; they are not CREATE senders.
- Treat `aa8985` / `89fa3b` as about to Instant-launch just because they hold 50 ETH. Two weeks of accumulation, zero launches.
- Page a sender's full spray history.
- Count 10k-launch Pons spam as this ring, even though `5af2f44e` now has a desk edge — membership is still hub-funded EOAs, not the leaderboard.
