# One-off Pons deployer ring

Separate from `research/instant-deployers/cluster-watch`. No shared hubs with the Instant/Pons factory desk (`7E35` / `24f81` / `0eaced` / `5432c5`).

**Capital path (2026-08-13, Act II):** launch ETH is a one-off deployer daisy-chain (prior creator funds the next in T−120s). Persistent wallets `884f` / `8e54` / `b2bf` are the buy side. `0x425ef598` is a Uniswap buy wrapper, not a treasury. See `out/capital_path.json`.

```bash
cd research/oneoff-deployers
python3 decode_425.py
python3 t120_inbound.py          # needs out/884f_tokens.json
python3 shuffle_hop.py
python3 profile_884f.py          # default 884f
python3 profile_884f.py 0x8e54… 8e54_tokens.json
python3 spawn_census.py          # named-set drips — undercounts this desk
```

JSON under `out/` (gitignored).
