import { leaderScoreboard, copyMissReasons } from "@/lib/db";
import { getEthUsdPrice } from "@/lib/price";
import { LeaderScoreboard } from "@/components/LeaderScoreboard";

export const dynamic = "force-dynamic";

export default async function LeadersPage() {
  const [rows, missReasons, ethUsd] = await Promise.all([
    leaderScoreboard(),
    copyMissReasons(),
    getEthUsdPrice(),
  ]);

  return (
    <main className="container">
      <header className="site-header">
        <div className="site-title">
          <span className="dot green" />
          Robinhood Chain Radar
        </div>
        <div className="site-subtitle">Leaders · is each one making us money, at what size</div>
      </header>

      <LeaderScoreboard rows={rows} missReasons={missReasons} ethUsd={ethUsd} />
    </main>
  );
}
