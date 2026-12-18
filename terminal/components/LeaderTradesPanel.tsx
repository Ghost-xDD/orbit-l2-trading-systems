"use client";

import { useEffect, useState } from "react";
import { LeaderTradeView, LeaderTradesPage, LeaderView } from "@/lib/core";
import { getAdmin } from "@/lib/adminActions";

const POLL_INTERVAL_MS = 20_000;
const DEFAULT_PAGE_SIZE = 10;
const MAX_PAGE_SIZE = 50;

function clampPageSize(n: number): number {
  if (!Number.isFinite(n)) return DEFAULT_PAGE_SIZE;
  return Math.min(MAX_PAGE_SIZE, Math.max(1, Math.floor(n)));
}

function shortAddress(address: string): string {
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}

function ageLabel(unix: number): string {
  const secs = Math.max(0, Math.floor(Date.now() / 1000) - unix);
  if (secs < 60) return `${secs}s ago`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m ago`;
  return `${Math.floor(secs / 3600)}h ago`;
}

function fmtWeth(v: number | null): string {
  if (v == null) return "—";
  if (v === 0) return "0 WETH";
  // `toPrecision(8)` falls back to exponential notation ("2.8e-8") below
  // 1e-6 — unreadable, and exactly the range these copytrade clip sizes
  // live in (many are 1e-7..1e-9 WETH). Pick a fixed decimal count that
  // keeps ~8 significant figures instead.
  const magnitude = Math.floor(Math.log10(Math.abs(v)));
  const decimals = Math.min(20, Math.max(0, 7 - magnitude));
  return `${v.toFixed(decimals)} WETH`;
}

function fmtBps(v: number | null): string {
  return v == null ? "—" : `${v >= 0 ? "+" : ""}${v.toFixed(0)} bps`;
}

function fmtLatency(ms: number | null): string {
  return ms == null ? "—" : ms < 1000 ? `${ms}ms` : `${(ms / 1000).toFixed(1)}s`;
}

/** Venue-agnostic route provenance (2026-07-24 plan). Only "v3" trades ever
 * get copied — v2/v4/unknown are receipt-detected but have no execution
 * adapter yet, so they show up here as visible/alertable "observed" rows
 * instead of silently vanishing (see `gate_reason` for the
 * `<venue>_execution_unsupported` label on those). */
function venueLabel(t: LeaderTradeView): string {
  if (!t.venue) return "—";
  return t.venue.toUpperCase();
}

function venueTitle(t: LeaderTradeView): string {
  if (!t.venue) return "route never resolved";
  const bits = [t.resolve_source && `source: ${t.resolve_source}`, t.route_confidence && `confidence: ${t.route_confidence}`].filter(Boolean);
  return bits.join(", ");
}

function phaseLabel(t: LeaderTradeView): string {
  const parts = [
    t.ws_to_receipt_ms != null && `receipt ${fmtLatency(t.ws_to_receipt_ms)}`,
    t.ws_to_sim_ms != null && `sim ${fmtLatency(t.ws_to_sim_ms)}`,
    t.ws_to_position_ms != null && `entry ${fmtLatency(t.ws_to_position_ms)}`,
    // A6 (2026-07-26 plan): only set for live entries — the cost of
    // sign+broadcast+receipt-wait on top of the sim time above.
    t.ws_to_tx_sent_ms != null && `send ${fmtLatency(t.ws_to_tx_sent_ms)}`,
  ].filter(Boolean);
  return parts.length ? parts.join(" · ") : "—";
}

/** Green under 1s (WS feed kept up), yellow under 5s (still usable), red past
 * that (chain propagation + our poll cadence ate most of the move already). */
function latencyClass(ms: number | null): string {
  if (ms == null) return "";
  if (ms < 1000) return "green";
  if (ms < 5000) return "yellow";
  return "red";
}

function pageWindow(page: number, totalPages: number): (number | "…")[] {
  const pages: (number | "…")[] = [];
  const add = new Set<number>();
  [1, totalPages, page - 1, page, page + 1].filter((p) => p >= 1 && p <= totalPages).forEach((p) => add.add(p));
  const sorted = [...add].sort((a, b) => a - b);
  sorted.forEach((p, i) => {
    if (i > 0 && p - sorted[i - 1] > 1) pages.push("…");
    pages.push(p);
  });
  return pages;
}

/** The leader's own observed fills, not just our resulting position — see
 * `Store::list_leader_trades`'s doc comment and the plan's shadow-measurement
 * section. Every row is Layer B (mark slippage vs the leader's decoded fill
 * price); `actionable` rows additionally got a Layer A revm sim and, if
 * `copy_enter` succeeded, a linked position. Polls independently of
 * `LeadersPanel` since new trades land on the leader's own schedule, not an
 * admin action. */
export function LeaderTradesPanel() {
  const [rows, setRows] = useState<LeaderTradeView[] | null>(null);
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(1);
  const [pageSize, setPageSize] = useState(DEFAULT_PAGE_SIZE);
  // Draft text so the operator can clear/retype without the fetch thrashing
  // on every keystroke; applied on blur / Enter.
  const [pageSizeDraft, setPageSizeDraft] = useState(String(DEFAULT_PAGE_SIZE));
  const [error, setError] = useState<string | null>(null);
  // address → handle; fills the Leader column even before core starts
  // returning `leader_handle` on the trades payload.
  const [leaderHandles, setLeaderHandles] = useState<Record<string, string>>({});

  useEffect(() => {
    let cancelled = false;
    getAdmin<LeaderView[]>("leaders")
      .then((data) => {
        if (cancelled) return;
        const map: Record<string, string> = {};
        for (const l of data) {
          if (l.handle?.trim()) map[l.address.toLowerCase()] = l.handle.trim();
        }
        setLeaderHandles(map);
      })
      .catch(() => {
        /* trades panel still works with addresses */
      });
    return () => {
      cancelled = true;
    };
  }, []);

  function applyPageSize(raw: string) {
    const next = clampPageSize(Number(raw));
    setPageSizeDraft(String(next));
    if (next !== pageSize) {
      setPageSize(next);
      setPage(1);
    }
  }

  useEffect(() => {
    let cancelled = false;
    async function poll() {
      try {
        const offset = (page - 1) * pageSize;
        const data = await getAdmin<LeaderTradesPage>(`leader-trades?limit=${pageSize}&offset=${offset}`);
        if (cancelled) return;
        const nextTotal = Number(data.total) || 0;
        const totalPages = Math.max(1, Math.ceil(nextTotal / pageSize));
        // A poll can land after older rows age out / filters shrink the set —
        // clamp rather than leave the operator on an empty page past the end.
        if (page > totalPages) {
          setPage(totalPages);
          return;
        }
        setRows(data.items ?? []);
        setTotal(nextTotal);
        setError(null);
      } catch (e) {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e));
      }
    }
    poll();
    const id = setInterval(poll, POLL_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, [page, pageSize]);

  const totalPages = Math.max(1, Math.ceil(total / pageSize));
  const start = total === 0 ? 0 : (page - 1) * pageSize + 1;
  const end = Math.min(page * pageSize, total);

  return (
    <div className="leader-trades-panel">
      <div className="leader-trades-header">
        <div className="section-subtitle">
          Copied trades — leader&apos;s fill vs ours{rows ? ` (${total})` : ""}
        </div>
        <label className="leader-trades-page-size">
          Rows
          <input
            type="number"
            min={1}
            max={MAX_PAGE_SIZE}
            step={1}
            value={pageSizeDraft}
            onChange={(e) => setPageSizeDraft(e.target.value)}
            onBlur={() => applyPageSize(pageSizeDraft)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.currentTarget.blur();
              }
            }}
            title={`Rows per page (1–${MAX_PAGE_SIZE})`}
          />
        </label>
      </div>
      {error && <div className="admin-error">⚠️ {error}</div>}
      <div className="table-wrap leader-trades-table">
        <table>
          <thead>
            <tr>
              <th>When</th>
              <th>Leader</th>
              <th>Side</th>
              <th>Token</th>
              <th>Venue</th>
              <th>Leader size</th>
              <th>Leader price</th>
              <th>Our mark</th>
              <th>Sim fill / haircut</th>
              <th>Slippage</th>
              <th>Feed lag</th>
              <th>Pipeline</th>
              <th>Actionable</th>
              <th>Our position</th>
            </tr>
          </thead>
          <tbody>
            {!rows || rows.length === 0 ? (
              <tr>
                <td colSpan={14}>
                  <div className="empty compact">{rows ? "No leader trades observed yet." : "Loading…"}</div>
                </td>
              </tr>
            ) : (
              rows.map((t) => (
                <tr key={t.id}>
                  <td className="leaders-addr">{ageLabel(t.created_at_unix)}</td>
                  <td title={t.leader}>
                    <a
                      href={`https://gmgn.ai/robinhood/address/${t.leader.toLowerCase()}`}
                      target="_blank"
                      rel="noopener noreferrer"
                      title="Open GMGN profile"
                    >
                      {t.leader_handle?.trim()
                        || leaderHandles[t.leader.toLowerCase()]
                        || shortAddress(t.leader)}
                    </a>
                  </td>
                  <td>
                    <span className={`badge ${t.side === "buy" ? "badge-pass" : "badge-reject"}`}>{t.side}</span>
                  </td>
                  <td>
                    <a className="mono" href={`/token/${t.token}`} title={t.token}>
                      {t.token_symbol?.trim() || shortAddress(t.token)}
                    </a>
                  </td>
                  <td title={venueTitle(t)}>
                    <span className={`badge ${t.venue === "v3" ? "badge-pass" : "badge-reject"}`}>{venueLabel(t)}</span>
                  </td>
                  <td>{fmtWeth(t.leader_size_weth)}</td>
                  <td>{fmtWeth(t.leader_price_weth)}</td>
                  <td>{fmtWeth(t.our_mark_price_weth)}</td>
                  <td>{fmtWeth(t.our_revm_price_weth)} / {fmtBps(t.haircut_bps)}</td>
                  <td className={t.slippage_bps == null ? "" : t.slippage_bps <= 0 ? "green" : "red"}>
                    {fmtBps(t.slippage_bps)}
                  </td>
                  <td className={latencyClass(t.latency_ms)}>{fmtLatency(t.latency_ms)}</td>
                  <td title={phaseLabel(t)}>{phaseLabel(t)}</td>
                  <td>
                    {t.gate_reason ? (
                      <span className="badge badge-reject">{t.gate_reason}</span>
                    ) : t.actionable ? (
                      <span className="badge badge-pass">yes</span>
                    ) : (
                      <span className="badge badge-reject">no</span>
                    )}
                  </td>
                  <td>
                    {t.position_id != null ? (
                      <a className="mono" href={`/token/${t.token}`}>
                        #{t.position_id} · {t.position_state ?? "?"}
                      </a>
                    ) : t.pending_entry_id != null ? (
                      // B2 (2026-07-26 plan): confirm-mode proposal awaiting
                      // a human decision — no position yet, but not silently
                      // dropped either.
                      <span className="mono">
                        pending #{t.pending_entry_id}
                      </span>
                    ) : (
                      "—"
                    )}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>

      {(total > 0 || totalPages > 1) && (
        <div className="pagination">
          <div className="pagination-info">{total > 0 ? `${start}–${end} of ${total}` : "0 results"}</div>
          {totalPages > 1 && (
            <div className="pagination-controls">
              <button
                type="button"
                className="page-btn"
                aria-disabled={page <= 1}
                disabled={page <= 1}
                onClick={() => setPage((p) => Math.max(1, p - 1))}
              >
                ‹
              </button>
              {pageWindow(page, totalPages).map((p, i) =>
                p === "…" ? (
                  <span key={`ellipsis-${i}`} className="page-btn" style={{ pointerEvents: "none" }}>
                    …
                  </span>
                ) : (
                  <button
                    key={p}
                    type="button"
                    className={`page-btn${p === page ? " active" : ""}`}
                    onClick={() => setPage(p)}
                  >
                    {p}
                  </button>
                ),
              )}
              <button
                type="button"
                className="page-btn"
                aria-disabled={page >= totalPages}
                disabled={page >= totalPages}
                onClick={() => setPage((p) => Math.min(totalPages, p + 1))}
              >
                ›
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
