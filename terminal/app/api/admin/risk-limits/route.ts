import { NextRequest, NextResponse } from "next/server";
import { coreGetRiskLimits, coreSetRiskLimits, RiskLimitsOverride } from "@/lib/core";

export const dynamic = "force-dynamic";

export async function GET() {
  const result = await coreGetRiskLimits();
  return NextResponse.json(result.body, { status: result.status });
}

/** Numeric fields are per-field nullable: `""`/`null`/missing all mean
 * "reset this field to the Config default" — never "0", which core
 * validates as out of range anyway (positive-only). */
function toNullableNumber(v: unknown): number | null {
  if (v === "" || v == null) return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body !== "object") {
    return NextResponse.json({ error: "a JSON body is required" }, { status: 400 });
  }
  const limits: RiskLimitsOverride = {
    max_concurrent_positions: toNullableNumber((body as Record<string, unknown>).max_concurrent_positions),
    max_total_at_risk_weth: toNullableNumber((body as Record<string, unknown>).max_total_at_risk_weth),
    per_token_max_weth: toNullableNumber((body as Record<string, unknown>).per_token_max_weth),
    daily_loss_breaker_weth: toNullableNumber((body as Record<string, unknown>).daily_loss_breaker_weth),
  };
  const result = await coreSetRiskLimits(limits);
  return NextResponse.json(result.body, { status: result.status });
}
