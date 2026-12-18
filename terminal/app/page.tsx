import { latestScanner, FilterValue } from "@/lib/db";
import { ScannerTable } from "@/components/ScannerTable";

export const dynamic = "force-dynamic";

const PAGE_SIZE = 25;

type Props = { searchParams: Promise<{ page?: string; filter?: string }> };

export default async function Home({ searchParams }: Props) {
  const { page: pageStr, filter: filterStr } = await searchParams;
  const page = Math.max(1, parseInt(pageStr ?? "1") || 1);
  const filter = (["all", "passed", "rejected", "pending", "copytrade"].includes(filterStr ?? "")
    ? filterStr
    : "all") as FilterValue;

  const result = await latestScanner(page, PAGE_SIZE, filter);
  const totalPages = Math.max(1, Math.ceil(result.total / PAGE_SIZE));

  return (
    <main className="container">
      <header className="site-header">
        <div className="site-title">
          <span className="dot green" />
          Robinhood Chain Radar
        </div>
        <div className="site-subtitle">Live memecoin discovery terminal · last 24 hours</div>
      </header>

      <div className="stats-bar">
        <div className="stat">
          <div className="stat-label">Detected</div>
          <div className="stat-value">{result.passed + result.rejected + result.pending}</div>
        </div>
        <div className="stat">
          <div className="stat-label">Passed gate</div>
          <div className="stat-value green">{result.passed}</div>
        </div>
        <div className="stat">
          <div className="stat-label">Rejected</div>
          <div className="stat-value red">{result.rejected}</div>
        </div>
        <div className="stat">
          <div className="stat-label">Pending</div>
          <div className="stat-value yellow">{result.pending}</div>
        </div>
        <div className="stat">
          <div className="stat-label">Pass rate</div>
          <div className="stat-value">
            {result.passed + result.rejected > 0
              ? `${Math.round((result.passed / (result.passed + result.rejected)) * 100)}%`
              : "—"}
          </div>
        </div>
        {/* Copytrade-resolved launches never go through the gate/scorer
            above (see `Store::list_leader_trades`'s doc comment on why —
            `resolve_launch` synthesizes these rows), so they're broken out
            here rather than silently inflating "Pending". */}
        <div className="stat">
          <div className="stat-label">Copytrade</div>
          <div className="stat-value">{result.copytrade}</div>
        </div>
      </div>

      <ScannerTable
        rows={result.rows}
        page={page}
        totalPages={totalPages}
        total={result.total}
        filter={filter}
        pageSize={PAGE_SIZE}
      />
    </main>
  );
}
