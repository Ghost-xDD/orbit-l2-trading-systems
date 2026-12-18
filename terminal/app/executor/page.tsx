import { currentControl, positionsForMode, PositionMode } from "@/lib/db";
import { getLivePrices, getWalletBalance } from "@/lib/core";
import { getEthUsdPrice } from "@/lib/price";
import { ExecutorView } from "@/components/ExecutorView";

export const dynamic = "force-dynamic";

const PAGE_SIZE = 25;

type Props = { searchParams: Promise<{ mode?: string; page?: string }> };

export default async function ExecutorPage({ searchParams }: Props) {
  const { mode: modeStr, page: pageStr } = await searchParams;
  const mode = (modeStr === "paper" ? "paper" : "live") as PositionMode;
  const page = Math.max(1, parseInt(pageStr ?? "1") || 1);

  const [control, balance, result, ethUsd] = await Promise.all([
    currentControl(),
    getWalletBalance(),
    positionsForMode(mode, page, PAGE_SIZE),
    getEthUsdPrice(),
  ]);
  const totalPages = Math.max(1, Math.ceil(result.total / PAGE_SIZE));

  // Live mark-to-market only makes sense for still-open positions, and only
  // for the (<=25) rows on the current page — never the whole table.
  const openTokens = result.rows.filter((p) => p.state !== "closed").map((p) => p.token_address);
  const livePrices = await getLivePrices(openTokens);

  return (
    <main className="container">
      <header className="site-header">
        <div className="site-title">
          <span className="dot green" />
          Robinhood Chain Radar
        </div>
        <div className="site-subtitle">Executor · positions, balance &amp; live PnL</div>
      </header>

      <ExecutorView
        control={control}
        balance={balance}
        mode={mode}
        rows={result.rows}
        stats={result.stats}
        total={result.total}
        page={page}
        totalPages={totalPages}
        pageSize={PAGE_SIZE}
        livePrices={livePrices}
        ethUsd={ethUsd}
      />
    </main>
  );
}
