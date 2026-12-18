import { NextRequest, NextResponse } from "next/server";
import { ClusterParams, coreGetClusterParams, coreSetClusterParams } from "@/lib/core";

export const dynamic = "force-dynamic";

export async function GET() {
  const result = await coreGetClusterParams();
  return NextResponse.json(result.body, { status: result.status });
}

function toNumber(v: unknown): number | null {
  if (v === "" || v == null) return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body !== "object") {
    return NextResponse.json({ error: "a JSON body is required" }, { status: 400 });
  }
  const raw = body as Record<string, unknown>;
  const scout_weth = toNumber(raw.scout_weth);
  const confirm_weth = toNumber(raw.confirm_weth);
  const windowSecsRaw = toNumber(raw.window_secs);
  const neo_min_buy_weth = toNumber(raw.neo_min_buy_weth);
  const tp_mult = toNumber(raw.tp_mult);
  const tpPctRaw = toNumber(raw.tp_pct);
  const maxHoldRaw = toNumber(raw.max_hold_secs);
  if (
    scout_weth == null ||
    confirm_weth == null ||
    windowSecsRaw == null ||
    neo_min_buy_weth == null ||
    tp_mult == null ||
    tpPctRaw == null ||
    maxHoldRaw == null
  ) {
    return NextResponse.json(
      {
        error:
          "scout_weth, confirm_weth, window_secs, neo_min_buy_weth, tp_mult, tp_pct, and max_hold_secs must be finite numbers",
      },
      { status: 400 },
    );
  }
  // Core expects integer knobs; truncate so 30.5 does not become an opaque serde 422.
  const window_secs = Math.trunc(windowSecsRaw);
  const tp_pct = Math.trunc(tpPctRaw);
  const max_hold_secs = Math.trunc(maxHoldRaw);
  const params: ClusterParams = {
    scout_weth,
    confirm_weth,
    window_secs,
    neo_min_buy_weth,
    tp_mult,
    tp_pct,
    max_hold_secs,
  };
  const result = await coreSetClusterParams(params);
  return NextResponse.json(result.body, { status: result.status });
}
