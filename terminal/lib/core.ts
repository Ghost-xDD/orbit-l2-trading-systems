/**
 * Server-side fetch helpers for `core`'s HTTP API (live wallet balance +
 * live pool prices). Each call degrades gracefully on failure — a core-down
 * or RPC error must render as a visible "unavailable" state on the
 * dashboard, never a thrown page error.
 */

const CORE_HTTP = process.env.CORE_HTTP ?? "http://localhost:8080";
// Must match the core's RADAR_ADMIN_TOKEN (see server::require_admin_token)
// once that's set, or every /wallet/balance call starts 401ing. Runs
// server-side only (this module is never imported into client code), so
// it's safe to read directly from the Next.js server's own env.
const ADMIN_TOKEN = process.env.RADAR_ADMIN_TOKEN ?? "";

export type WalletAddrBalance = {
  address: string;
  eth: number;
  weth: number;
};

export type WalletBalance = {
  configured: boolean;
  hot_wallet: WalletAddrBalance | null;
  /** V3 RadarSwapper — float is WETH. */
  swapper: WalletAddrBalance | null;
  /** V2 RadarSwapperV2 — float is WETH. Absent on older cores. */
  swapper_v2?: WalletAddrBalance | null;
  /** V4 RadarSwapperV4 — float is native ETH. Absent on older cores. */
  swapper_v4?: WalletAddrBalance | null;
};

const UNCONFIGURED_BALANCE: WalletBalance = {
  configured: false,
  hot_wallet: null,
  swapper: null,
  swapper_v2: null,
  swapper_v4: null,
};

/** Live ETH+WETH for hot wallet + V2/V3/V4 swappers (when configured). */
export async function getWalletBalance(): Promise<WalletBalance> {
  try {
    const res = await fetch(`${CORE_HTTP}/wallet/balance`, {
      cache: "no-store",
      headers: ADMIN_TOKEN ? { authorization: `Bearer ${ADMIN_TOKEN}` } : {},
    });
    if (!res.ok) throw new Error(`core /wallet/balance returned ${res.status}`);
    return (await res.json()) as WalletBalance;
  } catch (e) {
    console.error("getWalletBalance failed", e);
    return UNCONFIGURED_BALANCE;
  }
}

/**
 * Batched live pool price (WETH per token) for a set of token addresses —
 * `null` per-token on a failed lookup. Never throws; on a total core/RPC
 * outage every requested token maps to `null` so callers can render
 * "price unavailable" per row instead of crashing the page.
 */
export async function getLivePrices(tokens: string[]): Promise<Record<string, number | null>> {
  if (tokens.length === 0) return {};
  try {
    const res = await fetch(`${CORE_HTTP}/chain/prices`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ tokens }),
      cache: "no-store",
    });
    if (!res.ok) throw new Error(`core /chain/prices returned ${res.status}`);
    return (await res.json()) as Record<string, number | null>;
  } catch (e) {
    console.error("getLivePrices failed", e);
    return Object.fromEntries(tokens.map((t) => [t, null]));
  }
}

// ---- Admin proxy (Live Ops panel) ------------------------------------------
//
// Everything below is called ONLY from `app/api/admin/*` route handlers —
// never directly from a client component — so `ADMIN_TOKEN` never crosses
// the server/browser boundary. The browser instead calls same-origin
// `/api/admin/*`, which is itself gated by `middleware.ts`'s Basic Auth; the
// two secrets (`DASHBOARD_BASIC_AUTH_*` and `RADAR_ADMIN_TOKEN`) are
// deliberately independent so a leak of one doesn't hand out the other.

export type CoreProxyResult = { status: number; body: unknown };

/** Forward one admin action to core with the bearer token attached, never throwing. */
async function coreAdminFetch(path: string, init?: RequestInit): Promise<CoreProxyResult> {
  try {
    const res = await fetch(`${CORE_HTTP}${path}`, {
      ...init,
      headers: {
        "content-type": "application/json",
        ...(ADMIN_TOKEN ? { authorization: `Bearer ${ADMIN_TOKEN}` } : {}),
      },
      cache: "no-store",
    });
    const text = await res.text();
    let body: unknown = text || null;
    try {
      body = text ? JSON.parse(text) : null;
    } catch {
      // core returned a plain-text error body (e.g. a 401/409/500 message,
      // not JSON) — pass it through as-is rather than failing the proxy.
    }
    return { status: res.status, body };
  } catch (e) {
    console.error(`coreAdminFetch ${path} failed`, e);
    return { status: 502, body: { error: "core unreachable" } };
  }
}

