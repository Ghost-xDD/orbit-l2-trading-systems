"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import {
  ClusterEvent,
  ClusterParams,
  ControlView,
  CoreHealthReport,
} from "@/lib/core";
import { ConfirmButton } from "./ConfirmButton";
import { getAdmin, postAdmin } from "@/lib/adminActions";

const DEFAULT_CLUSTER_PARAMS: ClusterParams = {
  scout_weth: 0.03,
  confirm_weth: 0.07,
  window_secs: 30,
  neo_min_buy_weth: 0.05,
  tp_mult: 3.0,
  tp_pct: 30,
  max_hold_secs: 28800,
};

type ClusterParamField = {
  key: keyof ClusterParams;
  label: string;
  hint: string;
  unit: string;
  step: string;
  min: string;
};

const CLUSTER_PARAM_FIELDS: ClusterParamField[] = [
  {
    key: "scout_weth",
    label: "Scout",
    hint: "ETH size for the first (scout) entry",
    unit: "ETH",
    step: "0.001",
    min: "0",
  },
  {
    key: "confirm_weth",
    label: "Confirm add",
    hint: "ETH added on confirm scale-in (not total bag)",
    unit: "ETH",
    step: "0.001",
    min: "0",
  },
  {
    key: "window_secs",
    label: "Window",
    hint: "Co-entry window length (5–120)",
    unit: "s",
    step: "1",
    min: "5",
  },
  {
    key: "neo_min_buy_weth",
    label: "NEO min buy",
    hint: "Ignore NEO buys below this size",
    unit: "ETH",
    step: "0.001",
    min: "0",
  },
  {
    key: "tp_mult",
    label: "TP mult",
    hint: "Personal TP multiple for cluster bags (e.g. 3.0x)",
    unit: "x",
    step: "0.1",
    min: "1.1",
  },
  {
    key: "tp_pct",
    label: "TP %",
    hint: "% of bag sold at TP mult; remainder held for either wallet",
    unit: "%",
    step: "1",
    min: "1",
  },
  {
    key: "max_hold_secs",
    label: "Max hold",
    hint: "Stranded-capital backstop if both wallets go silent",
    unit: "s",
    step: "60",
    min: "1",
  },
];

const POLL_INTERVAL_MS = 10_000;
const EVENT_LIMIT = 100;

const EVENT_TYPES = [
  "trigger",
  "skip",
  "scout_entered",
  "confirm_entered",
  "expired",
] as const;

const SKIP_REASONS = [
  "unknown_selector",
  "below_min_size",
  "dedup_within_window",
  "dedup_busy",
  "already_positioned",
  "exposure_limit",
  "kill_switch",
  "stale_block_lag",
  "decode_failed",
  "no_route_v3_receipt_miss",
  "cluster_disabled",
  "scout_not_confirmed",
  "not_cluster_leader",
  "wrong_copy_role",
] as const;

function shortAddress(address: string): string {
  if (!address || address.length < 10) return address || "—";
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}

