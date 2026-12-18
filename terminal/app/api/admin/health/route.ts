import { NextResponse } from "next/server";
import { coreGetHealth } from "@/lib/core";

export const dynamic = "force-dynamic";

/** Proxy core `/health`. Always HTTP 200 so a degraded (503) report is still
 * readable by the Cluster tab — the payload `status` field is the signal. */
export async function GET() {
  const result = await coreGetHealth();
  const body =
    result.body && typeof result.body === "object"
      ? result.body
      : { status: "unreachable", tasks: [] };
  return NextResponse.json(body, { status: 200 });
}