export function coreGetControl(): Promise<CoreProxyResult> {
  return coreAdminFetch("/control", { method: "GET" });
}

/** Core `/health` — supervised task heartbeats (incl. `leader_watcher`). */
export function coreGetHealth(): Promise<CoreProxyResult> {
  return coreAdminFetch("/health", { method: "GET" });
}

/** Control row as returned by `GET /control` (and toggle POST responses). */
export type ControlView = {
  mode: string;
  killed: boolean;
  copy_allow_v4: boolean;
  copy_allow_v2: boolean;
  float_rebalance_enabled: boolean;
  copy_solo_enabled: boolean;
  copy_cluster_enabled: boolean;
  copy_fast_path: boolean;
};

/** One `cluster_events` row from `GET /cluster-events` (migration `0041`). */
export type ClusterEvent = {
  id: number;
  timestamp_ms: number;
  token: string;
  leader_wallet: string;
  leader_handle: string | null;
  tx_hash: string;
  event_type: string;
  skip_reason: string | null;
  size_eth: number | null;
  venue: string | null;
  ws_to_broadcast_ms: number | null;
  block_lag: number | null;
  cluster_window_id: string | null;
  created_at_unix: number;
};

export type CoreHealthReport = {
  status: string;
  tasks: Array<{
    name: string;
    healthy: boolean;
    last_beat_secs: number;
    threshold_secs: number;
  }>;
};

export function coreSetMode(mode: string): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/mode", { method: "POST", body: JSON.stringify({ mode }) });
}

export function coreSetKill(killed: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/kill", { method: "POST", body: JSON.stringify({ killed }) });
}

/** Admin-dashboard toggle for V4 live entries (`control.copy_allow_v4`). Off = no new V4 capital; exits stay up. */
export function coreSetCopyAllowV4(enabled: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/copy-allow-v4", { method: "POST", body: JSON.stringify({ enabled }) });
}

/** Admin-dashboard toggle for V2 live entries (`control.copy_allow_v2`). Off = no new V2 capital; exits stay up. */
export function coreSetCopyAllowV2(enabled: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/copy-allow-v2", { method: "POST", body: JSON.stringify({ enabled }) });
}

/** Admin-dashboard toggle for the Hot/V2/V3/V4 autorebalancer
 * (`control.float_rebalance_enabled`). Off = float only moves via manual
 * `/wallet/transfer`; on = the periodic tick + post-skip reactive trigger
 * can move it automatically per `FLOAT_MIN_*`/`FLOAT_TARGET_*`. */
export function coreSetFloatRebalanceEnabled(enabled: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/float-rebalance", { method: "POST", body: JSON.stringify({ enabled }) });
}

/** Admin-dashboard toggle for solo-copy live entries (`control.copy_solo_enabled`). Default on. */
export function coreSetCopySolo(enabled: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/copy-solo", { method: "POST", body: JSON.stringify({ enabled }) });
}

/** Admin-dashboard toggle for cluster-mode entries (`control.copy_cluster_enabled`). Default off. */
export function coreSetCopyCluster(enabled: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/copy-cluster", { method: "POST", body: JSON.stringify({ enabled }) });
}

/** Admin-dashboard toggle for feed fast-path (`control.copy_fast_path`). Default off. */
export function coreSetCopyFastPath(enabled: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/copy-fast-path", { method: "POST", body: JSON.stringify({ enabled }) });
}

/** Move float between hot / V2 / V3 / V4 via core `POST /wallet/transfer`. */
export function coreWalletTransfer(body: {
  from: "hot" | "v2" | "v3" | "v4";
  to: "hot" | "v2" | "v3" | "v4";
  amount_eth: number;
}): Promise<CoreProxyResult> {
  return coreAdminFetch("/wallet/transfer", {
    method: "POST",
    body: JSON.stringify(body),
  });
}

export function coreListPending(): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/pending", { method: "GET" });
}

export function coreDecidePending(action: "approve" | "reject", id: number): Promise<CoreProxyResult> {
  return coreAdminFetch(`/control/${action}`, { method: "POST", body: JSON.stringify({ id }) });
}

