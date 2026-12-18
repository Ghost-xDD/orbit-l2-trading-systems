import { copyLatencyTelemetry, LatencyWindow } from "@/lib/db";
import { LatencyView } from "@/components/LatencyView";

export const dynamic = "force-dynamic";

type Props = { searchParams: Promise<{ window?: string }> };

export default async function LatencyPage({ searchParams }: Props) {
  const { window: windowStr } = await searchParams;
  const window = (windowStr === "7d" ? "7d" : "24h") as LatencyWindow;
  const data = await copyLatencyTelemetry(window);

  return (
    <main className="container">
      <header className="site-header">
        <div className="site-title">
          <span className="dot green" />
          Robinhood Chain Radar
        </div>
        <div className="site-subtitle">
          Latency · feed vs alchemy, timing percentiles, buy slippage
        </div>
      </header>

      <LatencyView data={data} window={window} />
    </main>
  );
}
