"use client";

import { useEffect, useState } from "react";
import { useRouter } from "next/navigation";
import { getAdmin, postAdmin } from "@/lib/adminActions";

type PendingEntry = {
  id: number;
  token_address: string;
  score: number | null;
  funding_sources: number | null;
  size_weth: number;
  created_at_unix: number;
  /** B2 (2026-07-26 plan): set for a copytrade-sourced proposal, `null` for
   * a scanner-sourced one — see `execution::propose_copy_entry`. */
  leader: string | null;
};

// Confirm-mode proposals are time-sensitive (staleness tail-guard in
// core/src/execution/mod.rs's `entry_max_age_secs`) — a 15s poll is fast
// enough that an operator never approves something that's already gone
// stale server-side, without hammering `/control/pending` between clicks.
const POLL_INTERVAL_MS = 15_000;

function shortAddress(address: string): string {
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}

function ageLabel(createdAtUnix: number): string {
  const secs = Math.max(0, Math.floor(Date.now() / 1000) - createdAtUnix);
  if (secs < 60) return `${secs}s ago`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m ago`;
  return `${Math.floor(secs / 3600)}h ago`;
}

/** Confirm-mode approval queue. `/control/pending` returns any undecided
 * `pending_entries` row regardless of the system's CURRENT mode — a proposal
 * created while in `confirm` mode stays `pending` (and would still show up
 * here) even after switching to `auto`, since nothing auto-decides it. Gate
 * on `mode` explicitly rather than trusting an empty list: paper/auto is
 * exactly where an operator does NOT expect to be asked to approve/reject
 * anything. */
export function PendingProposals({ mode }: { mode: string }) {
  const router = useRouter();
  const [rows, setRows] = useState<PendingEntry[] | null>(null);
  const [busyId, setBusyId] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const isConfirmMode = mode === "confirm";

  useEffect(() => {
    if (!isConfirmMode) {
      // Leaving confirm mode: drop whatever we last fetched so a flip back
      // to confirm doesn't briefly flash stale rows before the next poll.
      setRows(null);
      setError(null);
      return;
    }
    let cancelled = false;
    async function poll() {
      try {
        const data = await getAdmin<PendingEntry[]>("pending");
        if (!cancelled) {
          setRows(data);
          setError(null);
        }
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
  }, [isConfirmMode]);

  async function decide(id: number, action: "approve" | "reject") {
    setBusyId(id);
    setError(null);
    try {
      await postAdmin(action, { id });
      setRows((prev) => (prev ? prev.filter((r) => r.id !== id) : prev));
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyId(null);
    }
  }

  if (!isConfirmMode) return null;
  if (error && (!rows || rows.length === 0)) {
    return <div className="admin-error">⚠️ Pending proposals unavailable: {error}</div>;
  }
  if (!rows || rows.length === 0) return null;

  return (
    <div className="pending-proposals">
      <div className="section-subtitle">Awaiting approval — confirm mode ({rows.length})</div>
      {error && <div className="admin-error">⚠️ {error}</div>}
      <div className="pending-cards">
        {rows.map((p) => (
          <div key={p.id} className="pending-card">
            <div className="pending-card-row">
              <a className="mono" href={`/token/${p.token_address}`}>
                {shortAddress(p.token_address)}
              </a>
              <span className="pending-card-age">{ageLabel(p.created_at_unix)}</span>
            </div>
            {p.leader ? (
              <div className="pending-card-row">
                <span>
                  Copytrade leader: <strong className="mono">{shortAddress(p.leader)}</strong>
                </span>
              </div>
            ) : (
              <div className="pending-card-row">
                <span>
                  Score: <strong>{p.score ?? "?"}</strong>
                </span>
                <span>{p.funding_sources != null ? `${p.funding_sources} funding source(s)` : ""}</span>
              </div>
            )}
            <div className="pending-card-row">
              <span>Size: {p.size_weth.toFixed(4)} WETH</span>
            </div>
            <div className="pending-card-actions">
              <button
                type="button"
                className="approve-btn"
                disabled={busyId === p.id}
                onClick={() => decide(p.id, "approve")}
              >
                ✅ Approve
              </button>
              <button
                type="button"
                className="reject-btn"
                disabled={busyId === p.id}
                onClick={() => decide(p.id, "reject")}
              >
                ❌ Reject
              </button>
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