export function coreForceClose(positionId: number): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/force-close", {
    method: "POST",
    body: JSON.stringify({ position_id: positionId }),
  });
}

// ---- Risk limits admin (A7, 2026-07-26 copytrade-paper-to-live plan) ------
//
// Exposure caps, runtime-editable from the dashboard instead of an env var
// read once at boot — see `execution::entry::ExposureLimits::from_control`.
// `null` in any override field means "use the Config/env default for that
// field", which is exactly what makes per-field "reset to default" possible.

export type RiskLimitsOverride = {
  max_concurrent_positions: number | null;
  max_total_at_risk_weth: number | null;
  per_token_max_weth: number | null;
  daily_loss_breaker_weth: number | null;
};

export type EffectiveLimits = {
  max_concurrent_positions: number;
  max_total_at_risk_weth: number;
  per_token_max_weth: number;
  daily_loss_breaker_weth: number;
};

export type RiskLimitsView = {
  effective: EffectiveLimits;
  defaults: EffectiveLimits;
  overrides: RiskLimitsOverride;
};

export function coreGetRiskLimits(): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/risk-limits", { method: "GET" });
}

/** Set (or, for any `null` field, reset to the `Config` default) the
 * exposure-cap overrides. Per-field, not all-or-nothing. */
export function coreSetRiskLimits(limits: RiskLimitsOverride): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/risk-limits", { method: "POST", body: JSON.stringify(limits) });
}

// ---- Cluster params admin (dashboard-editable sizes + window) -------------
//
// Live knobs for cluster scout/confirm sizes, window length, and NEO min-buy.
// Core validates ranges; Save applies on the next signal (no restart).

export type ClusterParams = {
  scout_weth: number;
  confirm_weth: number;
  window_secs: number;
  neo_min_buy_weth: number;
  /** Personal-TP multiple for cluster_hold bags. */
  tp_mult: number;
  /** % sold at tp_mult; remainder held for either wallet. */
  tp_pct: number;
  /** Stranded-capital backstop for cluster bags (seconds). */
  max_hold_secs: number;
};

export function coreGetClusterParams(): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/cluster-params", { method: "GET" });
}

export function coreSetClusterParams(p: ClusterParams): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/cluster-params", {
    method: "POST",
    body: JSON.stringify(p),
  });
}

// ---- Copytrade roster admin (M4 — "Runtime-editable roster") ---------------

export type LeaderConfig = {
  address: string;
  handle: string;
  enabled: boolean;
  size_weth: number;
  mc_floor_weth: number | null;
  mc_ceiling_weth: number | null;
  min_buy_weth: number;
  /** See core's `types::VALID_EXIT_MODES` doc comment for what each means.
   * `mirror_proportional` and `follow_leader` are B3-0/B3 (2026-07-26 plan). */
  exit_mode: "mirror" | "mirror_proportional" | "backstop_only" | "tp_half_hold" | "follow_leader";
  copy_gate_enabled: boolean;
  max_revm_price_gap_bps: number;
  max_haircut_bps: number;
  /** Refuse a new copy-entry for any token this leader has ever been copied
   * into before (open OR closed). */
  prevent_reentry: boolean;
  /** `exit_mode === "tp_half_hold"` only: sell `personal_tp_pct`% at
   * `personal_tp_mult`x entry, then hold the remainder for a leader-sell
   * mirror. */
  personal_tp_mult: number;
  personal_tp_pct: number;
  /** Per-leader time-decay ceiling in seconds. `null` = inherit the global
   * `MAX_HOLD_SECS` (which non-copytrade positions also use). */
  max_hold_secs: number | null;
  /** When false, skip the global −40% stop-loss for new positions from this
   * leader. Default true. Independent of exit_mode. */
  stop_loss_enabled: boolean;
  /** How an enabled wallet is used: solo live-copy, cluster signal, or both.
   * See core `VALID_COPY_ROLES` / migration `0044`. */
  copy_role: "solo" | "cluster_signal" | "both";
};

export type LeaderView = LeaderConfig & {
  open_positions: number;
  realized_pnl_weth: number;
};

export function coreListLeaders(): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/leaders", { method: "GET" });
}

/** Add or edit one leader — upsert, keyed on `address`. */
export function coreUpsertLeader(leader: LeaderConfig): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/leaders", { method: "POST", body: JSON.stringify(leader) });
}

