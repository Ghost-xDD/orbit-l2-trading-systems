"use client";

import { useEffect, useState } from "react";
import { LeaderConfig, LeaderView } from "@/lib/core";
import { deleteAdmin, getAdmin, postAdmin } from "@/lib/adminActions";
import { ConfirmButton } from "./ConfirmButton";

function shortAddress(address: string): string {
  return `${address.slice(0, 6)}…${address.slice(-4)}`;
}

function gmgnLeaderUrl(address: string): string {
  return `https://gmgn.ai/robinhood/address/${address.toLowerCase()}`;
}

const EMPTY_FORM: LeaderConfig = {
  address: "",
  handle: "",
  enabled: true,
  size_weth: 0.005,
  mc_floor_weth: null,
  mc_ceiling_weth: null,
  min_buy_weth: 0,
  exit_mode: "mirror",
  copy_gate_enabled: true,
  max_revm_price_gap_bps: 2500,
  max_haircut_bps: 350,
  prevent_reentry: false,
  personal_tp_mult: 2,
  personal_tp_pct: 50,
  max_hold_secs: null,
  stop_loss_enabled: true,
  copy_role: "solo",
};

function holdLabel(secs: number | null): string {
  if (secs == null) return "global";
  if (secs % 3600 === 0) return `${secs / 3600}h`;
  if (secs % 60 === 0) return `${secs / 60}m`;
  return `${secs}s`;
}

/** Runtime-editable copytrade roster panel — see the plan's "Runtime-editable
 * roster" section. Every write goes through `/api/admin/leaders*` (same-origin,
 * Basic-Auth-gated), which proxies to core's `require_admin_token`-gated
 * `/control/leaders*`. Disabling/removing a leader here only stops NEW
 * entries — any position it already opened keeps its normal exit policy
 * until it closes (core enforces this; nothing to do here). */
