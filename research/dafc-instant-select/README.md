# `dafc` Instant select — which prints to enter

**Not a new desk.** Same `dafc` / `79fc` hoppers as [`research/dafc-distributor/`](../dafc-distributor/) and product [`dafc/`](../../dafc/). This folder is **entry selection** for their Instant launches.

Live hopper fire-on-detect copies every Instant create from an armed wallet. On 2026-08-14 hopper `0xeFA2…832` launched 12 tokens: **2 held ~56s, dumped into bids, later ≥30k MC; 10 dumped in 9–38s at ~1× and died.** We bought the rugs (cap-3) and skipped a runner.

Named-hopper expansion (n=35) plus 4-day census (**n=254 Instant / 79 hoppers**): wait-for-bid is **~8%** (cluster 34–38s, not 56s). Dump-then-flow is **~34%**. Spray-die **~50%**. Still-in `N>30` keeps all wait-bid and still buys 13 rugs. T+12 mark-while-still-in is the first bid proxy (15/21 wait-bid, 8 ghost-bid rugs, **misses kekius**). GMGN: **35 prints ≥$30k** — dump-then-flow 15, wait-bid 10. 5m wallets ≠ 30k. `89a9` is 6/7 wait-bid; efa2 is 2/12. No knob.

A 12s “hopper still in” gate would have caught one live miss. It is **not** a general filter (still buys 18–38s rugs; misses dump-then-flow; scalp exits miss the 30k). This research is how to tell wait-for-bid from dump-then-flow from spray-die **before** we spend a slot.

**New chat starts here:** [`docs/2026-08-14-handoff.md`](./docs/2026-08-14-handoff.md)  
**First sample:** [`2026-08-14-findings.md`](./2026-08-14-findings.md) (efa2 n=12 + named n=35 + census n=254)  
**Reproduce:** `python3 discover_hoppers.py --days 4` then `python3 measure_launches.py --named` / `--from-list out/new_launch_list.json`. Bid proxy: `python3 bid_proxy.py`. ATH: `python3 gmgn_ath.py`.  
**Live product context:** [`dafc/docs/2026-08-14-handoff.md`](../../dafc/docs/2026-08-14-handoff.md)

Do **not** ingest Instant industrial hubs (`sniper/`) or `c715` hoppers. Do **not** ship a dashboard knob from this sample.
