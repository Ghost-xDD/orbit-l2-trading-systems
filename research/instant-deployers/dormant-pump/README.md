# Dormant-pump copytrade (LLM brief)

Same Instant/Pons **industrial desk**, second book. Not a new operator. Not the one-off Pons spawn ring.

Live bot: `pump/` (binary `dormant-pump`, dashboard `127.0.0.1:8081`). Act II, August 2026. The binary and the exit modes live in that crate.

```bash
cd research/instant-deployers/dormant-pump
python3 profile_f208.py   # GMGN tape + Blockscout funding → out/f208_profile.json
python3 census.py         # Pons TokenLaunched for the five July-27 creators
python3 refine.py         # real Uniswap pools + parked vs micro-open + Relay births
```

`census.py` then `refine.py` is required: TokenLaunched topic3 is Pons helper `0x1f7d7550`, not the pool.

Do not add these wallets to `sniper/` senders. Instant sniper is T+0 on new Instant launches. This book is a Uniswap `exactInputSingle` on ~16-day-old Pons inventory.

As of 2026-08-13 12:30Z: 182 parked-vintage launches, 24 fat prints by f208, 134 leftover (mostly 0.004 ETH micro-opens at the same T+16.5d clock). No next ≥5 ETH leader drip — f208 still holds 8.84 ETH. Canvas: dormant-pump-inventory.
