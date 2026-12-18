# desk-hopper

Fourth operator class on Robinhood. Rotating EOA treasury + daily operator. Not Instant industrial (`sniper/` `:8080`), not dormant-pump (`pump/` `:8081`), not `dafc` distributors (`dafc/` `:8082`).

- Bind: `127.0.0.1:8083`
- Own keys (`HOT_WALLET_KEYS`). Never share a nonce with sniper, pump, or dafc
- Entry A: snipe Instant CREATE / Pons v1 from an armed hopper (or current treasury / operator / smash candidate)
- Leftover daisy-chain arms the next hopper (`e220` → `c92f`)
- Do not ingest this roster into the other three products

## LiFi / Relay catch

Operator LiFi dest is published `BridgeData.receiver` after Permit2Proxy unwrap. Hopper leftover is Relay `GET ?hash=`; Base shuttle dest is `GET ?user=` poll. Operator → Depository stays stealth-pending (no HTTP). Solana sink `HEd6xNAt6ja9MdYYZpnfzcfStfx5xMR7yCV4d8H8fyG6` — do not arm.

Env: `LIFI_PERMIT2_PROXY`, `RELAY_API_URL`, `RELAY_API_KEY` (see `.env.example`).

## Docs

- **Spec (Act II, 13 August 2026):** [`docs/specs/01-rotating-desk-bridge-hopper.md`](../docs/specs/01-rotating-desk-bridge-hopper.md)
- Research: [`research/c715-rotating-desk/`](../research/c715-rotating-desk/)