export function LeadersPanel() {
  const [rows, setRows] = useState<LeaderView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [form, setForm] = useState<LeaderConfig>(EMPTY_FORM);
  const [editing, setEditing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [busyAddress, setBusyAddress] = useState<string | null>(null);

  async function refresh() {
    try {
      const data = await getAdmin<LeaderView[]>("leaders");
      setRows(data);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  useEffect(() => {
    refresh();
  }, []);

  function startEdit(leader: LeaderView) {
    setForm({
      address: leader.address,
      handle: leader.handle,
      enabled: leader.enabled,
      size_weth: leader.size_weth,
      mc_floor_weth: leader.mc_floor_weth,
      mc_ceiling_weth: leader.mc_ceiling_weth,
      min_buy_weth: leader.min_buy_weth,
      exit_mode: leader.exit_mode,
      copy_gate_enabled: leader.copy_gate_enabled,
      max_revm_price_gap_bps: leader.max_revm_price_gap_bps,
      max_haircut_bps: leader.max_haircut_bps,
      prevent_reentry: leader.prevent_reentry,
      personal_tp_mult: leader.personal_tp_mult,
      personal_tp_pct: leader.personal_tp_pct,
      max_hold_secs: leader.max_hold_secs,
      stop_loss_enabled: leader.stop_loss_enabled !== false,
      copy_role: leader.copy_role ?? "solo",
    });
    setEditing(true);
  }

  function resetForm() {
    setForm(EMPTY_FORM);
    setEditing(false);
  }

  async function submitForm(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    setError(null);
    try {
      await postAdmin("leaders", form);
      resetForm();
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }

  async function toggle(leader: LeaderView) {
    setBusyAddress(leader.address);
    setError(null);
    try {
      await postAdmin("leaders/toggle", { address: leader.address, enabled: !leader.enabled });
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyAddress(null);
    }
  }

  async function toggleReentry(leader: LeaderView) {
    setBusyAddress(leader.address);
    setError(null);
    try {
      const { open_positions, realized_pnl_weth, ...config } = leader;
      void open_positions;
      void realized_pnl_weth;
      await postAdmin("leaders", { ...config, prevent_reentry: !leader.prevent_reentry });
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyAddress(null);
    }
  }

  async function remove(leader: LeaderView) {
    setBusyAddress(leader.address);
    setError(null);
    try {
      await deleteAdmin(`leaders/${leader.address}`);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusyAddress(null);
    }
  }

  return (
    <div className="leaders-panel">
      <div className="section-subtitle">Copytrade roster{rows ? ` (${rows.length})` : ""}</div>
      {error && <div className="admin-error">⚠️ {error}</div>}

      <div className="table-wrap leaders-table">
        <table>
          <thead>
            <tr>
              <th>Leader</th>
              <th>Role</th>
              <th>Size</th>
              <th>MC floor</th>
              <th>MC ceiling</th>
              <th>Min buy</th>
              <th>Exit mode</th>
              <th>Max hold</th>
              <th>Stop loss</th>
              <th>Gate</th>
              <th>Reentry</th>
              <th>Open</th>
              <th>Realized PnL</th>
              <th>Status</th>
              <th>Actions</th>
            </tr>
          </thead>
          <tbody>
            {!rows || rows.length === 0 ? (
              <tr>
                <td colSpan={15}>
                  <div className="empty compact">{rows ? "No leaders in the roster yet." : "Loading…"}</div>
                </td>
              </tr>
            ) : (
              rows.map((l) => (
                <tr key={l.address}>
                  <td>
                    <a
                      href={gmgnLeaderUrl(l.address)}
                      target="_blank"
                      rel="noopener noreferrer"
                      title="Open GMGN profile"
                    >
                      {l.handle}
                    </a>
                    <div className="mono leaders-addr">
                      <a
                        href={gmgnLeaderUrl(l.address)}
                        target="_blank"
                        rel="noopener noreferrer"
                        title={l.address}
                      >
                        {shortAddress(l.address)}
                      </a>
                    </div>
                  </td>
                  <td title="solo = live-copy; cluster_signal = NEO/Yoda scout only; both = both">
                    {l.copy_role ?? "solo"}
                  </td>
                  <td>{l.size_weth.toFixed(4)} WETH</td>
                  <td>{l.mc_floor_weth != null ? `${l.mc_floor_weth} WETH` : "—"}</td>
                  <td>{l.mc_ceiling_weth != null ? `${l.mc_ceiling_weth} WETH` : "—"}</td>
                  <td>{l.min_buy_weth.toFixed(4)} WETH</td>
                  <td>
                    {l.exit_mode}
                    {l.exit_mode === "tp_half_hold" && (
                      <div className="leaders-addr">
                        {l.personal_tp_pct}% @ {l.personal_tp_mult}x, hold rest
                      </div>
                    )}
                    {l.exit_mode === "follow_leader" && (
                      <div className="leaders-addr">no TP ladder — exits only on leader sell</div>
                    )}
                  </td>
                  <td title={l.max_hold_secs == null ? "Inherits the global MAX_HOLD_SECS" : `${l.max_hold_secs}s`}>
                    {holdLabel(l.max_hold_secs)}
                  </td>
                  <td title={l.stop_loss_enabled !== false ? "Global −40% stop applies" : "Stop loss off — exits via leader sell / rug / time decay"}>
                    {l.stop_loss_enabled !== false ? "on" : "off"}
                  </td>
                  <td>{l.copy_gate_enabled ? `${l.max_revm_price_gap_bps} / ${l.max_haircut_bps} bps` : "off"}</td>
                  <td>
                    <span className={`badge ${l.prevent_reentry ? "badge-pass" : "badge-reject"}`}>
                      {l.prevent_reentry ? "blocked" : "allowed"}
                    </span>
                  </td>
                  <td>{l.open_positions}</td>
                  <td className={l.realized_pnl_weth >= 0 ? "green" : "red"}>{l.realized_pnl_weth.toFixed(4)} WETH</td>
                  <td>
                    <span className={`badge ${l.enabled ? "badge-pass" : "badge-reject"}`}>
                      {l.enabled ? "enabled" : "disabled"}
                    </span>
                  </td>
                  <td>
                    <div className="leaders-row-actions">
                      <button type="button" className="confirm-btn" onClick={() => startEdit(l)}>
                        Edit
                      </button>
                      <ConfirmButton
                        label={l.enabled ? "Disable" : "Enable"}
                        confirmLabel={l.enabled ? "Confirm disable?" : "Confirm enable?"}
                        className="confirm-btn"
                        disabled={busyAddress === l.address}
                        onConfirm={() => toggle(l)}
                      />
                      <button
                        type="button"
                        className="confirm-btn reentry-toggle-btn"
                        disabled={busyAddress === l.address}
                        onClick={() => toggleReentry(l)}
                        title="Refuse a new copy-entry for any token already cycled through with this leader"
                      >
                        {l.prevent_reentry ? "Allow reentry" : "Block reentry"}
                      </button>
                      <ConfirmButton
                        label="Remove"
                        confirmLabel="Confirm remove?"
                        className="force-close-btn"
                        disabled={busyAddress === l.address}
                        onConfirm={() => remove(l)}
                      />
                    </div>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>

      <form className="leaders-form" onSubmit={submitForm}>
        <div className="section-subtitle">{editing ? `Editing ${form.handle || form.address}` : "Add a leader"}</div>
        <div className="leaders-form-grid">
          <label>
            Address
            <input
              type="text"
              value={form.address}
              placeholder="0x…"
              disabled={editing}
              required
              onChange={(e) => setForm((f) => ({ ...f, address: e.target.value }))}
            />
          </label>
          <label>
            Handle
            <input
              type="text"
              value={form.handle}
              required
              onChange={(e) => setForm((f) => ({ ...f, handle: e.target.value }))}
            />
          </label>
          <label>
            Size (WETH)
            <input
              type="number"
              step="0.0001"
              min="0"
              value={form.size_weth}
              required
              onChange={(e) => setForm((f) => ({ ...f, size_weth: Number(e.target.value) }))}
            />
          </label>
          <label>
            MC floor (WETH, optional)
            <input
              type="number"
              step="any"
              value={form.mc_floor_weth ?? ""}
              onChange={(e) => setForm((f) => ({ ...f, mc_floor_weth: e.target.value === "" ? null : Number(e.target.value) }))}
            />
          </label>
          <label>
            MC ceiling (WETH, optional)
            <input
              type="number"
              step="any"
              value={form.mc_ceiling_weth ?? ""}
              onChange={(e) => setForm((f) => ({ ...f, mc_ceiling_weth: e.target.value === "" ? null : Number(e.target.value) }))}
            />
          </label>
          <label>
            Min buy (WETH)
            <input
              type="number"
              step="0.0001"
              min="0"
              value={form.min_buy_weth}
              onChange={(e) => setForm((f) => ({ ...f, min_buy_weth: Number(e.target.value) }))}
            />
          </label>
          <label>
            Role
            <select
              value={form.copy_role}
              onChange={(e) =>
                setForm((f) => ({ ...f, copy_role: e.target.value as LeaderConfig["copy_role"] }))
              }
            >
              <option value="solo">solo (live-copy only)</option>
              <option value="cluster_signal">cluster_signal (watched, never solo-copied)</option>
              <option value="both">both (solo + cluster signal)</option>
            </select>
          </label>
          <label>
            Exit mode
            <select
              value={form.exit_mode}
              onChange={(e) => setForm((f) => ({ ...f, exit_mode: e.target.value as LeaderConfig["exit_mode"] }))}
            >
              <option value="mirror">mirror (ladder + 100% leader-sell override)</option>
              <option value="mirror_proportional">mirror_proportional (ladder + proportional leader-sell override)</option>
              <option value="backstop_only">backstop_only (ladder only, ignore leader sells)</option>
              <option value="tp_half_hold">tp_half_hold (personal TP, hold rest for leader)</option>
              <option value="follow_leader">follow_leader (no ladder — exit only on leader sell)</option>
            </select>
          </label>
          {form.exit_mode === "tp_half_hold" && (
            <>
              <label>
                Personal TP multiple (x entry)
                <input
                  type="number"
                  step="0.1"
                  min="1.01"
                  value={form.personal_tp_mult}
                  onChange={(e) => setForm((f) => ({ ...f, personal_tp_mult: Number(e.target.value) }))}
                />
              </label>
              <label>
                Personal TP sell %
                <input
                  type="number"
                  min="1"
                  max="100"
                  value={form.personal_tp_pct}
                  onChange={(e) => setForm((f) => ({ ...f, personal_tp_pct: Number(e.target.value) }))}
                />
              </label>
            </>
          )}
          {/* follow_leader's ONLY exit besides a leader sell/safety trip is
           * this time-decay backstop — surfaced right next to the mode
           * selection instead of the field's normal always-visible slot
           * lower in the form, so it isn't easy to forget it exists on a
           * mode where the global 6h default may be entirely wrong (a
           * follow_leader leader may reasonably be held for days). */}
          {form.exit_mode === "follow_leader" && (
            <label>
              Max hold (secs) — the only time-based exit for this mode
              <input
                type="number"
                min="60"
                max="86400"
                step="60"
                value={form.max_hold_secs ?? ""}
                placeholder="global"
                title="follow_leader has no TP ladder — this time-decay backstop and a leader sell are the only exits. Blank inherits the global MAX_HOLD_SECS, which is likely too short for a 'hold until the leader exits' strategy."
                onChange={(e) =>
                  setForm((f) => ({ ...f, max_hold_secs: e.target.value === "" ? null : Number(e.target.value) }))
                }
              />
            </label>
          )}
          {form.exit_mode !== "follow_leader" && (
            <label>
              Max hold (secs, blank = global)
              <input
                type="number"
                min="60"
                max="86400"
                step="60"
                value={form.max_hold_secs ?? ""}
                placeholder="global"
                title="Time-decay ceiling for this leader's positions. Blank inherits the global MAX_HOLD_SECS."
                onChange={(e) =>
                  setForm((f) => ({ ...f, max_hold_secs: e.target.value === "" ? null : Number(e.target.value) }))
                }
              />
            </label>
          )}
          <label>
            <input
              type="checkbox"
              checked={form.stop_loss_enabled}
              onChange={(e) => setForm((f) => ({ ...f, stop_loss_enabled: e.target.checked }))}
            />
            Stop loss (global −40%)
          </label>
          {!form.stop_loss_enabled && (
            <div className="leaders-addr">
              Stop loss off — new positions exit via leader sell, rug watchers, or time decay only.
            </div>
          )}
          <label>
            <input
              type="checkbox"
              checked={form.copy_gate_enabled}
              onChange={(e) => setForm((f) => ({ ...f, copy_gate_enabled: e.target.checked }))}
            />
            Simulated-fill gate
          </label>
          <label>
            Max price gap (bps)
            <input
              type="number"
              min="0"
              value={form.max_revm_price_gap_bps}
              disabled={!form.copy_gate_enabled}
              onChange={(e) => setForm((f) => ({ ...f, max_revm_price_gap_bps: Number(e.target.value) }))}
            />
          </label>
          <label>
            Max haircut (bps)
            <input
              type="number"
              min="0"
              value={form.max_haircut_bps}
              disabled={!form.copy_gate_enabled}
              onChange={(e) => setForm((f) => ({ ...f, max_haircut_bps: Number(e.target.value) }))}
            />
          </label>
          <label>
            <input
              type="checkbox"
              checked={form.prevent_reentry}
              onChange={(e) => setForm((f) => ({ ...f, prevent_reentry: e.target.checked }))}
            />
            Block reentry into already-copied tokens
          </label>
        </div>
        <div className="leaders-form-actions">
          <button type="submit" className="confirm-btn mode-btn-active" disabled={saving}>
            {saving ? "Saving…" : editing ? "Save changes" : "Add leader"}
          </button>
          {editing && (
            <button type="button" className="confirm-btn" onClick={resetForm} disabled={saving}>
              Cancel
            </button>
          )}
        </div>
      </form>
    </div>
  );
}
