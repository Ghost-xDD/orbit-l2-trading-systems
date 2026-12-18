export type PositionPnlInput = {
  state: string;
  size_weth_in: number;
  weth_out: number;
  /** Total gas spent across this position's orders (live only; undefined/0 for paper). */
  gas_weth_total?: number;
};

export function positionPnl(position: PositionPnlInput): number | null {
  if (position.state !== "closed") return null;
  const gas = position.gas_weth_total ?? 0;
  return Number((position.weth_out - position.size_weth_in - gas).toFixed(12));
}

export type LivePnlInput = {
  state: string;
  size_tokens: number;
  size_weth_in: number;
  weth_out: number;
  /** Total gas spent across this position's orders (live only; undefined/0 for paper). */
  gas_weth_total?: number;
};

/**
 * True mark-to-market unrealized PnL for an open (or exiting) position:
 * remaining tokens valued at the current live pool price, plus whatever's
 * already been realized from partial sells (`weth_out`), minus cost basis
 * and gas. `null` once the position is fully closed (use `positionPnl`
 * instead) or when the live price lookup failed — this must never guess a
 * number when the mark isn't actually known.
 */
export function liveUnrealizedPnl(position: LivePnlInput, currentPriceWeth: number | null): number | null {
  if (position.state === "closed") return null;
  if (currentPriceWeth == null) return null;
  const gas = position.gas_weth_total ?? 0;
  const markValue = position.size_tokens * currentPriceWeth;
  return Number((markValue + position.weth_out - position.size_weth_in - gas).toFixed(12));
}

export function positionStateLabel(state: string): {
  label: string;
  tone: "green" | "yellow" | "muted";
} {
  if (state === "open") return { label: "Active", tone: "green" };
  if (state === "exiting") return { label: "Exiting", tone: "yellow" };
  return { label: "Closed", tone: "muted" };
}
