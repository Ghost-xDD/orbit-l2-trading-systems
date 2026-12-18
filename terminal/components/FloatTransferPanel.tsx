"use client";

import { useState } from "react";
import { useRouter } from "next/navigation";
import type { WalletBalance } from "@/lib/core";
import { ConfirmButton } from "./ConfirmButton";

/** Mirror of core `HOT_GAS_FLOOR_ETH` — UX only; core still enforces. */
const HOT_GAS_FLOOR = 0.005;

type Bucket = "hot" | "v2" | "v3" | "v4";

const BUCKETS: { value: Bucket; label: string }[] = [
  { value: "hot", label: "Hot" },
  { value: "v2", label: "V2" },
  { value: "v3", label: "V3" },
  { value: "v4", label: "V4" },
];

/** Exact preview strings from core `treasury::preview`. V2 only pairs with Hot
 * (no V2↔V3 / V2↔V4 hops — those are `InvalidPair` on the core side). */
const PREVIEW: Record<string, string> = {
  "hot:v2": "Hot → V2: send ETH, then wrap",
  "hot:v3": "Hot → V3: send ETH, then wrap",
  "hot:v4": "Hot → V4: send ETH",
  "v2:hot": "V2 → Hot: sweep WETH",
  "v3:hot": "V3 → Hot: sweep WETH",
  "v4:hot": "V4 → Hot: sweep ETH",
  "v3:v4": "V3 → V4: sweep WETH, unwrap on hot, send ETH",
  "v4:v3": "V4 → V3: sweep ETH, send to V3, wrap",
};

function bucketAvailable(balance: WalletBalance, bucket: Bucket): boolean {
  if (bucket === "hot") return balance.hot_wallet != null;
  if (bucket === "v2") return balance.swapper_v2 != null;
  if (bucket === "v3") return balance.swapper != null;
  return balance.swapper_v4 != null;
}

function spendable(balance: WalletBalance, from: Bucket): number {
  if (from === "hot") {
    return Math.max(0, (balance.hot_wallet?.eth ?? 0) - HOT_GAS_FLOOR);
  }
  if (from === "v2") return balance.swapper_v2?.weth ?? 0;
  if (from === "v3") return balance.swapper?.weth ?? 0;
  return balance.swapper_v4?.eth ?? 0;
}

function spendableUnit(from: Bucket): string {
  return from === "v2" || from === "v3" ? "WETH" : "ETH";
}

type TransferOk = { ok?: boolean; txs?: string[] };

class WalletTransferError extends Error {
  txs: string[];
  constructor(message: string, txs: string[]) {
    super(message);
    this.name = "WalletTransferError";
    this.txs = txs;
  }
}

/** Dedicated fetch so 502 partial bodies can surface completed `txs`. */
async function postWalletTransfer(body: {
  from: Bucket;
  to: Bucket;
  amount_eth: number;
}): Promise<TransferOk> {
  const res = await fetch("/api/admin/wallet-transfer", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const text = await res.text();
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = text;
    }
  }
  if (!res.ok) {
    const obj = parsed && typeof parsed === "object" ? (parsed as Record<string, unknown>) : null;
    const message =
      obj && typeof obj.error === "string"
        ? obj.error
        : typeof parsed === "string" && parsed
          ? parsed
          : `request failed (${res.status})`;
    const txs = Array.isArray(obj?.txs)
      ? obj.txs.filter((t): t is string => typeof t === "string" && Boolean(t))
      : [];
    throw new WalletTransferError(message, txs);
  }
  return (parsed ?? {}) as TransferOk;
}

/**
 * Collapsed-by-default float mover under the Hot / V2 / V3 / V4 balance cards.
 * Posts through `/api/admin/wallet-transfer` → core `POST /wallet/transfer`.
 */
