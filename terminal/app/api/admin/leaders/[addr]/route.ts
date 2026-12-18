import { NextResponse } from "next/server";
import { coreDeleteLeader } from "@/lib/core";

export async function DELETE(_req: Request, { params }: { params: Promise<{ addr: string }> }) {
  const { addr } = await params;
  const result = await coreDeleteLeader(addr);
  return NextResponse.json(result.body, { status: result.status });
}
