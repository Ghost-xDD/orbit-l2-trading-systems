import Link from "next/link";
import {
  CopyLatencyTelemetry,
  LatencySourceStats,
  LatencyWindow,
} from "@/lib/db";

function shortAddress(address: string): string {
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}

function fmtMs(ms: number | null): string {
  if (ms == null) return "—";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function fmtBps(v: number | null): string {
  if (v == null) return "—";
  return `${v >= 0 ? "+" : ""}${Math.round(v)} bps`;
}

function fmtPct(v: number): string {
  return `${v.toFixed(0)}%`;
}

function latencyClass(ms: number | null): string {
  if (ms == null) return "";
  if (ms <= 200) return "green";
  if (ms <= 800) return "yellow";
  return "red";
}

function sourceBadge(source: string): string {
  if (source === "feed") return "badge-pass";
  if (source === "alchemy") return "badge-pending";
  return "badge-reject";
}

function StatCell({ label, value, tone }: { label: string; value: string; tone?: string }) {
  return (
    <div className="stat">
      <div className="stat-label">{label}</div>
      <div className={`stat-value${tone ? ` ${tone}` : ""}`}>{value}</div>
    </div>
  );
}

function TimingRow({ row }: { row: LatencySourceStats }) {
  return (
    <tr>
      <td>
        <span className={`badge ${sourceBadge(row.source)}`}>{row.source}</span>
      </td>
      <td className="mono">{row.n}</td>
      <td className={latencyClass(row.p50_latency_ms)} title="block → detect">
        {fmtMs(row.p50_latency_ms)}
        <span className="latency-p90"> / {fmtMs(row.p90_latency_ms)}</span>
      </td>
      <td className={latencyClass(row.p50_receipt_ms)} title="detect → receipt">
        {fmtMs(row.p50_receipt_ms)}
        <span className="latency-p90"> / {fmtMs(row.p90_receipt_ms)}</span>
      </td>
      <td className={latencyClass(row.p50_sim_ms)} title="detect → sim">
        {fmtMs(row.p50_sim_ms)}
        <span className="latency-p90"> / {fmtMs(row.p90_sim_ms)}</span>
      </td>
      <td className={latencyClass(row.p50_broadcast_ms)} title="detect → broadcast (fast path)">
        {fmtMs(row.p50_broadcast_ms)}
        <span className="latency-p90"> / {fmtMs(row.p90_broadcast_ms)}</span>
      </td>
      <td className={latencyClass(row.p50_tx_sent_ms)} title="detect → included / live buy returned">
        {fmtMs(row.p50_tx_sent_ms)}
        <span className="latency-p90"> / {fmtMs(row.p90_tx_sent_ms)}</span>
      </td>
      <td
        className={
          row.p50_slippage_bps == null ? "" : row.p50_slippage_bps <= 0 ? "green" : "red"
        }
        title="buy slippage vs leader"
      >
        {fmtBps(row.p50_slippage_bps)}
        <span className="latency-p90"> / {fmtBps(row.p90_slippage_bps)}</span>
      </td>
    </tr>
  );
}

/** Copytrade latency / detect-source telemetry — proves whether the feed is
 * winning the race and whether hot-path cuts are landing in timing columns. */
export function LatencyView({
  data,
  window,
}: {
  data: CopyLatencyTelemetry;
  window: LatencyWindow;
}) {
  const feedShare = data.source_mix.find((s) => s.source === "feed")?.pct ?? 0;
  const alchemyShare = data.source_mix.find((s) => s.source === "alchemy")?.pct ?? 0;

  return (
    <div className="latency-view">
      <div className="latency-toolbar">
        <div className="section-subtitle">
          Leader buy detections · timing proves feed-primary + send-path wins
        </div>
        <div className="filter-tabs" role="tablist" aria-label="Window">
          <Link
            href="/latency?window=24h"
            className={`filter-tab${window === "24h" ? " active" : ""}`}
          >
            24h
          </Link>
          <Link
            href="/latency?window=7d"
            className={`filter-tab${window === "7d" ? " active" : ""}`}
          >
            7d
          </Link>
        </div>
      </div>

      {!data.detect_source_ready && (
        <div className="latency-banner">
          Migration <code>0039_leader_trades_detect_source</code> not applied yet — source mix
          shows as <code>unknown</code> until core restarts with the new migration.
        </div>
      )}

      <div className="stats-bar">
        <StatCell label="Buy signals" value={String(data.buy_count)} />
        <StatCell
          label="Feed share"
          value={data.buy_count ? fmtPct(feedShare) : "—"}
          tone={feedShare >= 90 ? "green" : feedShare >= 50 ? "yellow" : undefined}
        />
        <StatCell
          label="Alchemy share"
          value={data.buy_count ? fmtPct(alchemyShare) : "—"}
          tone={alchemyShare > 50 ? "yellow" : undefined}
        />
        <StatCell
          label="p50 detect latency"
          value={fmtMs(data.overall.p50_latency_ms)}
          tone={latencyClass(data.overall.p50_latency_ms)}
        />
        <StatCell
          label="p50 → broadcast"
          value={fmtMs(data.overall.p50_broadcast_ms)}
          tone={latencyClass(data.overall.p50_broadcast_ms)}
        />
        <StatCell
          label="p50 → included"
          value={fmtMs(data.overall.p50_tx_sent_ms)}
          tone={latencyClass(data.overall.p50_tx_sent_ms)}
        />
      </div>

      <div className="latency-section">
        <div className="section-title">Detect source mix</div>
        <div className="section-subtitle">Whichever source wins TxDedup owns the trade</div>
        {data.source_mix.length === 0 ? (
          <div className="empty">No buy rows in this window.</div>
        ) : (
          <div className="latency-mix">
            {data.source_mix.map((s) => (
              <div key={s.source} className="latency-mix-row">
                <span className={`badge ${sourceBadge(s.source)}`}>{s.source}</span>
                <div className="latency-mix-bar" aria-hidden>
                  <div
                    className={`latency-mix-fill source-${s.source}`}
                    style={{ width: `${Math.min(100, s.pct)}%` }}
                  />
                </div>
                <span className="mono">
                  {s.n} · {fmtPct(s.pct)}
                </span>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="latency-section">
        <div className="section-title">Timing by source</div>
        <div className="section-subtitle">p50 / p90 · block→detect, detect→receipt, sim, broadcast, included</div>
        <div className="table-wrap latency-table">
          <table>
            <thead>
              <tr>
                <th>Source</th>
                <th>n</th>
                <th>Detect</th>
                <th>Receipt</th>
                <th>Sim</th>
                <th>Broadcast</th>
                <th>Included</th>
                <th>Slippage</th>
              </tr>
            </thead>
            <tbody>
              {data.buy_count === 0 ? (
                <tr>
                  <td colSpan={8}>
                    <div className="empty">No buy rows in this window.</div>
                  </td>
                </tr>
              ) : (
                <>
                  <TimingRow row={data.overall} />
                  {data.by_source.map((row) => (
                    <TimingRow key={row.source} row={row} />
                  ))}
                </>
              )}
            </tbody>
          </table>
        </div>
      </div>

      <div className="latency-section">
        <div className="section-title">Recent buys</div>
        <div className="section-subtitle">Latest 40 in window · green detect ≤200ms</div>
        <div className="table-wrap latency-table">
          <table>
            <thead>
              <tr>
                <th>When</th>
                <th>Source</th>
                <th>Leader</th>
                <th>Token</th>
                <th>Detect</th>
                <th>Receipt</th>
                <th>Sim</th>
                <th>Broadcast</th>
                <th>Included</th>
                <th>Slip</th>
                <th>Outcome</th>
              </tr>
            </thead>
            <tbody>
              {data.recent.length === 0 ? (
                <tr>
                  <td colSpan={11}>
                    <div className="empty">No buy rows in this window.</div>
                  </td>
                </tr>
              ) : (
                data.recent.map((t) => (
                  <tr key={t.id}>
                    <td className="mono" title={t.created_at}>
                      {t.created_at.replace("T", " ").slice(0, 19)}
                    </td>
                    <td>
                      <span className={`badge ${sourceBadge(t.detect_source)}`}>
                        {t.detect_source}
                      </span>
                    </td>
                    <td>
                      <a
                        className="mono"
                        href={`https://gmgn.ai/robinhood/address/${t.leader.toLowerCase()}`}
                        title={t.leader}
                      >
                        {t.leader_handle?.trim() || shortAddress(t.leader)}
                      </a>
                    </td>
                    <td>
                      <a className="mono" href={`/token/${t.token}`} title={t.token}>
                        {t.token_symbol?.trim() || shortAddress(t.token)}
                      </a>
                    </td>
                    <td className={latencyClass(t.latency_ms)}>{fmtMs(t.latency_ms)}</td>
                    <td className={latencyClass(t.ws_to_receipt_ms)}>{fmtMs(t.ws_to_receipt_ms)}</td>
                    <td className={latencyClass(t.ws_to_sim_ms)}>{fmtMs(t.ws_to_sim_ms)}</td>
                    <td className={latencyClass(t.ws_to_broadcast_ms)}>{fmtMs(t.ws_to_broadcast_ms)}</td>
                    <td className={latencyClass(t.ws_to_tx_sent_ms)}>{fmtMs(t.ws_to_tx_sent_ms)}</td>
                    <td
                      className={
                        t.slippage_bps == null ? "" : t.slippage_bps <= 0 ? "green" : "red"
                      }
                    >
                      {fmtBps(t.slippage_bps)}
                    </td>
                    <td>
                      {t.position_id != null ? (
                        <span className="badge badge-pass">#{t.position_id}</span>
                      ) : t.gate_reason ? (
                        <span className="badge badge-reject">{t.gate_reason}</span>
                      ) : t.actionable ? (
                        <span className="badge badge-pending">actionable</span>
                      ) : (
                        <span className="badge badge-reject">filtered</span>
                      )}
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
