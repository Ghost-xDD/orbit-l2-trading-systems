import { NextRequest, NextResponse } from "next/server";
import { coreSetFloatRebalanceEnabled } from "@/lib/core";

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body.enabled !== "boolean") {
    return NextResponse.json({ error: "enabled (boolean) is required" }, { status: 400 });
  }
  const result = await coreSetFloatRebalanceEnabled(body.enabled);
  return NextResponse.json(result.body, { status: result.status });
}