export function FloatTransferPanel({ balance }: { balance: WalletBalance }) {
  const router = useRouter();
  const [open, setOpen] = useState(false);
  const [from, setFrom] = useState<Bucket>("hot");
  const [to, setTo] = useState<Bucket>("v2");
  const [amount, setAmount] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [lastTxs, setLastTxs] = useState<string | null>(null);

  if (!balance.configured) return null;

  const available = spendable(balance, from);
  const preview = PREVIEW[`${from}:${to}`] ?? null;
  const amountNum = Number(amount);
  const canSubmit =
    from !== to &&
    bucketAvailable(balance, from) &&
    bucketAvailable(balance, to) &&
    preview != null &&
    Number.isFinite(amountNum) &&
    amountNum > 0 &&
    amountNum <= available;

  async function transfer() {
    setError(null);
    try {
      const result = await postWalletTransfer({
        from,
        to,
        amount_eth: amountNum,
      });
      const txs = Array.isArray(result.txs) ? result.txs.filter(Boolean).join(", ") : "";
      setLastTxs(txs || "transfer ok");
      setAmount("");
      setOpen(false);
      router.refresh();
    } catch (e) {
      if (e instanceof WalletTransferError) {
        const partial = e.txs.length ? ` (completed: ${e.txs.join(", ")})` : "";
        setError(`${e.message}${partial}`);
        if (e.txs.length) setLastTxs(e.txs.join(", "));
      } else {
        setError(e instanceof Error ? e.message : String(e));
      }
    }
  }

  return (
    <div className="float-transfer-panel">
      <button
        type="button"
        className="float-transfer-toggle"
        onClick={() => {
          setOpen((v) => !v);
          setError(null);
        }}
        aria-expanded={open}
      >
        Move float
      </button>
      {lastTxs && !open && (
        <div className="float-transfer-result mono" title={lastTxs}>
          {lastTxs}
        </div>
      )}
      {open && (
        <div className="float-transfer-body leaders-form">
          <div className="leaders-form-grid">
            <label>
              From
              <select
                value={from}
                onChange={(e) => {
                  const next = e.target.value as Bucket;
                  setFrom(next);
                  if (next === to || !PREVIEW[`${next}:${to}`]) {
                    const alt = BUCKETS.find(
                      (b) =>
                        b.value !== next &&
                        bucketAvailable(balance, b.value) &&
                        PREVIEW[`${next}:${b.value}`]
                    );
                    if (alt) setTo(alt.value);
                  }
                }}
              >
                {BUCKETS.map(({ value, label }) => (
                  <option key={value} value={value} disabled={!bucketAvailable(balance, value)}>
                    {label}
                    {!bucketAvailable(balance, value) ? " (unavailable)" : ""}
                  </option>
                ))}
              </select>
            </label>
            <label>
              To
              <select value={to} onChange={(e) => setTo(e.target.value as Bucket)}>
                {BUCKETS.map(({ value, label }) => {
                  const same = value === from;
                  const missing = !bucketAvailable(balance, value);
                  const unsupported = !same && !PREVIEW[`${from}:${value}`];
                  return (
                    <option key={value} value={value} disabled={same || missing || unsupported}>
                      {label}
                      {same
                        ? " (same)"
                        : missing
                          ? " (unavailable)"
                          : unsupported
                            ? " (no path)"
                            : ""}
                    </option>
                  );
                })}
              </select>
            </label>
            <label>
              Amount (ETH)
              <input
                type="number"
                step="0.001"
                min="0"
                value={amount}
                onChange={(e) => setAmount(e.target.value)}
                placeholder={`spendable ${available.toFixed(4)} ${spendableUnit(from)}`}
              />
              <span className="leaders-addr">
                spendable {available.toFixed(4)} {spendableUnit(from)}
                {from === "hot" ? ` (hot − ${HOT_GAS_FLOOR} gas floor)` : ""}
              </span>
            </label>
          </div>
          <div className="float-transfer-preview">
            {preview ?? "Choose a valid from → to pair"}
          </div>
          <div className="leaders-form-actions">
            <ConfirmButton
              label="Transfer"
              confirmLabel="Confirm transfer?"
              className="mode-btn mode-btn-active"
              disabled={!canSubmit}
              onConfirm={transfer}
            />
          </div>
          {error && <div className="admin-error">⚠️ {error}</div>}
        </div>
      )}
    </div>
  );
}
