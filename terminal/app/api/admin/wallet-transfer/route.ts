import { NextRequest, NextResponse } from "next/server";
import { coreWalletTransfer } from "@/lib/core";

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (
    !body ||
    typeof body.from !== "string" ||
    typeof body.to !== "string" ||
    typeof body.amount_eth !== "number"
  ) {
    return NextResponse.json(
      { error: "from, to (string) and amount_eth (number) are required" },
      { status: 400 }
    );
  }
  const result = await coreWalletTransfer({
    from: body.from,
    to: body.to,
    amount_eth: body.amount_eth,
  });
  return NextResponse.json(result.body, { status: result.status });
}
