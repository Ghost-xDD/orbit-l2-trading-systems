import { NextRequest, NextResponse } from "next/server";
import { coreForceClose } from "@/lib/core";

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body.position_id !== "number") {
    return NextResponse.json({ error: "position_id (number) is required" }, { status: 400 });
  }
  const result = await coreForceClose(body.position_id);
  return NextResponse.json(result.body, { status: result.status });
}