export function coreToggleLeader(address: string, enabled: boolean): Promise<CoreProxyResult> {
  return coreAdminFetch("/control/leaders/toggle", { method: "POST", body: JSON.stringify({ address, enabled }) });
}

export function coreDeleteLeader(address: string): Promise<CoreProxyResult> {
  return coreAdminFetch(`/control/leaders/${encodeURIComponent(address)}`, { method: "DELETE" });
}

export type LeaderTradeView = {
  id: number;
  leader: string;
  /** Roster handle for `leader` when still enrolled; dashboard prefers this
   * over the raw address. */
  leader_handle: string | null;
  token: string;
  side: "buy" | "sell";
  actionable: boolean;
  leader_price_weth: number | null;
  leader_mc_weth: number | null;
  /** Absolute WETH the leader spent (buy) or received from the swap (sell). */
  leader_size_weth: number | null;
  our_mark_price_weth: number | null;
  our_revm_price_weth: number | null;
  haircut_bps: number | null;
  slippage_bps: number | null;
  our_size_weth: number | null;
  position_id: number | null;
  position_state: string | null;
  /** Wall-clock ms between our WS feed learning about this trade and the
   * block that mined it. `null` for trades observed before this was wired
   * up, or where the block-timestamp fetch failed. */
  latency_ms: number | null;
  tx_hash: string | null;
  gate_reason: string | null;
  ws_arrival_ms: number | null;
  ws_to_receipt_ms: number | null;
  ws_to_classified_ms: number | null;
  ws_to_decision_ms: number | null;
  ws_to_sim_ms: number | null;
  ws_to_position_ms: number | null;
  ws_to_mark_ms: number | null;
  /** A6 (2026-07-26 copytrade-paper-to-live plan): ws-arrival to
   * `execute_buy` returning (sign + broadcast + receipt wait). `null` for
   * paper entries (nothing sent) and trades from before this was wired up. */
  ws_to_tx_sent_ms: number | null;
  /** B2 (2026-07-26 plan): set when this trade produced a confirm-mode
   * proposal instead of (yet) a position. */
  pending_entry_id: number | null;
  created_at_unix: number;
  /** Venue-agnostic route provenance (2026-07-24 plan): "v2" | "v3" | "v4" |
   * "unknown" | null (never route-resolved, e.g. dust-filtered before
   * resolution ran). Only "v3" trades ever get copied — see
   * `resolve_source`/`route_confidence` for how sure we are of this. */
  venue: string | null;
  resolve_source: string | null;
  route_confidence: string | null;
  /** Best-effort ERC-20 symbol (e.g. "PEPE"), `null` if never resolved —
   * the dashboard falls back to the short address. */
  token_symbol: string | null;
};

/** One page of leader trades from `GET /control/leader-trades`. */
export type LeaderTradesPage = {
  items: LeaderTradeView[];
  total: number;
};

/** The leader's own observed fills — not just our resulting position. See
 * `Store::list_leader_trades`'s doc comment. */
export function coreListLeaderTrades(limit = 10, offset = 0): Promise<CoreProxyResult> {
  return coreAdminFetch(`/control/leader-trades?limit=${limit}&offset=${offset}`, { method: "GET" });
}

/** Cluster audit trail from `GET /cluster-events` (migration `0041`). */
export function coreGetClusterEvents(params?: {
  limit?: number;
  token?: string;
  leader_wallet?: string;
  event_type?: string;
  skip_reason?: string;
  since_ms?: number;
  until_ms?: number;
}): Promise<CoreProxyResult> {
  const qs = new URLSearchParams();
  if (params?.limit != null) qs.set("limit", String(params.limit));
  if (params?.token) qs.set("token", params.token);
  if (params?.leader_wallet) qs.set("leader_wallet", params.leader_wallet);
  if (params?.event_type) qs.set("event_type", params.event_type);
  if (params?.skip_reason) qs.set("skip_reason", params.skip_reason);
  if (params?.since_ms != null) qs.set("since_ms", String(params.since_ms));
  if (params?.until_ms != null) qs.set("until_ms", String(params.until_ms));
  const q = qs.toString();
  return coreAdminFetch(`/cluster-events${q ? `?${q}` : ""}`, { method: "GET" });
}
