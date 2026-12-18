import { NextRequest, NextResponse } from "next/server";
import { coreSetKill } from "@/lib/core";

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body.killed !== "boolean") {
    return NextResponse.json({ error: "killed (boolean) is required" }, { status: 400 });
  }
  const result = await coreSetKill(body.killed);
  return NextResponse.json(result.body, { status: result.status });
}
