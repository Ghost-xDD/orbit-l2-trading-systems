import { NextResponse } from "next/server";
import { coreGetControl } from "@/lib/core";

export const dynamic = "force-dynamic";

export async function GET() {
  const result = await coreGetControl();
  return NextResponse.json(result.body, { status: result.status });
}
