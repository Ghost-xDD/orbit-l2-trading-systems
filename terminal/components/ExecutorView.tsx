"use client";

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import { ModeStats, PositionMode, PositionRow } from "@/lib/db";
import { WalletBalance } from "@/lib/core";
import { formatUsd, wethToUsd } from "@/lib/price";
import { liveUnrealizedPnl, positionPnl, positionStateLabel } from "@/lib/positions";
import { ConfirmButton } from "./ConfirmButton";
import { FloatTransferPanel } from "./FloatTransferPanel";
import { LiveOpsControls } from "./LiveOpsControls";
import { PendingProposals } from "./PendingProposals";
import { LeadersPanel } from "./LeadersPanel";
import { LeaderTradesPanel } from "./LeaderTradesPanel";
import { RiskLimitsPanel } from "./RiskLimitsPanel";
import { postAdmin } from "@/lib/adminActions";

function shortAddress(address: string): string {
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}

function formatWeth(value: number): string {
  const sign = value > 0 ? "+" : "";
  return `${sign}${value.toFixed(4)} WETH`;
}

/** Small muted USD equivalent shown alongside a WETH/ETH figure; renders nothing while the price is unknown. */
function UsdTag({ weth, ethUsd }: { weth: number; ethUsd: number | null }) {
  const usd = wethToUsd(weth, ethUsd);
  if (usd == null) return null;
  return <span className="usd-tag">{formatUsd(usd)}</span>;
}

/** Control-state pill: mode + kill status, so the badge doesn't lie about what's actually live. */
function ControlBadge({ mode, killed }: { mode: string; killed: boolean }) {
  if (killed) return <span className="badge badge-reject">🛑 killed</span>;
  const toneClass = mode === "auto" ? "badge-pass" : mode === "confirm" ? "badge-pending" : "badge-reject";
  return <span className={`badge ${toneClass}`}>● {mode} mode</span>;
}

function AddrBalanceCard({
  label,
  hint,
  balance,
  ethUsd,
}: {
  label: string;
  hint?: string;
  balance: { eth: number; weth: number; address: string } | null;
  ethUsd: number | null;
}) {
  return (
    <div className="balance-card">
      <div className="balance-card-label">{label}</div>
      {hint && <div className="balance-card-hint">{hint}</div>}
      {balance ? (
        <>
          <div className="balance-card-row">
            <span>ETH</span>
            <span>
              <strong>{balance.eth.toFixed(4)}</strong>
              <UsdTag weth={balance.eth} ethUsd={ethUsd} />
            </span>
          </div>
          <div className="balance-card-row">
            <span>WETH</span>
            <span>
              <strong>{balance.weth.toFixed(4)}</strong>
              <UsdTag weth={balance.weth} ethUsd={ethUsd} />
            </span>
          </div>
          <div className="balance-card-addr mono" title={balance.address}>
            {shortAddress(balance.address)}
          </div>
        </>
      ) : (
        <div className="balance-card-unavailable">unavailable</div>
      )}
    </div>
  );
}

function BalanceWidget({ balance, ethUsd }: { balance: WalletBalance; ethUsd: number | null }) {
  if (!balance.configured) {
    return (
      <div className="balance-widget balance-widget-empty">
        <span className="balance-card-unavailable">No live wallet configured — paper-only deployment.</span>
      </div>
    );
  }
  return (
    <div className="balance-widget">
      <AddrBalanceCard label="Hot wallet" hint="funds all swappers" balance={balance.hot_wallet} ethUsd={ethUsd} />
      <AddrBalanceCard
        label="V2 swapper"
        hint="needs WETH float"
        balance={balance.swapper_v2 ?? null}
        ethUsd={ethUsd}
      />
      <AddrBalanceCard
        label="V3 swapper"
        hint="needs WETH float"
        balance={balance.swapper}
        ethUsd={ethUsd}
      />
      <AddrBalanceCard
        label="V4 swapper"
        hint="needs native ETH float"
        balance={balance.swapper_v4 ?? null}
        ethUsd={ethUsd}
      />
    </div>
  );
}

function StatsBar({ stats, ethUsd }: { stats: ModeStats; ethUsd: number | null }) {
  return (
    <div className="burn-in-stats">
      <div className="burn-stat">
        <span>Active</span>
        <strong className="green">{stats.open}</strong>
      </div>
      <div className="burn-stat">
        <span>Closed</span>
        <strong>{stats.closed}</strong>
      </div>
      <div className="burn-stat">
        <span>Rug exits</span>
        <strong className={stats.rugs > 0 ? "red" : ""}>{stats.rugs}</strong>
      </div>
      <div className="burn-stat">
        <span>Realized PnL</span>
        <strong className={stats.realizedPnlWeth >= 0 ? "green" : "red"}>
          {formatWeth(stats.realizedPnlWeth)}
          <UsdTag weth={stats.realizedPnlWeth} ethUsd={ethUsd} />
        </strong>
      </div>
    </div>
  );
}

