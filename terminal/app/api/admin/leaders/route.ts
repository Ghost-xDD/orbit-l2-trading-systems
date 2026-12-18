import { NextRequest, NextResponse } from "next/server";
import { coreListLeaders, coreUpsertLeader, LeaderConfig } from "@/lib/core";

export const dynamic = "force-dynamic";

// Mirrors core's `types::VALID_EXIT_MODES` — see that constant's doc
// comment for what each value means. Kept as an explicit allow-list (not a
// blanket pass-through) so a typo/garbage value coerces to the safe
// default `mirror` here, same as it always has, rather than reaching core
// and being rejected by its own (redundant, but not load-bearing) check.
const VALID_EXIT_MODES: LeaderConfig["exit_mode"][] = [
  "mirror",
  "mirror_proportional",
  "backstop_only",
  "tp_half_hold",
  "follow_leader",
];

const VALID_COPY_ROLES: LeaderConfig["copy_role"][] = ["solo", "cluster_signal", "both"];

export async function GET() {
  const result = await coreListLeaders();
  return NextResponse.json(result.body, { status: result.status });
}

export async function POST(req: NextRequest) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body.address !== "string" || typeof body.handle !== "string") {
    return NextResponse.json({ error: "address and handle (string) are required" }, { status: 400 });
  }
  const leader: LeaderConfig = {
    address: body.address,
    handle: body.handle,
    enabled: body.enabled !== false,
    size_weth: Number(body.size_weth) || 0,
    mc_floor_weth: body.mc_floor_weth === "" || body.mc_floor_weth == null ? null : Number(body.mc_floor_weth),
    mc_ceiling_weth: body.mc_ceiling_weth === "" || body.mc_ceiling_weth == null ? null : Number(body.mc_ceiling_weth),
    min_buy_weth: Number(body.min_buy_weth) || 0,
    exit_mode: (VALID_EXIT_MODES as string[]).includes(body.exit_mode) ? body.exit_mode : "mirror",
    copy_gate_enabled: body.copy_gate_enabled !== false,
    max_revm_price_gap_bps: Math.max(0, Number.isFinite(Number(body.max_revm_price_gap_bps)) ? Number(body.max_revm_price_gap_bps) : 2500),
    max_haircut_bps: Math.max(0, Number.isFinite(Number(body.max_haircut_bps)) ? Number(body.max_haircut_bps) : 350),
    prevent_reentry: body.prevent_reentry === true,
    personal_tp_mult: Number.isFinite(Number(body.personal_tp_mult)) ? Number(body.personal_tp_mult) : 2,
    personal_tp_pct: Number.isFinite(Number(body.personal_tp_pct)) ? Number(body.personal_tp_pct) : 50,
    // Empty/absent means "inherit the global MAX_HOLD_SECS" — core validates
    // the 60..=86400 range when a value IS supplied.
    max_hold_secs:
      body.max_hold_secs === "" || body.max_hold_secs == null || !Number.isFinite(Number(body.max_hold_secs))
        ? null
        : Math.floor(Number(body.max_hold_secs)),
    stop_loss_enabled: body.stop_loss_enabled !== false,
    copy_role: (VALID_COPY_ROLES as string[]).includes(body.copy_role) ? body.copy_role : "solo",
  };
  const result = await coreUpsertLeader(leader);
  return NextResponse.json(result.body, { status: result.status });
}
