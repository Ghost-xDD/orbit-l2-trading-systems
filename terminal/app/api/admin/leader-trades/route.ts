import { NextRequest, NextResponse } from "next/server";
import { coreListLeaderTrades } from "@/lib/core";

export const dynamic = "force-dynamic";

export async function GET(req: NextRequest) {
  const limitParam = req.nextUrl.searchParams.get("limit");
  const offsetParam = req.nextUrl.searchParams.get("offset");
  const limit = limitParam ? Number(limitParam) : undefined;
  const offset = offsetParam ? Number(offsetParam) : undefined;
  const result = await coreListLeaderTrades(
    limit && Number.isFinite(limit) ? limit : undefined,
    offset && Number.isFinite(offset) && offset > 0 ? offset : 0,
  );
  return NextResponse.json(result.body, { status: result.status });
}
