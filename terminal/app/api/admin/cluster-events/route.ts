import { NextRequest, NextResponse } from "next/server";
import { coreGetClusterEvents } from "@/lib/core";

export const dynamic = "force-dynamic";

export async function GET(req: NextRequest) {
  const sp = req.nextUrl.searchParams;
  const limitParam = sp.get("limit");
  const sinceParam = sp.get("since_ms");
  const untilParam = sp.get("until_ms");
  const limit = limitParam ? Number(limitParam) : undefined;
  const since_ms = sinceParam ? Number(sinceParam) : undefined;
  const until_ms = untilParam ? Number(untilParam) : undefined;
  const result = await coreGetClusterEvents({
    limit: limit != null && Number.isFinite(limit) ? limit : undefined,
    token: sp.get("token") ?? undefined,
    leader_wallet: sp.get("leader_wallet") ?? undefined,
    event_type: sp.get("event_type") ?? undefined,
    skip_reason: sp.get("skip_reason") ?? undefined,
    since_ms: since_ms != null && Number.isFinite(since_ms) ? since_ms : undefined,
    until_ms: until_ms != null && Number.isFinite(until_ms) ? until_ms : undefined,
  });
  return NextResponse.json(result.body, { status: result.status });
}
