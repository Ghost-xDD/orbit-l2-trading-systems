"use client";

import { useEffect } from "react";
import { useRouter } from "next/navigation";
import { ScannerRow, FilterValue } from "@/lib/db";

const BLOCKSCOUT = "https://robinhoodchain.blockscout.com";
const DEXSCREENER = "https://dexscreener.com/robinhood";

function ago(ts: string): string {
  const s = Math.floor((Date.now() - new Date(ts).getTime()) / 1000);
  if (s < 60)   return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

function ScoreBadge({ score }: { score: number | null }) {
  if (score == null) return <span className="score-badge score-low">—</span>;
  const cls = score >= 75 ? "score-high" : score >= 40 ? "score-mid" : "score-low";
  return <span className={`score-badge ${cls}`}>{score}</span>;
}

/** `is_copytrade` rows never get a `safety_verdicts` row — NOT "still
 * pending", they're just never submitted to the gate at all (see
 * `ScannerRow.is_copytrade`'s doc comment). Checked first so it takes
 * priority over the ordinary null-verdict "Pending" case below. */
function SafetyBadge({ passed, reason, haircut, isCopytrade }: {
  passed: boolean | null;
  reason: string | null;
  haircut: number | null;
  isCopytrade: boolean;
}) {
  if (isCopytrade) return <span className="badge badge-muted" title="Copytrade-resolved — never goes through the safety gate">🔁 Copytrade</span>;
  if (passed === null) return <span className="badge badge-pending">⏳ Pending</span>;
  if (passed) {
    return (
      <span className="badge badge-pass">
        ✓ Pass{haircut != null ? ` · ${haircut}bps` : ""}
      </span>
    );
  }
  const short = reason?.replace("dangerous function: ", "fn:")
                        .replace("honeypot: ", "")
                        .replace("only ", "")
                        .replace(" of supply in pool", " supply") ?? "Reject";
  return (
    <span className="badge badge-reject" title={reason ?? undefined}>
      ✕ {short.length > 24 ? short.slice(0, 22) + "…" : short}
    </span>
  );
}

function bsRatioColor(v: number | null): string {
  if (v == null) return "";
  if (v >= 2.5) return "green";
  if (v >= 1.0) return "";
  return "red";
}

function pageUrl(page: number, filter: FilterValue): string {
  const p = new URLSearchParams();
  if (page > 1) p.set("page", String(page));
  if (filter !== "all") p.set("filter", filter);
  const q = p.toString();
  return q ? `/?${q}` : "/";
}

type Props = {
  rows: ScannerRow[];
  page: number;
  totalPages: number;
  total: number;
  filter: FilterValue;
  pageSize: number;
};

const FILTERS: { value: FilterValue; label: string }[] = [
  { value: "all",       label: "All" },
  { value: "passed",    label: "Passed" },
  { value: "rejected",  label: "Rejected" },
  { value: "pending",   label: "Pending" },
  { value: "copytrade", label: "Copytrade" },
];

export function ScannerTable({ rows, page, totalPages, total, filter, pageSize }: Props) {
  const router = useRouter();

  // Soft-refresh every 30 s so new launches appear without a manual reload.
  useEffect(() => {
    const id = setInterval(() => router.refresh(), 30_000);
    return () => clearInterval(id);
  }, [router]);

  const start = (page - 1) * pageSize + 1;
  const end   = Math.min(page * pageSize, total);

  // Build a compact page window: always show first, last, current ±1, with … gaps.
  function pageWindow(): (number | "…")[] {
    const pages: (number | "…")[] = [];
    const add = new Set<number>();
    [1, totalPages, page - 1, page, page + 1]
      .filter((p) => p >= 1 && p <= totalPages)
      .forEach((p) => add.add(p));
    const sorted = [...add].sort((a, b) => a - b);
    sorted.forEach((p, i) => {
      if (i > 0 && p - sorted[i - 1] > 1) pages.push("…");
      pages.push(p);
    });
    return pages;
  }

  return (
    <>
      <div className="toolbar">
        <div className="filter-tabs">
          {FILTERS.map(({ value, label }) => (
            <a
              key={value}
              href={pageUrl(1, value)}
              className={`filter-tab${filter === value ? " active" : ""}`}
            >
              {label}
            </a>
          ))}
        </div>
        <div className="refresh-note">
          <span className="live-dot" /> auto-refreshing every 30s
        </div>
      </div>

      <div className="table-wrap">
        <table>
          <thead>
            <tr>
              <th>Token</th>
              <th>Age</th>
              <th>Safety verdict</th>
              <th>Score</th>
              <th>Buyers/min</th>
              <th>B/S ratio</th>
              <th>Top 10%</th>
              <th>Supply@launch</th>
              <th>Links</th>
            </tr>
          </thead>
          <tbody>
            {rows.length === 0 ? (
              <tr>
                <td colSpan={9}>
                  <div className="empty">No launches in this window yet.</div>
                </td>
              </tr>
            ) : (
              rows.map((r) => (
                <tr key={r.token_address}>
                  <td>
                    <a
                      href={`/token/${r.token_address}`}
                      className="mono"
                      title={r.token_address}
                    >
                      {r.token_address.slice(0, 6)}…{r.token_address.slice(-4)}
                    </a>
                  </td>
                  <td style={{ color: "var(--muted)" }}>{ago(r.detected_at)}</td>
                  <td>
                    <SafetyBadge
                      passed={r.passed}
                      reason={r.reject_reason}
                      haircut={r.haircut_bps}
                      isCopytrade={r.is_copytrade}
                    />
                  </td>
                  <td>{r.is_copytrade ? <span style={{ color: "var(--muted)" }}>n/a</span> : <ScoreBadge score={r.score} />}</td>
                  <td style={{ color: "var(--text)" }}>
                    {r.buyers_per_min != null
                      ? `${r.buyers_per_min.toFixed(0)}/m`
                      : <span style={{ color: "var(--muted)" }}>—</span>}
                  </td>
                  <td className={bsRatioColor(r.buy_sell_ratio)}>
                    {r.buy_sell_ratio != null
                      ? `${r.buy_sell_ratio.toFixed(1)}×`
                      : <span style={{ color: "var(--muted)" }}>—</span>}
                  </td>
                  <td>
                    {r.top10_pct != null
                      ? <span style={{ color: r.top10_pct > 30 ? "var(--yellow)" : "var(--text)" }}>
                          {Number(r.top10_pct).toFixed(1)}%
                        </span>
                      : <span style={{ color: "var(--muted)" }}>—</span>}
                  </td>
                  <td>
                    {r.pool_supply_pct_at_gate != null
                      ? `${r.pool_supply_pct_at_gate}%`
                      : <span style={{ color: "var(--muted)" }}>—</span>}
                  </td>
                  <td>
                    <div className="row-links">
                      <a
                        className="row-link"
                        href={`${DEXSCREENER}/${r.pool_address}`}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        Chart
                      </a>
                      <a
                        className="row-link"
                        href={`${BLOCKSCOUT}/token/${r.token_address}`}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        Explorer
                      </a>
                    </div>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>

      {totalPages > 1 && (
        <div className="pagination">
          <div className="pagination-info">
            {total > 0 ? `${start}–${end} of ${total}` : "0 results"}
          </div>
          <div className="pagination-controls">
            <a
              className="page-btn"
              href={pageUrl(page - 1, filter)}
              aria-disabled={page <= 1}
            >
              ‹
            </a>
            {pageWindow().map((p, i) =>
              p === "…" ? (
                <span key={`ellipsis-${i}`} className="page-btn" style={{ pointerEvents: "none" }}>
                  …
                </span>
              ) : (
                <a
                  key={p}
                  className={`page-btn${p === page ? " active" : ""}`}
                  href={pageUrl(p, filter)}
                >
                  {p}
                </a>
              ),
            )}
            <a
              className="page-btn"
              href={pageUrl(page + 1, filter)}
              aria-disabled={page >= totalPages}
            >
              ›
            </a>
          </div>
        </div>
      )}
    </>
  );
}
