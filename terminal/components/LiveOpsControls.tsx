"use client";

import { useState } from "react";
import { useRouter } from "next/navigation";
import { ConfirmButton } from "./ConfirmButton";
import { postAdmin } from "@/lib/adminActions";

const MODES = ["paper", "confirm", "auto"] as const;
type Mode = (typeof MODES)[number];

// Deliberately NOT "Confirm" for the `confirm` exec mode, even though
// that's its literal name — ConfirmButton's own armed state already reads
// "Confirm → X", so a mode button labeled bare "Confirm" sitting next to it
// looks like something is already asking to be confirmed (reported by an
// operator: "why do confirm options come up immediately, even on auto?").
const MODE_LABEL: Record<Mode, string> = {
  paper: "Paper",
  confirm: "Approve",
  auto: "Auto",
};

type Props = {
  mode: string;
  killed: boolean;
  copyAllowV4: boolean;
  copyAllowV2: boolean;
  floatRebalanceEnabled: boolean;
  copySoloEnabled: boolean;
  copyClusterEnabled: boolean;
  copyFastPath: boolean;
};

/** Interactive control banner: exec-mode switcher + kill switch + the V4/V2
 * live-entry allow toggles (`copy_allow_v4` / `copy_allow_v2`) + the
 * Hot/V2/V3/V4 autorebalancer toggle (`float_rebalance_enabled`) +
 * solo/cluster/fast-path execution mode toggles. Every write goes through
 * `/api/admin/*` (same-origin, Basic-Auth-gated) — see `lib/adminActions.ts`. */
export function LiveOpsControls({
  mode,
  killed,
  copyAllowV4,
  copyAllowV2,
  floatRebalanceEnabled,
  copySoloEnabled,
  copyClusterEnabled,
  copyFastPath,
}: Props) {
  const router = useRouter();
  const [error, setError] = useState<string | null>(null);

  async function switchMode(next: Mode) {
    setError(null);
    try {
      await postAdmin("mode", { mode: next });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleKill() {
    setError(null);
    try {
      await postAdmin("kill", { killed: !killed });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleCopyAllowV4() {
    setError(null);
    try {
      await postAdmin("copy-allow-v4", { enabled: !copyAllowV4 });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleCopyAllowV2() {
    setError(null);
    try {
      await postAdmin("copy-allow-v2", { enabled: !copyAllowV2 });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleFloatRebalance() {
    setError(null);
    try {
      await postAdmin("float-rebalance", { enabled: !floatRebalanceEnabled });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleCopySolo() {
    setError(null);
    try {
      await postAdmin("copy-solo", { enabled: !copySoloEnabled });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleCopyCluster() {
    setError(null);
    try {
      await postAdmin("copy-cluster", { enabled: !copyClusterEnabled });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  async function toggleCopyFastPath() {
    setError(null);
    try {
      await postAdmin("copy-fast-path", { enabled: !copyFastPath });
      router.refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  return (
    <div className="live-ops-controls">
      <div className="mode-switch-group" role="group" aria-label="Execution mode">
        {MODES.map((m) => (
          <ConfirmButton
            key={m}
            label={MODE_LABEL[m]}
            confirmLabel={`Confirm → ${MODE_LABEL[m]}`}
            className={`mode-btn${mode === m ? " mode-btn-active" : ""}`}
            disabled={mode === m}
            onConfirm={() => switchMode(m)}
          />
        ))}
      </div>
      <ConfirmButton
        label={killed ? "▶️ Resume trading" : "🛑 Kill switch"}
        confirmLabel={killed ? "Confirm resume?" : "Confirm KILL — exits all positions"}
        className={`kill-btn${killed ? " kill-btn-killed" : ""}`}
        onConfirm={toggleKill}
      />
      <ConfirmButton
        label={copyAllowV4 ? "🟢 V4 live: on" : "⚪ V4 live: off"}
        confirmLabel={
          copyAllowV4
            ? "Confirm disable V4 live entries? (open V4 positions keep exiting)"
            : "Confirm enable V4 live entries? (single-hop native ETH only — moves capital when float is funded)"
        }
        className={`mode-btn${copyAllowV4 ? " mode-btn-active" : ""}`}
        onConfirm={toggleCopyAllowV4}
      />
      <ConfirmButton
        label={copyAllowV2 ? "🟢 V2 live: on" : "⚪ V2 live: off"}
        confirmLabel={
          copyAllowV2
            ? "Confirm disable V2 live entries? (open V2 positions keep exiting)"
            : "Confirm enable V2 live entries? (WETH float on RadarSwapperV2 — moves capital when float is funded)"
        }
        className={`mode-btn${copyAllowV2 ? " mode-btn-active" : ""}`}
        onConfirm={toggleCopyAllowV2}
      />
      <ConfirmButton
        label={floatRebalanceEnabled ? "🟢 Autorebalance: on" : "⚪ Autorebalance: off"}
        confirmLabel={
          floatRebalanceEnabled
            ? "Confirm disable float autorebalancing? (manual /wallet/transfer still works)"
            : "Confirm enable float autorebalancing? (moves Hot/V2/V3/V4 float automatically per FLOAT_MIN_*/FLOAT_TARGET_* config)"
        }
        className={`mode-btn${floatRebalanceEnabled ? " mode-btn-active" : ""}`}
        onConfirm={toggleFloatRebalance}
      />
      <ConfirmButton
        label={copySoloEnabled ? "🟢 Solo copy: on" : "⚪ Solo copy: off"}
        confirmLabel={
          copySoloEnabled
            ? "Disable solo copy of solo/both-role enabled leaders?"
            : "Enable solo copy of solo/both-role enabled leaders? (skips cluster_signal wallets)"
        }
        className={`mode-btn${copySoloEnabled ? " mode-btn-active" : ""}`}
        onConfirm={toggleCopySolo}
      />
      <ConfirmButton
        label={copyClusterEnabled ? "🟢 Cluster mode: on" : "⚪ Cluster mode: off"}
        confirmLabel={
          copyClusterEnabled
            ? "Disable cluster mode?"
            : "Enable cluster mode (NEO×Yoda scout/confirm for cluster_signal/both wallets)?"
        }
        className={`mode-btn${copyClusterEnabled ? " mode-btn-active" : ""}`}
        onConfirm={toggleCopyCluster}
      />
      <ConfirmButton
        label={copyFastPath ? "🟢 Feed fast path: on" : "⚪ Feed fast path: off"}
        confirmLabel={
          copyFastPath
            ? "Disable feed fast path? (falls back to receipt-based copy)"
            : "Enable feed fast path? (broadcast before receipt on decode hit — solo path)"
        }
        className={`mode-btn${copyFastPath ? " mode-btn-active" : ""}`}
        onConfirm={toggleCopyFastPath}
      />
      {error && <div className="admin-error">⚠️ {error}</div>}
    </div>
  );
}
