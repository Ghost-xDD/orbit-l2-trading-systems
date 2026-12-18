import { NextRequest, NextResponse } from "next/server";
import { coreDecidePending } from "@/lib/core";

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body.id !== "number") {
    return NextResponse.json({ error: "id (number) is required" }, { status: 400 });
  }
  const result = await coreDecidePending("approve", body.id);
  return NextResponse.json(result.body, { status: result.status });
}
