import { CopyMissReason, LeaderScoreboardRow } from "@/lib/db";
import { formatUsd, wethToUsd } from "@/lib/price";

function shortAddress(address: string): string {
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}

function gmgnLeaderUrl(address: string): string {
  return `https://gmgn.ai/robinhood/address/${address.toLowerCase()}`;
}

function fmtWeth(v: number): string {
  const sign = v > 0 ? "+" : "";
  return `${sign}${v.toFixed(4)} WETH`;
}

/** Same muted USD tag as ExecutorView — renders nothing while ETH/USD is unknown. */
function UsdTag({ weth, ethUsd }: { weth: number; ethUsd: number | null }) {
  const usd = wethToUsd(weth, ethUsd);
  if (usd == null) return null;
  return <span className="usd-tag">{formatUsd(usd)}</span>;
}

function WethWithUsd({ weth, ethUsd, signed = false }: { weth: number; ethUsd: number | null; signed?: boolean }) {
  return (
    <>
      {signed ? fmtWeth(weth) : `${weth.toFixed(4)} WETH`}
      <UsdTag weth={weth} ethUsd={ethUsd} />
    </>
  );
}

function pnlClass(v: number): string {
  return v > 0 ? "green" : v < 0 ? "red" : "";
}

function pct(numerator: number, denominator: number): string {
  if (denominator === 0) return "—";
  return `${Math.round((numerator / denominator) * 100)}%`;
}

function fmtLatency(ms: number | null): string {
  if (ms == null) return "—";
  return ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
}

function fmtBps(v: number | null): string {
  return v == null ? "—" : `${v >= 0 ? "+" : ""}${Math.round(v)} bps`;
}

/** The P1 leader scoreboard (2026-07-26 dashboard redesign plan) — "is this
 * leader making us money, at what size", the view that previously required
 * ad-hoc SQL against prod. Server-rendered from `leaderScoreboard()`/
 * `copyMissReasons()`; no client polling, refreshed on page load like the
 * Scanner tab. */
export function LeaderScoreboard({
  rows,
  missReasons,
  ethUsd,
}: {
  rows: LeaderScoreboardRow[];
  missReasons: CopyMissReason[];
  ethUsd: number | null;
}) {
  const enabledRows = rows.filter((r) => r.enabled);
  const funnel = enabledRows.reduce(
    (acc, r) => ({
      seen: acc.seen + r.seen_7d,
      actionable: acc.actionable + r.actionable_7d,
      copied: acc.copied + r.copied_7d,
      filled: acc.filled + r.filled_7d,
    }),
    { seen: 0, actionable: 0, copied: 0, filled: 0 },
  );

  return (
    <div className="leader-scoreboard">
      <div className="section-subtitle">Copy funnel — enabled leaders, last 7 days</div>
      <div className="stats-bar">
        <div className="stat">
          <div className="stat-label">Seen</div>
          <div className="stat-value">{funnel.seen}</div>
        </div>
        <div className="stat">
          <div className="stat-label">Actionable</div>
          <div className="stat-value">{funnel.actionable}</div>
          <div className="leaders-addr">{pct(funnel.actionable, funnel.seen)} of seen</div>
        </div>
        <div className="stat">
          <div className="stat-label">Copied</div>
          <div className="stat-value">{funnel.copied}</div>
          <div className="leaders-addr">{pct(funnel.copied, funnel.actionable)} of actionable</div>
        </div>
        <div className="stat">
          <div className="stat-label">Filled</div>
          <div className="stat-value green">{funnel.filled}</div>
          <div className="leaders-addr">{pct(funnel.filled, funnel.seen)} of seen</div>
        </div>
      </div>

      {missReasons.length > 0 && (
        <div className="copy-miss-reasons">
          <span className="leaders-addr">Top miss reasons (7d): </span>
          {missReasons.map((r) => (
            <span key={r.gate_reason} className="badge badge-muted" title={`${r.n} occurrences`}>
              {r.gate_reason} · {r.n}
            </span>
          ))}
        </div>
      )}

      <div className="section-subtitle" style={{ marginTop: 20 }}>
        Leader scoreboard{rows.length ? ` (${rows.length})` : ""}
      </div>
      <div className="table-wrap leaders-table">
        <table>
          <thead>
            <tr>
              <th>Leader</th>
              <th>Status</th>
              <th>Size</th>
              <th>Copy rate (7d)</th>
              <th>Open / deployed</th>
              <th>Win rate (all)</th>
              <th>PnL 24h</th>
              <th>PnL 7d</th>
              <th>PnL all</th>
              <th>Avg slippage (7d)</th>
              <th>Median latency (7d)</th>
              <th>Live / paper</th>
            </tr>
          </thead>
          <tbody>
            {rows.length === 0 ? (
              <tr>
                <td colSpan={12}>
                  <div className="empty compact">No leaders in the roster yet.</div>
                </td>
              </tr>
            ) : (
              rows.map((r) => (
                <tr key={r.address}>
                  <td>
                    <a
                      href={gmgnLeaderUrl(r.address)}
                      target="_blank"
                      rel="noopener noreferrer"
                      title="Open GMGN profile"
                    >
                      {r.handle}
                    </a>
                    <div className="mono leaders-addr">
                      <a
                        href={gmgnLeaderUrl(r.address)}
                        target="_blank"
                        rel="noopener noreferrer"
                        title={r.address}
                      >
                        {shortAddress(r.address)}
                      </a>
                    </div>
                  </td>
                  <td>
                    <span className={`badge ${r.enabled ? "badge-pass" : "badge-reject"}`}>
                      {r.enabled ? "enabled" : "disabled"}
                    </span>
                    <div className="leaders-addr">{r.exit_mode}</div>
                  </td>
                  <td>
                    <WethWithUsd weth={r.size_weth} ethUsd={ethUsd} />
                  </td>
                  <td title={`${r.filled_7d} filled / ${r.seen_7d} seen`}>{pct(r.filled_7d, r.seen_7d)}</td>
                  <td>
                    {r.open_positions} open
                    <div className="leaders-addr">
                      <WethWithUsd weth={r.capital_deployed_weth} ethUsd={ethUsd} /> deployed
                    </div>
                  </td>
                  <td title={`${r.wins_all} / ${r.closed_all} closed`}>{pct(r.wins_all, r.closed_all)}</td>
                  <td className={pnlClass(r.pnl_24h_weth)}>
                    <WethWithUsd weth={r.pnl_24h_weth} ethUsd={ethUsd} signed />
                  </td>
                  <td className={pnlClass(r.pnl_7d_weth)}>
                    <WethWithUsd weth={r.pnl_7d_weth} ethUsd={ethUsd} signed />
                  </td>
                  <td className={pnlClass(r.pnl_all_weth)}>
                    <WethWithUsd weth={r.pnl_all_weth} ethUsd={ethUsd} signed />
                  </td>
                  <td>{fmtBps(r.avg_slippage_bps)}</td>
                  <td>{fmtLatency(r.median_latency_ms)}</td>
                  <td>
                    {r.live_positions} / {r.paper_positions}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