function fmtTime(ms: number): string {
  if (!ms) return "—";
  const d = new Date(ms);
  return d.toLocaleTimeString(undefined, {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
}

function fmtMs(ms: number | null): string {
  if (ms == null) return "—";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function fmtSize(v: number | null): string {
  if (v == null) return "—";
  return `${v.toFixed(4)} ETH`;
}

function eventBadgeClass(eventType: string): string {
  if (eventType === "scout_entered" || eventType === "confirm_entered") return "badge-pass";
  if (eventType === "skip") return "badge-pending";
  if (eventType === "expired") return "badge-reject";
  return "";
}

function eventRowClass(eventType: string): string {
  if (eventType === "scout_entered" || eventType === "confirm_entered") return "green";
  if (eventType === "skip") return "yellow";
  if (eventType === "expired") return "red";
  return "";
}

function watcherHealthy(health: CoreHealthReport | null): "ok" | "degraded" | "unknown" {
  if (!health?.tasks?.length) return "unknown";
  const watcher = health.tasks.find((t) => t.name === "leader_watcher");
  if (!watcher) return health.status === "ok" ? "ok" : "degraded";
  return watcher.healthy ? "ok" : "degraded";
}

type Props = {
  events: ClusterEvent[];
  control: ControlView;
  health: CoreHealthReport | null;
};

/** Cluster mode monitor: toggles, feed/watcher health, events table, skip breakdown. */
export function ClusterView({ events: initialEvents, control: initialControl, health: initialHealth }: Props) {
  const [events, setEvents] = useState<ClusterEvent[]>(initialEvents);
  const [control, setControl] = useState<ControlView>(initialControl);
  const [health, setHealth] = useState<CoreHealthReport | null>(initialHealth);
  const [eventType, setEventType] = useState("");
  const [skipReason, setSkipReason] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [params, setParams] = useState<ClusterParams | null>(null);
  const [paramsForm, setParamsForm] = useState<ClusterParams>(DEFAULT_CLUSTER_PARAMS);
  const [paramsError, setParamsError] = useState<string | null>(null);
  const [paramsSaving, setParamsSaving] = useState(false);

  const filtersActive = Boolean(eventType || skipReason);

  // Only adopt SSR events when filters are inactive — filtered client polls own the list otherwise.
  useEffect(() => {
    if (filtersActive) return;
    setEvents(initialEvents);
  }, [initialEvents, filtersActive]);
  useEffect(() => {
    setControl(initialControl);
  }, [initialControl]);
  useEffect(() => {
    setHealth(initialHealth);
  }, [initialHealth]);

  const refreshParams = useCallback(async () => {
    const data = await getAdmin<ClusterParams>("cluster-params");
    setParams(data);
    setParamsForm(data);
    setParamsError(null);
  }, []);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        await refreshParams();
      } catch (e) {
        if (!cancelled) setParamsError(e instanceof Error ? e.message : String(e));
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [refreshParams]);

  async function saveClusterParams(e: React.FormEvent) {
    e.preventDefault();
    setParamsSaving(true);
    setParamsError(null);
    try {
      const payload: ClusterParams = {
        ...paramsForm,
        window_secs: Math.trunc(paramsForm.window_secs),
        tp_pct: Math.trunc(paramsForm.tp_pct),
        max_hold_secs: Math.trunc(paramsForm.max_hold_secs),
      };
      await postAdmin<ClusterParams>("cluster-params", payload);
      await refreshParams();
    } catch (err) {
      setParamsError(err instanceof Error ? err.message : String(err));
    } finally {
      setParamsSaving(false);
    }
  }

  const fetchClusterState = useCallback(async () => {
    const qs = new URLSearchParams();
    qs.set("limit", String(EVENT_LIMIT));
    if (eventType) qs.set("event_type", eventType);
    if (skipReason) qs.set("skip_reason", skipReason);
    const [nextEvents, nextControl, nextHealth] = await Promise.all([
      getAdmin<ClusterEvent[]>(`cluster-events?${qs.toString()}`),
      getAdmin<ControlView>("control"),
      getAdmin<CoreHealthReport>("health"),
    ]);
    return {
      events: Array.isArray(nextEvents) ? nextEvents : [],
      control: nextControl && typeof nextControl === "object" ? nextControl : null,
      health: nextHealth && typeof nextHealth === "object" ? nextHealth : null,
    };
  }, [eventType, skipReason]);

  const applyClusterState = useCallback(
    (snap: Awaited<ReturnType<typeof fetchClusterState>>) => {
      setEvents(snap.events);
      if (snap.control) setControl(snap.control);
      if (snap.health) setHealth(snap.health);
    },
    [],
  );

  const poll = useCallback(async () => {
    applyClusterState(await fetchClusterState());
  }, [applyClusterState, fetchClusterState]);

  useEffect(() => {
    let cancelled = false;
    async function tick() {
      try {
        const snap = await fetchClusterState();
        if (cancelled) return;
        applyClusterState(snap);
        setError(null);
      } catch (e) {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e));
      }
    }
    tick();
    const id = setInterval(tick, POLL_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(id);
    };
  }, [applyClusterState, fetchClusterState]);

  const skipBreakdown = useMemo(() => {
    const counts = new Map<string, number>();
    for (const e of events) {
      if (e.event_type !== "skip" || !e.skip_reason) continue;
      counts.set(e.skip_reason, (counts.get(e.skip_reason) ?? 0) + 1);
    }
    return [...counts.entries()].sort((a, b) => b[1] - a[1]);
  }, [events]);

  const feedStatus = watcherHealthy(health);

  async function toggleSolo() {
    setError(null);
    try {
      const next = await postAdmin<ControlView>("copy-solo", { enabled: !control.copy_solo_enabled });
      if (next && typeof next === "object") setControl(next);
      await poll();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleCluster() {
    setError(null);
    try {
      const next = await postAdmin<ControlView>("copy-cluster", {
        enabled: !control.copy_cluster_enabled,
      });
      if (next && typeof next === "object") setControl(next);
      await poll();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleFastPath() {
    setError(null);
    try {
      const next = await postAdmin<ControlView>("copy-fast-path", {
        enabled: !control.copy_fast_path,
      });
      if (next && typeof next === "object") setControl(next);
      await poll();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <div className="cluster-view">
      <div className="section-heading">
        <div>
          <div className="section-title">Cluster</div>
          <div className="section-subtitle">
            Live cluster signals · skip audit · mode toggles · refreshes every 10s
          </div>
        </div>
        <div className="section-heading-right">
          <span
            className={`badge ${
              feedStatus === "ok"
                ? "badge-pass"
                : feedStatus === "degraded"
                  ? "badge-reject"
                  : "badge-pending"
            }`}
            title="leader_watcher heartbeat from core /health (proxy for feed liveness)"
          >
            {feedStatus === "ok"
              ? "● Feed/watcher: ok"
              : feedStatus === "degraded"
                ? "● Feed/watcher: degraded"
                : "● Feed/watcher: unknown"}
          </span>
          {control.killed && <span className="badge badge-reject">🛑 killed</span>}
        </div>
      </div>

      <div className="live-ops-controls">
        <ConfirmButton
          label={control.copy_cluster_enabled ? "🟢 Cluster mode: on" : "⚪ Cluster mode: off"}
          confirmLabel={
            control.copy_cluster_enabled
              ? "Disable cluster mode?"
              : "Enable cluster mode (NEO×Yoda scout/confirm for cluster_signal/both wallets)?"
          }
          className={`mode-btn${control.copy_cluster_enabled ? " mode-btn-active" : ""}`}
          onConfirm={toggleCluster}
        />
        <ConfirmButton
          label={control.copy_solo_enabled ? "🟢 Solo copy: on" : "⚪ Solo copy: off"}
          confirmLabel={
            control.copy_solo_enabled
              ? "Disable solo copy of solo/both-role enabled leaders?"
              : "Enable solo copy of solo/both-role enabled leaders? (skips cluster_signal wallets)"
          }
          className={`mode-btn${control.copy_solo_enabled ? " mode-btn-active" : ""}`}
          onConfirm={toggleSolo}
        />
        <ConfirmButton
          label={control.copy_fast_path ? "🟢 Feed fast path: on" : "⚪ Feed fast path: off"}
          confirmLabel={
            control.copy_fast_path
              ? "Disable feed fast path? (falls back to receipt-based copy)"
              : "Enable feed fast path? (broadcast before receipt on decode hit — solo path)"
          }
          className={`mode-btn${control.copy_fast_path ? " mode-btn-active" : ""}`}
          onConfirm={toggleFastPath}
        />
        <div className="refresh-note">
          <span className="live-dot" /> auto-refreshing every 10s
        </div>
        {error && <div className="admin-error">⚠️ {error}</div>}
      </div>

      <div className="risk-limits-panel">
        <div className="section-subtitle">Cluster params</div>
        {paramsError && <div className="admin-error">⚠️ {paramsError}</div>}
        {!params ? (
          <div className="empty compact">Loading…</div>
        ) : (
          <form className="leaders-form" onSubmit={saveClusterParams}>
            <div className="leaders-form-grid">
              {CLUSTER_PARAM_FIELDS.map(({ key, label, hint, unit, step, min }) => (
                <label key={key} title={hint}>
                  {label} ({unit})
                  <input
                    type="number"
                    step={step}
                    min={min}
                    value={paramsForm[key]}
                    onChange={(ev) =>
                      setParamsForm((f) => ({
                        ...f,
                        [key]: ev.target.value === "" ? 0 : Number(ev.target.value),
                      }))
                    }
                  />
                  <span className="leaders-addr">{hint}</span>
                </label>
              ))}
            </div>
            <div className="leaders-form-actions">
              <button type="submit" className="confirm-btn mode-btn-active" disabled={paramsSaving}>
                {paramsSaving ? "Saving…" : "Save changes"}
              </button>
            </div>
          </form>
        )}
      </div>

      <div className="stats-bar">
        <div className="stat">
          <div className="stat-label">Events shown</div>
          <div className="stat-value">{events.length}</div>
        </div>
        <div className="stat">
          <div className="stat-label">Skips (visible)</div>
          <div className="stat-value yellow">
            {events.filter((e) => e.event_type === "skip").length}
          </div>
        </div>
        <div className="stat">
          <div className="stat-label">Entries (visible)</div>
          <div className="stat-value green">
            {
              events.filter(
                (e) => e.event_type === "scout_entered" || e.event_type === "confirm_entered",
              ).length
            }
          </div>
        </div>
        <div className="stat">
          <div className="stat-label">Expired (visible)</div>
          <div className="stat-value red">
            {events.filter((e) => e.event_type === "expired").length}
          </div>
        </div>
      </div>

      <div className="latency-section">
        <div className="section-title">Skip reason breakdown</div>
        <div className="section-subtitle">Counts from currently visible events</div>
        {skipBreakdown.length === 0 ? (
          <div className="empty compact">No skips in the current filter window.</div>
        ) : (
          <div className="latency-mix">
            {skipBreakdown.map(([reason, n]) => (
              <div key={reason} className="latency-mix-row">
                <span className="badge badge-pending">{reason}</span>
                <div className="latency-mix-bar" aria-hidden>
                  <div
                    className="latency-mix-fill source-alchemy"
                    style={{
                      width: `${Math.min(100, (n / Math.max(1, events.length)) * 100)}%`,
                    }}
                  />
                </div>
                <span className="mono">{n}</span>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="latency-section">
        <div className="latency-toolbar">
          <div>
            <div className="section-title">Events</div>
            <div className="section-subtitle">Newest first · limit {EVENT_LIMIT}</div>
          </div>
          <div className="cluster-filters">
            <label className="mode-select-wrap">
              <span className="mode-select-label">Event</span>
              <select
                className="mode-select"
                value={eventType}
                onChange={(e) => setEventType(e.target.value)}
              >
                <option value="">All types</option>
                {EVENT_TYPES.map((t) => (
                  <option key={t} value={t}>
                    {t}
                  </option>
                ))}
              </select>
            </label>
            <label className="mode-select-wrap">
              <span className="mode-select-label">Skip</span>
              <select
                className="mode-select"
                value={skipReason}
                onChange={(e) => setSkipReason(e.target.value)}
              >
                <option value="">All reasons</option>
                {SKIP_REASONS.map((r) => (
                  <option key={r} value={r}>
                    {r}
                  </option>
                ))}
              </select>
            </label>
          </div>
        </div>

        <div className="table-wrap burn-in-table cluster-events-table">
          <table>
            <thead>
              <tr>
                <th>Time</th>
                <th>Token</th>
                <th>Wallet</th>
                <th>Event</th>
                <th>Skip Reason</th>
                <th>Size</th>
                <th>Venue</th>
                <th>Broadcast ms</th>
                <th>Block Lag</th>
              </tr>
            </thead>
            <tbody>
              {events.length === 0 ? (
                <tr>
                  <td colSpan={9}>
                    <div className="empty compact">No cluster events yet.</div>
                  </td>
                </tr>
              ) : (
                events.map((e) => (
                  <tr key={e.id} className={eventRowClass(e.event_type)}>
                    <td className="mono" title={new Date(e.timestamp_ms).toISOString()}>
                      {fmtTime(e.timestamp_ms)}
                    </td>
                    <td>
                      <a className="mono" href={`/token/${e.token}`} title={e.token}>
                        {shortAddress(e.token)}
                      </a>
                    </td>
                    <td className="mono" title={e.leader_wallet}>
                      {e.leader_handle?.trim() || shortAddress(e.leader_wallet)}
                    </td>
                    <td>
                      <span className={`badge ${eventBadgeClass(e.event_type)}`}>
                        {e.event_type}
                      </span>
                    </td>
                    <td className="mono">{e.skip_reason ?? "—"}</td>
                    <td className="mono">{fmtSize(e.size_eth)}</td>
                    <td>{e.venue ? e.venue.toUpperCase() : "—"}</td>
                    <td className={`mono ${e.ws_to_broadcast_ms != null && e.ws_to_broadcast_ms > 800 ? "yellow" : ""}`}>
                      {fmtMs(e.ws_to_broadcast_ms)}
                    </td>
                    <td
                      className={`mono ${
                        e.block_lag == null
                          ? ""
                          : e.block_lag <= 2
                            ? "green"
                            : e.block_lag <= 6
                              ? "yellow"
                              : "red"
                      }`}
                    >
                      {e.block_lag == null ? "—" : `+${e.block_lag}`}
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
