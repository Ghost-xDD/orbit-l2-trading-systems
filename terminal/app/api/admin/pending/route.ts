import { NextResponse } from "next/server";
import { coreListPending } from "@/lib/core";

export const dynamic = "force-dynamic";

export async function GET() {
  const result = await coreListPending();
  return NextResponse.json(result.body, { status: result.status });
}