const MODES: { value: PositionMode; label: string }[] = [
  { value: "live", label: "Live" },
  { value: "paper", label: "Paper" },
];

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

type Props = {
  control: {
    mode: string;
    killed: boolean;
    copy_allow_v4: boolean;
    copy_allow_v2: boolean;
    float_rebalance_enabled: boolean;
    copy_solo_enabled: boolean;
    copy_cluster_enabled: boolean;
    copy_fast_path: boolean;
  };
  balance: WalletBalance;
  mode: PositionMode;
  rows: PositionRow[];
  stats: ModeStats;
  total: number;
  page: number;
  totalPages: number;
  pageSize: number;
  livePrices: Record<string, number | null>;
  ethUsd: number | null;
};

export function ExecutorView({
  control,
  balance,
  mode,
  rows,
  stats,
  total,
  page,
  totalPages,
  pageSize,
  livePrices,
  ethUsd,
}: Props) {
  const router = useRouter();
  // Admin controls (mode/kill/pending/force-close) start collapsed — the
  // default view is the plain read-only monitor, opened only by the toggle
  // below. Cheap enough to just re-mount on toggle rather than keep it alive
  // hidden, so PendingProposals' poll loop isn't running while collapsed.
  const [adminOpen, setAdminOpen] = useState(false);
  // Per-position result of the last force-close attempt (empty string = in
  // flight), shown inline under that row's action button.
  const [actionNotes, setActionNotes] = useState<Record<number, string>>({});

  // Re-run the server component (DB + core HTTP together) every 2 minutes —
  // mirrors ScannerTable's soft-refresh pattern for the wallet balance +
  // live-PnL data, both of which are only ever this fresh.
  useEffect(() => {
    const id = setInterval(() => router.refresh(), 120_000);
    return () => clearInterval(id);
  }, [router]);

  function urlFor(nextMode: PositionMode, nextPage: number): string {
    const p = new URLSearchParams();
    if (nextMode !== "live") p.set("mode", nextMode);
    if (nextPage > 1) p.set("page", String(nextPage));
    const q = p.toString();
    return q ? `/executor?${q}` : "/executor";
  }

  const start = (page - 1) * pageSize + 1;
  const end = Math.min(page * pageSize, total);

  async function forceClose(positionId: number) {
    setActionNotes((prev) => ({ ...prev, [positionId]: "" }));
    try {
      const resp = await postAdmin<{ status: string; weth_out?: number; pnl_weth?: number }>("force-close", {
        position_id: positionId,
      });
      const note =
        resp.status === "closed"
          ? `closed · pnl ${(resp.pnl_weth ?? 0) >= 0 ? "+" : ""}${(resp.pnl_weth ?? 0).toFixed(4)} WETH`
          : resp.status === "gave_up"
            ? "closed dirty (unsellable)"
            : resp.status === "closed_orphaned"
              ? "closed (no manager was running it)"
              : "still retrying — check back shortly";
      setActionNotes((prev) => ({ ...prev, [positionId]: note }));
      router.refresh();
    } catch (e) {
      setActionNotes((prev) => ({ ...prev, [positionId]: `error: ${e instanceof Error ? e.message : String(e)}` }));
    }
  }

  return (
    <>
      <div className="section-heading">
        <div>
          <div className="section-title">Executor</div>
          <div className="section-subtitle">Live wallet balance · mark-to-market PnL · refreshes every 2 min</div>
        </div>
        <div className="section-heading-right">
          <ControlBadge mode={control.mode} killed={control.killed} />
          <button
            type="button"
            className={`admin-toggle${adminOpen ? " admin-toggle-open" : ""}`}
            onClick={() => setAdminOpen((v) => !v)}
            aria-expanded={adminOpen}
          >
            ⚙ Admin
          </button>
        </div>
      </div>

      {adminOpen && (
        <>
          <LiveOpsControls
            mode={control.mode}
            killed={control.killed}
            copyAllowV4={control.copy_allow_v4}
            copyAllowV2={control.copy_allow_v2}
            floatRebalanceEnabled={control.float_rebalance_enabled}
            copySoloEnabled={control.copy_solo_enabled}
            copyClusterEnabled={control.copy_cluster_enabled}
            copyFastPath={control.copy_fast_path}
          />
          <RiskLimitsPanel />
          <PendingProposals mode={control.mode} />
          <LeadersPanel />
          <LeaderTradesPanel />
        </>
      )}

      <BalanceWidget balance={balance} ethUsd={ethUsd} />
      <FloatTransferPanel balance={balance} />

      <div className="toolbar">
        <div className="mode-select-wrap">
          <label htmlFor="mode-select" className="mode-select-label">
            View
          </label>
          <select
            id="mode-select"
            className="mode-select"
            value={mode}
            onChange={(e) => router.push(urlFor(e.target.value as PositionMode, 1))}
          >
            {MODES.map(({ value, label }) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        </div>
        <div className="refresh-note">
          <span className="live-dot" /> auto-refreshing every 2 min
        </div>
      </div>

      <StatsBar stats={stats} ethUsd={ethUsd} />

      <div className="table-wrap burn-in-table">
        <table>
          <thead>
            <tr>
              <th>Position</th>
              <th>Token</th>
              <th>Venue</th>
              <th>State</th>
              <th>Source</th>
              <th>Entry score</th>
              <th>WETH in</th>
              <th>WETH out</th>
              <th>PnL</th>
              <th>Exit reason</th>
              {adminOpen && <th>Actions</th>}
            </tr>
          </thead>
          <tbody>
            {rows.length === 0 ? (
              <tr>
                <td colSpan={adminOpen ? 11 : 10}>
                  <div className="empty compact">No {mode} positions yet.</div>
                </td>
              </tr>
            ) : (
              rows.map((position) => {
                const state = positionStateLabel(position.state);
                const isClosed = position.state === "closed";
                const livePrice = livePrices[position.token_address] ?? null;
                const pnl = isClosed ? positionPnl(position) : liveUnrealizedPnl(position, livePrice);
                const pnlUnknown = !isClosed && livePrice == null;
                const venue = (position.route_venue || "v3").toUpperCase();
                const venueIsV3 = position.route_venue === "v3" || !position.route_venue;
                return (
                  <tr key={position.id}>
                    <td className="mono">#{position.id}</td>
                    <td>
                      <a className="mono" href={`/token/${position.token_address}`} title={position.token_address}>
                        {position.token_symbol?.trim() || shortAddress(position.token_address)}
                      </a>
                    </td>
                    <td>
                      <span
                        className={`badge ${venueIsV3 ? "badge-pass" : "badge-pending"}`}
                        title={`route_venue=${position.route_venue || "v3"}`}
                      >
                        {venue}
                      </span>
                    </td>
                    <td>
                      <span className={`position-state ${state.tone}`}>{state.label}</span>
                    </td>
                    <td>
                      {position.entry_leader ? (
                        <span className="badge badge-pending" title={position.entry_leader}>
                          🔁 {position.entry_leader_handle ?? shortAddress(position.entry_leader)}
                        </span>
                      ) : (
                        <span className="badge badge-muted">scanner</span>
                      )}
                    </td>
                    <td>{position.entry_score ?? "—"}</td>
                    <td>
                      {position.size_weth_in.toFixed(4)}
                      <UsdTag weth={position.size_weth_in} ethUsd={ethUsd} />
                    </td>
                    <td>
                      {position.weth_out.toFixed(4)}
                      <UsdTag weth={position.weth_out} ethUsd={ethUsd} />
                    </td>
                    <td className={pnl == null ? "" : pnl >= 0 ? "green" : "red"}>
                      {pnlUnknown ? (
                        <span title="live price lookup failed">price unavailable</span>
                      ) : pnl == null ? (
                        "—"
                      ) : (
                        <>
                          {formatWeth(pnl)}
                          <UsdTag weth={pnl} ethUsd={ethUsd} />
                        </>
                      )}
                      {!isClosed && pnl != null ? <span className="pnl-live-tag"> live</span> : null}
                    </td>
                    <td>{position.close_reason?.replaceAll("_", " ") ?? "—"}</td>
                    {adminOpen && (
                      <td>
                        {!isClosed && (
                          <>
                            <ConfirmButton
                              label="Force close"
                              confirmLabel="Confirm force-close?"
                              className="force-close-btn"
                              onConfirm={() => forceClose(position.id)}
                            />
                            {actionNotes[position.id] != null && (
                              <div className="action-note">
                                {actionNotes[position.id] === "" ? "closing…" : actionNotes[position.id]}
                              </div>
                            )}
                          </>
                        )}
                      </td>
                    )}
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>

      {totalPages > 1 && (
        <div className="pagination">
          <div className="pagination-info">{total > 0 ? `${start}–${end} of ${total}` : "0 results"}</div>
          <div className="pagination-controls">
            <a className="page-btn" href={urlFor(mode, page - 1)} aria-disabled={page <= 1}>
              ‹
            </a>
            {pageWindow(page, totalPages).map((p, i) =>
              p === "…" ? (
                <span key={`ellipsis-${i}`} className="page-btn" style={{ pointerEvents: "none" }}>
                  …
                </span>
              ) : (
                <a key={p} className={`page-btn${p === page ? " active" : ""}`} href={urlFor(mode, p)}>
                  {p}
                </a>
              ),
            )}
            <a className="page-btn" href={urlFor(mode, page + 1)} aria-disabled={page >= totalPages}>
              ›
            </a>
          </div>
        </div>
      )}
    </>
  );
}
