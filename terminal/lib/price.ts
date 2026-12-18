/**
 * ETH/USD spot price for converting WETH-denominated dashboard figures into a
 * human dollar equivalent. WETH is treated as 1:1 with ETH (true by
 * construction — it can only exist by wrapping/unwrapping ETH 1:1).
 *
 * Sources (tried in order, first success wins):
 *   1. CoinGecko public simple-price (no key)
 *   2. Binance public ETHUSDT ticker (no key)
 *
 * Cached in-memory for PRICE_TTL_MS so the dashboard's 2-minute auto-refresh
 * (and any concurrent viewers) doesn't hammer a third-party API. Never
 * throws — a failed fetch just means USD figures don't render this cycle
 * (or fall back to the last known price); the WETH figures (source of truth)
 * are unaffected either way.
 */

const PRICE_TTL_MS = 60_000;
const COINGECKO_URL = "https://api.coingecko.com/api/v3/simple/price?ids=ethereum&vs_currencies=usd";
const BINANCE_URL = "https://api.binance.com/api/v3/ticker/price?symbol=ETHUSDT";

let cached: { price: number; fetchedAt: number } | null = null;

async function fetchCoinGecko(): Promise<number> {
  const res = await fetch(COINGECKO_URL, { cache: "no-store" });
  if (!res.ok) throw new Error(`coingecko returned ${res.status}`);
  const json = (await res.json()) as { ethereum?: { usd?: number } };
  const price = json.ethereum?.usd;
  if (typeof price !== "number" || !Number.isFinite(price) || price <= 0) {
    throw new Error("malformed coingecko response");
  }
  return price;
}

async function fetchBinance(): Promise<number> {
  const res = await fetch(BINANCE_URL, { cache: "no-store" });
  if (!res.ok) throw new Error(`binance returned ${res.status}`);
  const json = (await res.json()) as { price?: string };
  const price = Number(json.price);
  if (!Number.isFinite(price) || price <= 0) throw new Error("malformed binance response");
  return price;
}

export async function getEthUsdPrice(): Promise<number | null> {
  if (cached && Date.now() - cached.fetchedAt < PRICE_TTL_MS) {
    return cached.price;
  }
  const sources: Array<[string, () => Promise<number>]> = [
    ["coingecko", fetchCoinGecko],
    ["binance", fetchBinance],
  ];
  for (const [name, fetchPrice] of sources) {
    try {
      const price = await fetchPrice();
      cached = { price, fetchedAt: Date.now() };
      return price;
    } catch (e) {
      console.error(`getEthUsdPrice ${name} failed`, e);
    }
  }
  // Prefer a stale cached price over nothing — avoids USD figures
  // flickering to "unavailable" on a single transient fetch failure.
  return cached?.price ?? null;
}

/** Convert a WETH/ETH amount to USD, or `null` if no price is available yet. */
export function wethToUsd(weth: number, ethUsdPrice: number | null): number | null {
  if (ethUsdPrice == null) return null;
  return weth * ethUsdPrice;
}

/**
 * `$1,234.56` for amounts ≥ $1000 (with thousands separators), `$12.34` down
 * to $1, and `$0.0234` below $1 — position-sized dollar values are often
 * sub-dollar and would otherwise all round to the meaningless "$0.00".
 * Returns `""` (render nothing) when `value` is `null`, i.e. price unknown.
 */
export function formatUsd(value: number | null): string {
  if (value == null) return "";
  const abs = Math.abs(value);
  const sign = value < 0 ? "-" : "";
  if (abs === 0) return "$0.00";
  if (abs < 1) return `${sign}$${abs.toFixed(4)}`;
  if (abs < 1000) return `${sign}$${abs.toFixed(2)}`;
  return `${sign}$${abs.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}
