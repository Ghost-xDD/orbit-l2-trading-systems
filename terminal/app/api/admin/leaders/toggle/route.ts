import { NextRequest, NextResponse } from "next/server";
import { coreToggleLeader } from "@/lib/core";

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body.address !== "string" || typeof body.enabled !== "boolean") {
    return NextResponse.json({ error: "address (string) and enabled (boolean) are required" }, { status: 400 });
  }
  const result = await coreToggleLeader(body.address, body.enabled);
  return NextResponse.json(result.body, { status: result.status });
}
