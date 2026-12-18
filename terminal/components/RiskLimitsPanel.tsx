"use client";

import { useEffect, useState } from "react";
import { RiskLimitsOverride, RiskLimitsView } from "@/lib/core";
import { getAdmin, postAdmin } from "@/lib/adminActions";

const EMPTY_OVERRIDE: RiskLimitsOverride = {
  max_concurrent_positions: null,
  max_total_at_risk_weth: null,
  per_token_max_weth: null,
  daily_loss_breaker_weth: null,
};

type FieldKey = keyof RiskLimitsOverride;

const FIELDS: { key: FieldKey; label: string; unit: string; step: string }[] = [
  { key: "max_concurrent_positions", label: "Max concurrent positions", unit: "", step: "1" },
  { key: "max_total_at_risk_weth", label: "Max total at risk", unit: "WETH", step: "0.001" },
  { key: "per_token_max_weth", label: "Per-token cap", unit: "WETH", step: "0.001" },
  { key: "daily_loss_breaker_weth", label: "Daily loss breaker", unit: "WETH", step: "0.001" },
];

/** A7 (2026-07-26 copytrade-paper-to-live plan): exposure caps, editable
 * live from the dashboard instead of an env var read once at boot — see
 * `execution::entry::ExposureLimits::from_control`. Every write goes
 * through `/api/admin/risk-limits` (same-origin, Basic-Auth-gated), which
 * proxies to core's `require_admin_token`-gated `/control/risk-limits`.
 * Each field's "Reset" clears just that one column back to the `Config`
 * default (`null`) — never an all-or-nothing reset. */
export function RiskLimitsPanel() {
  const [view, setView] = useState<RiskLimitsView | null>(null);
  const [form, setForm] = useState<RiskLimitsOverride>(EMPTY_OVERRIDE);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  async function refresh() {
    try {
      const data = await getAdmin<RiskLimitsView>("risk-limits");
      setView(data);
      setForm(data.overrides);
      setError(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  useEffect(() => {
    refresh();
  }, []);

  async function submitForm(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    setError(null);
    try {
      await postAdmin("risk-limits", form);
      await refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }

  function resetField(key: FieldKey) {
    setForm((f) => ({ ...f, [key]: null }));
  }

  return (
    <div className="risk-limits-panel">
      <div className="section-subtitle">Risk limits</div>
      {error && <div className="admin-error">⚠️ {error}</div>}
      {!view ? (
        <div className="empty compact">Loading…</div>
      ) : (
        <form className="leaders-form" onSubmit={submitForm}>
          <div className="leaders-form-grid">
            {FIELDS.map(({ key, label, unit, step }) => {
              const isOverridden = form[key] != null;
              const defaultValue = view.defaults[key];
              return (
                <label key={key}>
                  {label} {unit && `(${unit})`}
                  <div className="risk-limit-field">
                    <input
                      type="number"
                      step={step}
                      min="0"
                      value={form[key] ?? ""}
                      placeholder={`default: ${defaultValue}`}
                      onChange={(e) =>
                        setForm((f) => ({
                          ...f,
                          [key]: e.target.value === "" ? null : Number(e.target.value),
                        }))
                      }
                    />
                    <button
                      type="button"
                      className="confirm-btn"
                      disabled={!isOverridden}
                      onClick={() => resetField(key)}
                      title={`Reset to the Config default (${defaultValue})`}
                    >
                      Reset
                    </button>
                  </div>
                  <span className="leaders-addr">
                    {isOverridden ? "custom" : `using default (${defaultValue})`} · effective: {view.effective[key]}
                  </span>
                </label>
              );
            })}
          </div>
          <div className="leaders-form-actions">
            <button type="submit" className="confirm-btn mode-btn-active" disabled={saving}>
              {saving ? "Saving…" : "Save changes"}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}
