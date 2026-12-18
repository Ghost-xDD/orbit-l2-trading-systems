import { NextRequest, NextResponse } from "next/server";
import { coreSetMode } from "@/lib/core";

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body.mode !== "string") {
    return NextResponse.json({ error: "mode (string) is required" }, { status: 400 });
  }
  const result = await coreSetMode(body.mode);
  return NextResponse.json(result.body, { status: result.status });
}
